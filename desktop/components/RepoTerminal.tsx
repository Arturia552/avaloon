import {batch,cleanup,colorScheme,computed,effect,Keyboard,keyboardFrame,safeArea,signal,Storage,Text,untracked,View} from 'nsh';
import {Button,Terminal,type TerminalRef} from 'nsh/base';
import {BackHandler} from 'nsh/mobile';
import {newId} from '../../shared/chat';
import {
  getNativeTerminalClientEngine,
  getNativeTerminalKeyEncoder,
  type NativeTerminalAttachCursor,
  type NativeTerminalAttachInput,
  type NativeTerminalAttachPlan,
  type NativeTerminalClientEngine,
  type NativeTerminalInputChunk,
  type NativeTerminalOutputBatch,
  type NativeTerminalOutputIngestResult,
  type NativeTerminalRepoCacheEntry,
  type NativeTerminalResyncAction,
  type NativeTerminalStreamEvent
} from '../../shared/nativeEngines';
import {formatAccessError,isAbortError} from '../../shared/request';
import {
  TERMINAL_ROUTES,
  type TerminalAttachRequest,
  type TerminalAttachResponse,
  type TerminalCloseRequest,
  type TerminalCloseResponse,
  type TerminalDetachRequest,
  type TerminalInputRequest,
  type TerminalInputResponse,
  type TerminalOutputEvent,
  type TerminalResizeRequest,
  type TerminalResizeResponse,
  type TerminalRestartRequest,
  type TerminalStatus,
  type TerminalStreamEvent
} from '../../shared/terminal';
import {isDisconnectError,repoBasename,type RepoStore} from '../store/repoStore';
import {
  Action,Glyph,IconButton,Spinner,StatusDot,
  captionClass,chatType,codeFontFamily,focusRingClass,hapticSelection,layoutSpace,mobileTouchSize,pressScale,pressTransition,pushToast,
  space,tabular,typeClass,type SemanticTone,type SymbolName
} from '../../shared/ui';
import {
  createTerminalKeyBarController,
  TerminalKeyBar,
  terminalKeyBarBottomInset,
  type MultilinePasteConfirmInfo
} from './TerminalKeyBar';
import {fontScale,pixelRatio} from 'nsh';

const MAX_LOCAL_REPLAY_BYTES=512*1024;
const MAX_PENDING_OUTPUT_CHUNK_BYTES=64*1024;
const INPUT_CHUNK_BYTES=64*1024;
const INPUT_WINDOW=4;
const MAX_PENDING_INPUT_BYTES=4*1024*1024;
const DEFAULT_RESIZE_DEBOUNCE_MS=80;
const MOBILE_TERMINAL_PADDING_Y=space.xs;

export const MOBILE_TERMINAL_FONT_SIZE_MIN=10;
export const MOBILE_TERMINAL_FONT_SIZE_MAX=18;
export const MOBILE_TERMINAL_FONT_SIZE_DEFAULT=12;
export const DESKTOP_TERMINAL_FONT_SIZE_DEFAULT=13;
export const MOBILE_TERMINAL_FONT_SIZE_STORAGE_KEY='terminal-mobile-font-size';

export function clampMobileTerminalFontSize(value:number):number{
  if(!Number.isFinite(value))return MOBILE_TERMINAL_FONT_SIZE_DEFAULT;
  return Math.min(
    MOBILE_TERMINAL_FONT_SIZE_MAX,
    Math.max(MOBILE_TERMINAL_FONT_SIZE_MIN,Math.round(value))
  );
}

export function terminalLineHeight(fontSize:number):number{
  return Math.round(fontSize*1.42);
}

export interface TerminalFontSizeStorage{
  getItem:(key:string)=>Promise<string|null>;
  setItem:(key:string,value:string)=>Promise<void>;
}

export type TerminalSize={
  cols:number;
  rows:number;
};

export type TerminalRefLike=Pick<TerminalRef,'write'|'reset'|'focus'|'clearInput'>;

export interface TerminalRepoCacheEntry{
  generation:number;
  cursor:number;
  replayBuffer:string;
  replayBytes:number;
  replayComplete:boolean;
  interacted?:boolean;
  title?:string;
}

interface ReplayChunk{
  text:string;
  bytes:number;
}

interface TerminalRepoCacheRecord{
  generation:number;
  cursor:number;
  chunks:ReplayChunk[];
  head:number;
  headCharOffset:number;
  replayBytes:number;
  replayComplete:boolean;
  interacted?:boolean;
  title?:string;
}

type TerminalClientBackend=Pick<
  NativeTerminalClientEngine,
  | 'prepareAttach'
  | 'applyAttachResponse'
  | 'ingestOutput'
  | 'flushOutputBatch'
  | 'evaluateResync'
  | 'noteStateGeneration'
  | 'resetActiveSession'
  | 'detachView'
  | 'removeRepo'
  | 'setTitle'
  | 'setInteracted'
  | 'isInteracted'
  | 'cachedState'
  | 'pushPendingEvent'
  | 'takePendingEvents'
  | 'clearPendingEvents'
  | 'enqueueInput'
  | 'drainInputChunks'
  | 'ackInputChunk'
  | 'clearPendingInput'
  | 'inputStream'
  | 'pendingInputBytes'
  | 'inFlightInputCount'
>;

interface RepoTerminalStoreCache{
  clientId:string;
  engine:TerminalClientBackend;
  pendingRequests:Map<string,Promise<unknown>>;
}

function readReplayBuffer(entry:TerminalRepoCacheRecord):string{
  const {chunks,head,headCharOffset}=entry;
  const count=chunks.length-head;
  if(count<=0)return '';
  const first=headCharOffset>0?chunks[head].text.slice(headCharOffset):chunks[head].text;
  if(count===1)return first;
  const parts:string[]=new Array(count);
  parts[0]=first;
  for(let i=1;i<count;i++)parts[i]=chunks[head+i].text;
  return parts.join('');
}

function toCacheEntry(entry:NativeTerminalRepoCacheEntry|null):TerminalRepoCacheEntry|undefined{
  if(!entry)return undefined;
  return {
    generation:entry.generation,
    cursor:entry.cursor,
    replayBuffer:entry.replayBuffer,
    replayBytes:entry.replayBytes,
    replayComplete:entry.replayComplete,
    interacted:entry.interacted??undefined,
    title:entry.title??undefined
  };
}

function utf8ByteLengthFallback(text:string):number{
  let bytes=0;
  for(let i=0;i<text.length;){
    const cp=text.codePointAt(i)!;
    bytes+=cp<=0x7f?1:cp<=0x7ff?2:cp<=0xffff?3:4;
    i+=cp>0xffff?2:1;
  }
  return bytes;
}

function sliceUtf8FromByteOffsetFallback(text:string,skipBytes:number):string|null{
  if(skipBytes<=0)return text;
  let bytes=0;
  let i=0;
  while(i<text.length && bytes<skipBytes){
    const cp=text.codePointAt(i)!;
    bytes+=cp<=0x7f?1:cp<=0x7ff?2:cp<=0xffff?3:4;
    i+=cp>0xffff?2:1;
  }
  if(bytes!==skipBytes)return null;
  return text.slice(i);
}

function trimUtf8TailFallback(
  text:string,
  maxBytes:number,
  knownBytes?:number
):{text:string;bytes:number}{
  if(maxBytes<=0 || !text)return {text:'',bytes:0};
  const totalBytes=knownBytes??utf8ByteLengthFallback(text);
  if(totalBytes<=maxBytes)return {text,bytes:totalBytes};
  const excess=totalBytes-maxBytes;
  let dropped=0;
  let i=0;
  while(i<text.length && dropped<excess){
    const cp=text.codePointAt(i)!;
    dropped+=cp<=0x7f?1:cp<=0x7ff?2:cp<=0xffff?3:4;
    i+=cp>0xffff?2:1;
  }
  return {
    text:text.slice(i),
    bytes:totalBytes-dropped
  };
}

function takeUtf8ChunkFallback(text:string,maxBytes:number):[string,string,number]{
  let bytes=0;
  let i=0;
  while(i<text.length){
    const cp=text.codePointAt(i)!;
    const step=cp>0xffff?2:1;
    const charBytes=cp<=0x7f?1:cp<=0x7ff?2:cp<=0xffff?3:4;
    if(bytes+charBytes>maxBytes && i>0){
      return [text.slice(0,i),text.slice(i),bytes];
    }
    bytes+=charBytes;
    i+=step;
  }
  return [text,'',bytes];
}

function createFallbackTerminalClientEngine():TerminalClientBackend{
  const repos=new Map<string,TerminalRepoCacheRecord>();
  let screenRoot='';
  let screenGeneration:number|null=null;
  let screenCursor=0;
  let currentGeneration:number|null=null;
  let currentCursor=0;
  let hasBatchedOutput=false;
  let batchedOutputRoot='';
  let batchedOutputGen:number|null=null;
  let batchedOutputCursor=0;
  let batchedOutputChunks:string[]=[];
  let pendingEvents:NativeTerminalStreamEvent[]=[];
  let inputStream:string|null=null;
  let inputSeq=0;
  let nextTicket=0;
  const inputWindow:{ticket:number;done:boolean}[]=[];
  let inputPendingData='';
  let inputPendingBytes=0;

  function setCacheReset(
    root:string,
    gen:number,
    nextCursor:number,
    data:string,
    interacted?:boolean,
    title?:string
  ){
    const trimmed=trimUtf8TailFallback(data,MAX_LOCAL_REPLAY_BYTES);
    repos.set(root,{
      generation:gen,
      cursor:nextCursor,
      chunks:trimmed.bytes>0?[{text:trimmed.text,bytes:trimmed.bytes}]:[],
      head:0,
      headCharOffset:0,
      replayBytes:trimmed.bytes,
      replayComplete:true,
      interacted,
      title
    });
  }

  function appendCacheChunk(root:string,gen:number,nextCursor:number,chunk:string){
    const prev=repos.get(root);
    if(!prev || prev.generation!==gen){
      setCacheReset(root,gen,nextCursor,chunk);
      return;
    }
    prev.cursor=nextCursor;
    prev.replayComplete=true;
    if(!chunk)return;

    const addedBytes=utf8ByteLengthFallback(chunk);
    if(addedBytes>=MAX_LOCAL_REPLAY_BYTES){
      const trimmed=trimUtf8TailFallback(chunk,MAX_LOCAL_REPLAY_BYTES,addedBytes);
      prev.chunks=trimmed.bytes>0?[{text:trimmed.text,bytes:trimmed.bytes}]:[];
      prev.head=0;
      prev.headCharOffset=0;
      prev.replayBytes=trimmed.bytes;
      return;
    }

    prev.chunks.push({text:chunk,bytes:addedBytes});
    prev.replayBytes+=addedBytes;

    while(prev.replayBytes>MAX_LOCAL_REPLAY_BYTES && prev.head<prev.chunks.length){
      const excess=prev.replayBytes-MAX_LOCAL_REPLAY_BYTES;
      const front=prev.chunks[prev.head];
      if(front.bytes<=excess){
        prev.replayBytes-=front.bytes;
        front.text='';
        front.bytes=0;
        prev.head++;
        prev.headCharOffset=0;
      }else{
        const text=front.text;
        let dropped=0;
        let i=prev.headCharOffset;
        while(i<text.length && dropped<excess){
          const cp=text.codePointAt(i)!;
          dropped+=cp<=0x7f?1:cp<=0x7ff?2:cp<=0xffff?3:4;
          i+=cp>0xffff?2:1;
        }
        prev.replayBytes-=dropped;
        if(i>=text.length){
          front.text='';
          front.bytes=0;
          prev.head++;
          prev.headCharOffset=0;
        }else{
          prev.headCharOffset=i;
          front.bytes-=dropped;
        }
      }
    }

    if(prev.head>=prev.chunks.length){
      prev.chunks.length=0;
      prev.head=0;
      prev.headCharOffset=0;
    }else if(prev.head>=64 && prev.head*2>=prev.chunks.length){
      prev.chunks=prev.chunks.slice(prev.head);
      prev.head=0;
    }
  }

  function flushOutputBatch():NativeTerminalOutputBatch|null{
    if(!hasBatchedOutput)return null;
    const root=batchedOutputRoot;
    const gen=batchedOutputGen;
    const nextCursor=batchedOutputCursor;
    const chunks=batchedOutputChunks;
    hasBatchedOutput=false;
    batchedOutputRoot='';
    batchedOutputGen=null;
    batchedOutputCursor=0;
    batchedOutputChunks=[];
    if(gen===null || !root)return null;
    const data=chunks.length===0?'':chunks.length===1?chunks[0]:chunks.join('');
    screenRoot=root;
    screenGeneration=gen;
    screenCursor=nextCursor;
    currentCursor=nextCursor;
    appendCacheChunk(root,gen,nextCursor,data);
    return {root,generation:gen,cursor:nextCursor,data};
  }

  function clearPendingInput(){
    inputStream=null;
    inputSeq=0;
    inputWindow.length=0;
    inputPendingData='';
    inputPendingBytes=0;
  }

  return {
    prepareAttach(root:string,resetCursor?:boolean|null):NativeTerminalAttachCursor|null{
      if(resetCursor || !root)return null;
      const cached=repos.get(root);
      if(!cached)return null;
      const canUse=(screenRoot===root && screenGeneration===cached.generation && screenCursor===cached.cursor)
        || cached.replayComplete;
      return canUse?{generation:cached.generation,cursor:cached.cursor}:null;
    },
    applyAttachResponse(input:NativeTerminalAttachInput):NativeTerminalAttachPlan{
      flushOutputBatch();
      const nextStream=input.inputStream?input.inputStream:null;
      const cachedBefore=input.useCachedCursor?repos.get(input.root):undefined;
      const isRestart=Boolean(input.isRestart);
      const data=input.data??'';
      const sameScreen=!isRestart
        && screenRoot===input.root
        && screenGeneration===input.generation
        && cachedBefore!==undefined
        && screenCursor===cachedBefore.cursor;
      const nextInteracted=typeof input.interacted==='boolean'
        ? input.interacted
        : isRestart
          ? false
          : Boolean(cachedBefore && cachedBefore.generation===input.generation && cachedBefore.interacted);

      let reset=false;
      let write='';
      let title:string|undefined;

      if(!input.reset && sameScreen){
        let delta='';
        let didReset=false;
        if(input.cursor>screenCursor){
          if(input.startOffset===screenCursor){
            delta=data;
          }else if(input.startOffset<screenCursor){
            const sliced=sliceUtf8FromByteOffsetFallback(data,screenCursor-input.startOffset);
            if(sliced!==null){
              delta=sliced;
            }else{
              didReset=true;
            }
          }else{
            didReset=true;
          }
        }
        if(!didReset){
          write=delta;
          appendCacheChunk(input.root,input.generation,input.cursor,delta);
          const entry=repos.get(input.root);
          if(entry)entry.interacted=nextInteracted;
        }else{
          reset=true;
          write=data;
          title='';
          setCacheReset(input.root,input.generation,input.cursor,data,nextInteracted,undefined);
        }
      }else if(!input.reset && !isRestart && cachedBefore && cachedBefore.generation===input.generation && cachedBefore.replayComplete){
        let delta=data;
        if(input.cursor<=cachedBefore.cursor){
          delta='';
        }else if(input.startOffset<cachedBefore.cursor){
          delta=sliceUtf8FromByteOffsetFallback(data,cachedBefore.cursor-input.startOffset)??data;
        }
        const combined=readReplayBuffer(cachedBefore)+delta;
        const restoredTitle=cachedBefore.title??'';
        reset=true;
        write=combined;
        title=restoredTitle;
        setCacheReset(input.root,input.generation,input.cursor,combined,nextInteracted,cachedBefore.title);
      }else{
        reset=true;
        write=data;
        title='';
        setCacheReset(input.root,input.generation,input.cursor,data,nextInteracted,undefined);
      }

      const resetInput=input.status==='exited'
        || input.generation!==currentGeneration
        || nextStream!==inputStream;
      if(resetInput){
        clearPendingInput();
        if(input.status==='running')inputStream=nextStream;
      }

      screenRoot=input.root;
      screenGeneration=input.generation;
      screenCursor=input.cursor;
      currentGeneration=input.generation;
      currentCursor=input.cursor;

      return {
        reset,
        write,
        ...(title!==undefined?{title}:{}),
        interacted:nextInteracted,
        resetInput
      };
    },
    ingestOutput(
      root:string,
      gen:number,
      startOffset:number,
      nextCursor:number,
      data:string
    ):NativeTerminalOutputIngestResult{
      if(currentGeneration===null || gen<currentGeneration){
        return {action:'ignored'};
      }
      if(gen>currentGeneration){
        const flushed=flushOutputBatch();
        return {action:'reattachReset',...(flushed?{flushed}:{})};
      }
      let flushed:NativeTerminalOutputBatch|null=null;
      if(hasBatchedOutput && (batchedOutputRoot!==root || batchedOutputGen!==gen)){
        flushed=flushOutputBatch();
      }
      const cur=hasBatchedOutput?batchedOutputCursor:currentCursor;
      if(nextCursor<=cur){
        return {action:'ignored',...(flushed?{flushed}:{})};
      }
      let chunk:string|null=null;
      if(startOffset===cur){
        chunk=data;
      }else if(startOffset<cur){
        chunk=sliceUtf8FromByteOffsetFallback(data,cur-startOffset);
      }
      if(chunk===null){
        const gapFlushed=flushOutputBatch()??flushed;
        return {action:'reattach',...(gapFlushed?{flushed:gapFlushed}:{})};
      }
      if(!hasBatchedOutput){
        hasBatchedOutput=true;
        batchedOutputRoot=root;
        batchedOutputGen=gen;
      }
      if(chunk)batchedOutputChunks.push(chunk);
      batchedOutputCursor=nextCursor;
      return {action:'buffered',...(flushed?{flushed}:{})};
    },
    flushOutputBatch,
    evaluateResync(activeRoot:string,eventRoot:string,eventGen:number):NativeTerminalResyncAction{
      const specificRoot=eventRoot===activeRoot;
      if(specificRoot && currentGeneration!==null && eventGen>0){
        if(eventGen<currentGeneration)return 'ignore';
        if(eventGen!==currentGeneration)return 'resumeReset';
      }
      return 'resume';
    },
    noteStateGeneration(gen:number){
      currentGeneration=gen;
    },
    resetActiveSession(){
      screenRoot='';
      screenGeneration=null;
      screenCursor=0;
      currentGeneration=null;
      currentCursor=0;
      hasBatchedOutput=false;
      batchedOutputRoot='';
      batchedOutputGen=null;
      batchedOutputCursor=0;
      batchedOutputChunks=[];
      pendingEvents=[];
      clearPendingInput();
    },
    detachView(){
      hasBatchedOutput=false;
      batchedOutputRoot='';
      batchedOutputGen=null;
      batchedOutputCursor=0;
      batchedOutputChunks=[];
      pendingEvents=[];
      clearPendingInput();
    },
    removeRepo(root:string){
      repos.delete(root);
      if(screenRoot===root){
        screenRoot='';
        screenGeneration=null;
        screenCursor=0;
      }
    },
    setTitle(root:string,nextTitle:string){
      const entry=repos.get(root);
      if(entry){
        const trimmed=nextTitle.trim();
        entry.title=trimmed || undefined;
      }
    },
    setInteracted(root:string,next:boolean){
      const entry=repos.get(root);
      if(entry)entry.interacted=next;
    },
    isInteracted(root:string):boolean{
      return Boolean(repos.get(root)?.interacted);
    },
    cachedState(root:string):NativeTerminalRepoCacheEntry|null{
      const entry=repos.get(root);
      if(!entry)return null;
      return {
        generation:entry.generation,
        cursor:entry.cursor,
        replayBuffer:readReplayBuffer(entry),
        replayBytes:entry.replayBytes,
        replayComplete:entry.replayComplete,
        ...(entry.interacted!==undefined?{interacted:entry.interacted}:{}),
        ...(entry.title!==undefined?{title:entry.title}:{})
      };
    },
    pushPendingEvent(activeRoot:string,event:NativeTerminalStreamEvent){
      const last=pendingEvents.at(-1);
      if(event.kind==='output' && last?.kind==='output'
        && last.root===event.root
        && last.generation===event.generation
        && (last.cursor??0)===(event.startOffset??0)
        && (event.cursor??0)-(last.startOffset??0)<=MAX_PENDING_OUTPUT_CHUNK_BYTES){
        pendingEvents[pendingEvents.length-1]={
          ...last,
          cursor:event.cursor??0,
          data:(last.data??'')+(event.data??'')
        };
        return;
      }
      if(event.kind==='resync'){
        const existingIdx=pendingEvents.findIndex(e=>e.kind==='resync');
        if(existingIdx>=0){
          const existing=pendingEvents[existingIdx];
          if(
            existing.kind==='resync'
            && (
              (existing.root==='*' && event.root===activeRoot)
              || (existing.root===event.root && event.generation>existing.generation)
            )
          ){
            pendingEvents[existingIdx]=event;
          }
          return;
        }
      }
      pendingEvents.push(event);
    },
    takePendingEvents():NativeTerminalStreamEvent[]{
      const out=pendingEvents;
      pendingEvents=[];
      return out;
    },
    clearPendingEvents(){
      pendingEvents=[];
    },
    enqueueInput(data:string):boolean{
      if(!data)return true;
      const bytes=utf8ByteLengthFallback(data);
      if(inputPendingBytes+bytes>MAX_PENDING_INPUT_BYTES)return false;
      inputPendingBytes+=bytes;
      inputPendingData+=data;
      return true;
    },
    drainInputChunks():NativeTerminalInputChunk[]{
      const limit=inputStream?INPUT_WINDOW:1;
      const out:NativeTerminalInputChunk[]=[];
      while(inputPendingData && inputWindow.length<limit){
        const [data,rest,bytes]=takeUtf8ChunkFallback(inputPendingData,INPUT_CHUNK_BYTES);
        inputPendingData=rest;
        inputPendingBytes-=bytes;
        const ticket=++nextTicket;
        inputWindow.push({ticket,done:false});
        out.push({
          ticket,
          data,
          ...(inputStream?{stream:inputStream,seq:inputSeq++}:{})
        });
      }
      return out;
    },
    ackInputChunk(ticket:number):boolean{
      const slot=inputWindow.find(s=>s.ticket===ticket);
      if(!slot)return false;
      slot.done=true;
      while(inputWindow[0]?.done)inputWindow.shift();
      return true;
    },
    clearPendingInput,
    get inputStream(){return inputStream;},
    get pendingInputBytes(){return inputPendingBytes;},
    get inFlightInputCount(){return inputWindow.length;}
  };
}

function toNativeStreamEvent(event:TerminalStreamEvent):NativeTerminalStreamEvent{
  switch(event.kind){
    case 'output':
      return {
        kind:'output',
        root:event.root,
        generation:event.generation,
        startOffset:event.startOffset,
        cursor:event.cursor,
        data:event.data,
        ...(event.peerId?{peerId:event.peerId}:{})
      };
    case 'state':
      return {
        kind:'state',
        root:event.root,
        generation:event.generation,
        status:event.status,
        exitCode:event.exitCode,
        shell:event.shell,
        cols:event.cols,
        rows:event.rows,
        activeClientId:event.activeClientId,
        ...(typeof event.interacted==='boolean'?{interacted:event.interacted}:{}),
        ...(event.peerId?{peerId:event.peerId}:{})
      };
    case 'closed':
      return {
        kind:'closed',
        root:event.root,
        generation:event.generation,
        ...(event.peerId?{peerId:event.peerId}:{})
      };
    case 'resync':
      return {
        kind:'resync',
        root:event.root,
        generation:event.generation,
        ...(event.peerId?{peerId:event.peerId}:{})
      };
  }
}

function fromNativeStreamEvent(event:NativeTerminalStreamEvent):TerminalStreamEvent{
  switch(event.kind){
    case 'output':
      return {
        kind:'output',
        root:event.root,
        generation:event.generation,
        startOffset:event.startOffset??0,
        cursor:event.cursor??0,
        data:event.data??'',
        ...(event.peerId?{peerId:event.peerId}:{})
      };
    case 'state':
      return {
        kind:'state',
        root:event.root,
        generation:event.generation,
        status:event.status??'running',
        exitCode:event.exitCode??null,
        shell:event.shell??'',
        cols:event.cols??0,
        rows:event.rows??0,
        activeClientId:event.activeClientId??null,
        ...(typeof event.interacted==='boolean'?{interacted:event.interacted}:{}),
        ...(event.peerId?{peerId:event.peerId}:{})
      };
    case 'closed':
      return {
        kind:'closed',
        root:event.root,
        generation:event.generation,
        ...(event.peerId?{peerId:event.peerId}:{})
      };
    case 'resync':
      return {
        kind:'resync',
        root:event.root,
        generation:event.generation,
        ...(event.peerId?{peerId:event.peerId}:{})
      };
  }
}

const storeCaches=new WeakMap<object,RepoTerminalStoreCache>();

function getStoreCache(repo:RepoStore,clientIdOverride?:string):RepoTerminalStoreCache{
  const Ctor=getNativeTerminalClientEngine();
  let entry=storeCaches.get(repo);
  if(!entry){
    entry={
      clientId:clientIdOverride || ((repo.mobile?'mobile-':'desktop-')+newId()),
      engine:Ctor?new Ctor():createFallbackTerminalClientEngine(),
      pendingRequests:new Map()
    };
    storeCaches.set(repo,entry);
  }
  return entry;
}

export function utf8ByteLength(text:string):number{
  const native=getNativeTerminalKeyEncoder();
  if(native)return native.utf8ByteLength(text);
  return utf8ByteLengthFallback(text);
}

export function sliceUtf8FromByteOffset(text:string,skipBytes:number):string|null{
  if(skipBytes<=0)return text;
  const native=getNativeTerminalKeyEncoder();
  if(native && Number.isSafeInteger(skipBytes))return native.sliceUtf8FromByteOffset(text,skipBytes);
  return sliceUtf8FromByteOffsetFallback(text,skipBytes);
}

export function trimUtf8Tail(
  text:string,
  maxBytes:number,
  knownBytes?:number
):{text:string;bytes:number}{
  if(maxBytes<=0 || !text)return {text:'',bytes:0};
  const native=getNativeTerminalKeyEncoder();
  if(native && Number.isSafeInteger(maxBytes))return native.trimUtf8Tail(text,maxBytes);
  return trimUtf8TailFallback(text,maxBytes,knownBytes);
}

export function formatShellName(raw:string):string{
  const trimmed=raw.trim();
  if(!trimmed)return 'Shell';
  const base=trimmed.split(/[\\/]/).filter(Boolean).at(-1)||trimmed;
  return base.replace(/\.exe$/i,'') || base;
}

type TerminalOp={kind:'reset'}|{kind:'write';data:string};

export interface RepoTerminalControllerOptions{
  repo:RepoStore;
  root:()=>string;
  active:()=>boolean;
  onCloseView:()=>void;
  onInteractedChange?:(root:string,interacted:boolean)=>void;
  clientId?:string;
  resizeDebounceMs?:number;
  batchOutput?:boolean;
  readClipboardText?:()=>Promise<string>;
  confirmMultilinePaste?:(info:MultilinePasteConfirmInfo)=>Promise<boolean>;
  fontSizeStorage?:TerminalFontSizeStorage;
  onToast?:(message:string,tone?:SemanticTone)=>void;
}

export function createRepoTerminalController(options:RepoTerminalControllerOptions){
  return createTerminalController(options);
}

function createTerminalController(options:RepoTerminalControllerOptions,onFontReady?:()=>void){
  const repo=options.repo;
  const cache=getStoreCache(repo,options.clientId);
  const engine=cache.engine;
  engine.resetActiveSession();
  const clientId=options.clientId ?? cache.clientId;
  const resizeDebounceMs=options.resizeDebounceMs ?? DEFAULT_RESIZE_DEBOUNCE_MS;
  const batchOutput=Boolean(options.batchOutput);
  const notifyToast=options.onToast ?? ((message,tone)=>pushToast(message,tone));
  const fontSizeStorage=options.fontSizeStorage ?? Storage;

  const shell=signal('');
  const title=signal('');
  const status=signal<TerminalStatus>('running');
  const exitCode=signal<number|null>(null);
  const generation=signal<number|null>(null);
  const cursor=signal(0);
  const interacted=signal(false);
  const fontSize=signal(repo.mobile?MOBILE_TERMINAL_FONT_SIZE_DEFAULT:DESKTOP_TERMINAL_FONT_SIZE_DEFAULT);
  const localSize=signal<TerminalSize|null>(null);
  const remoteSize=signal<TerminalSize|null>(null);
  const activeClientId=signal<string|null>(null);
  const attached=signal(false);
  const attaching=signal(false);
  const inputSuspended=signal(false);
  const linkRecoveryPending=signal(false);
  const restarting=signal(false);
  const closing=signal(false);
  const closedByRemote=signal(false);
  const attachError=signal('');

  let disposed=false;
  let fontSizeDirty=false;
  let termRef:TerminalRefLike|null=null;
  let pendingOps:TerminalOp[]=[];
  let outputFlushHandle:number|ReturnType<typeof setTimeout>|null=null;
  let outputFlushIsRaf=false;
  let attachSeq=0;
  let registrationRoot='';
  let attachedRoot='';
  const explicitlyClosedRoots=new Set<string>();
  const lastNotifiedInteracted=new Map<string,boolean>();
  let lastSentSize:TerminalSize|null=null;
  let resizeTimer:ReturnType<typeof setTimeout>|undefined;
  let inputAbort=new AbortController();

  async function restoreFontSize(){
    try{
      const raw=await fontSizeStorage.getItem(MOBILE_TERMINAL_FONT_SIZE_STORAGE_KEY);
      if(disposed || fontSizeDirty || raw===null || !raw.trim())return;
      const parsed=Number(raw);
      if(Number.isFinite(parsed))fontSize.set(clampMobileTerminalFontSize(parsed));
    }catch{}
  }
  if(repo.mobile || options.fontSizeStorage){
    effect(()=>{
      untracked(()=>{
        void restoreFontSize().then(()=>{if(!disposed)onFontReady?.();});
      });
    });
  }

  function setFontSize(next:number):number{
    const clamped=clampMobileTerminalFontSize(next);
    fontSizeDirty=true;
    fontSize.set(clamped);
    try{
      void fontSizeStorage.setItem(MOBILE_TERMINAL_FONT_SIZE_STORAGE_KEY,String(clamped)).catch(()=>{});
    }catch{}
    return clamped;
  }

  function stepFontSize(delta:number):number{
    return setFontSize(untracked(fontSize)+delta);
  }

  function handleTitleChange(nextTitle:string){
    const trimmed=nextTitle.trim();
    title.set(trimmed);
    const root=untracked(options.root);
    if(root)engine.setTitle(root,trimmed);
  }

  function updateInteracted(root:string,next:boolean){
    if(!root)return;
    engine.setInteracted(root,next);
    if(untracked(options.root)===root){
      interacted.set(next);
    }
    if(lastNotifiedInteracted.get(root)!==next){
      lastNotifiedInteracted.set(root,next);
      options.onInteractedChange?.(root,next);
    }
  }

  const disconnected=computed(()=>repo.disconnected());
  const canSendInput=computed(()=>
    Boolean(options.root())
    && Boolean(options.active())
    && !disconnected()
    && attached()
    && !inputSuspended()
    && !restarting()
    && !closing()
    && status()==='running'
  );
  const isSizeOwner=computed(()=>{
    const owner=activeClientId();
    return owner===null || owner===clientId;
  });
  const sizeMismatched=computed(()=>{
    const local=localSize(),remote=remoteSize();
    return Boolean(local && remote && (local.cols!==remote.cols || local.rows!==remote.rows));
  });
  const needsFit=computed(()=>
    !disconnected()
    && attached()
    && status()==='running'
    && (!isSizeOwner() || sizeMismatched())
  );
  const canFit=computed(()=>
    Boolean(options.root())
    && Boolean(options.active())
    && !disconnected()
    && !attaching()
    && !restarting()
    && !closing()
    && status()==='running'
    && Boolean(localSize() || remoteSize())
  );
  const syncLabel=computed(()=>{
    if(disconnected())return '已断开';
    if(attaching() || restarting())return '正在同步';
    if(!attached())return '未连接';
    if(!isSizeOwner())return '其他端主导';
    if(sizeMismatched())return '尺寸待适配';
    return '已同步';
  });
  const sizeLabel=computed(()=>{
    const size=remoteSize()??localSize();
    return size?`${size.cols}x${size.rows}`:'';
  });

  function cancelOutputFlush(){
    if(outputFlushHandle===null)return;
    if(outputFlushIsRaf && typeof cancelAnimationFrame==='function'){
      cancelAnimationFrame(outputFlushHandle as number);
    }else{
      clearTimeout(outputFlushHandle as ReturnType<typeof setTimeout>);
    }
    outputFlushHandle=null;
    outputFlushIsRaf=false;
  }

  function applyFlushedOutput(flushed:NativeTerminalOutputBatch){
    emitWrite(flushed.data);
    cursor.set(flushed.cursor);
  }

  function flushOutputBatch(){
    cancelOutputFlush();
    const flushed=engine.flushOutputBatch();
    if(flushed)applyFlushedOutput(flushed);
  }

  function scheduleOutputFlush(){
    if(outputFlushHandle!==null)return;
    if(typeof requestAnimationFrame==='function'){
      outputFlushIsRaf=true;
      outputFlushHandle=requestAnimationFrame(()=>{
        outputFlushHandle=null;
        outputFlushIsRaf=false;
        if(disposed)return;
        flushOutputBatch();
      });
    }else{
      outputFlushIsRaf=false;
      outputFlushHandle=setTimeout(()=>{
        outputFlushHandle=null;
        if(disposed)return;
        flushOutputBatch();
      },0);
    }
  }

  function emitReset(){
    flushOutputBatch();
    if(termRef){
      termRef.reset();
    }else{
      pendingOps=[{kind:'reset'}];
    }
  }

  function emitWrite(data:string){
    if(!data)return;
    if(termRef){
      termRef.write(data);
    }else{
      pendingOps.push({kind:'write',data});
    }
  }

  function clearInput(){
    termRef?.clearInput();
  }

  function bindTerminal(ref:TerminalRefLike|null){
    termRef=ref;
    if(termRef && pendingOps.length){
      const ops=pendingOps;
      pendingOps=[];
      for(const op of ops){
        if(op.kind==='reset')termRef.reset();
        else termRef.write(op.data);
      }
    }
  }

  function clearResizeTimer(){
    if(resizeTimer!==undefined){
      clearTimeout(resizeTimer);
      resizeTimer=undefined;
    }
  }

  // Remounted views reuse clientId, so registration and release must stay ordered on the host.
  function runForRoot<T>(root:string,run:()=>Promise<T>):Promise<T>{
    const previous=cache.pendingRequests.get(root);
    const result=previous?previous.then(run,run):run();
    cache.pendingRequests.set(root,result);
    const clear=()=>{
      if(cache.pendingRequests.get(root)===result)cache.pendingRequests.delete(root);
    };
    void result.then(clear,clear);
    return result;
  }

  function releaseRegistration(online:boolean){
    flushOutputBatch();
    const root=registrationRoot;
    registrationRoot='';
    attachedRoot='';
    if(!root || !online)return;
    const payload:TerminalDetachRequest={root,clientId};
    void runForRoot(root,()=>repo.request(TERMINAL_ROUTES.detach,payload)).catch(()=>{});
  }

  function isActivelyTargeting(root:string):boolean{
    return !disposed && Boolean(untracked(options.active)) && untracked(options.root)===root && !untracked(disconnected);
  }

  function requestRegistration(
    route:typeof TERMINAL_ROUTES.attach|typeof TERMINAL_ROUTES.resume|typeof TERMINAL_ROUTES.restart,
    payload:TerminalAttachRequest|TerminalRestartRequest,
    seq:number
  ){
    return runForRoot(payload.root,async()=>{
      if(seq!==attachSeq || !isActivelyTargeting(payload.root))return;
      registrationRoot=payload.root;
      return repo.request<TerminalAttachResponse|null>(route,payload);
    });
  }

  function applyAttachResponse(
    root:string,
    res:TerminalAttachResponse,
    meta:{isRestart:boolean;passive:boolean;sentSize:TerminalSize|null;useCachedCursor:boolean}
  ){
    flushOutputBatch();
    const {isRestart,passive,sentSize,useCachedCursor}=meta;
    const plan=engine.applyAttachResponse({
      root,
      inputStream:res.inputStream??null,
      generation:res.generation,
      status:res.status,
      interacted:typeof res.interacted==='boolean'?res.interacted:null,
      reset:res.reset,
      startOffset:res.startOffset,
      cursor:res.cursor,
      data:res.data,
      isRestart,
      useCachedCursor
    });

    if(plan.title!==undefined && plan.title!==null){
      title.set(plan.title);
    }
    if(plan.reset){
      emitReset();
    }
    emitWrite(plan.write);

    if(plan.resetInput){
      abortInputRequests();
      keyBar.resetModifiers();
    }

    attachedRoot=root;
    lastSentSize=sentSize?{...sentSize}:null;

    batch(()=>{
      attached.set(true);
      inputSuspended.set(false);
      attaching.set(false);
      restarting.set(false);
      closedByRemote.set(false);
      attachError.set('');
      generation.set(res.generation);
      cursor.set(res.cursor);
      shell.set(res.shell);
      status.set(res.status);
      exitCode.set(res.exitCode);
      remoteSize.set({cols:res.cols,rows:res.rows});
      activeClientId.set(res.activeClientId);
    });
    updateInteracted(root,plan.interacted);

    const queued=engine.takePendingEvents();
    for(const raw of queued){
      const event=fromNativeStreamEvent(raw);
      if(event.kind==='resync' && (untracked(attaching) || untracked(restarting))){
        continue;
      }
      handleStreamEvent(event);
    }

    const latestLocal=untracked(localSize);
    if(
      !disposed
      && untracked(attached)
      && untracked(status)==='running'
      && latestLocal
      && (!lastSentSize || lastSentSize.cols!==latestLocal.cols || lastSentSize.rows!==latestLocal.rows)
    ){
      void sendResize(root,latestLocal,{focus:!passive && !lastSentSize,force:false});
    }

    if(!passive && !repo.mobile && res.status==='running'){
      termRef?.focus();
    }
  }

  function markRemoteClosed(root:string){
    flushOutputBatch();
    clearPendingInput();
    keyBar.resetModifiers();
    engine.removeRepo(root);
    engine.clearPendingEvents();
    attachedRoot='';
    registrationRoot='';
    batch(()=>{
      attaching.set(false);
      attached.set(false);
      status.set('exited');
      exitCode.set(null);
      closedByRemote.set(true);
      attachError.set('');
    });
    updateInteracted(root,false);
  }

  function startAttach(root:string,opts:{resetCursor?:boolean;forceFit?:boolean;resumeOnly?:boolean}={}){
    if(disposed || !root || !untracked(options.active) || untracked(disconnected))return;
    flushOutputBatch();
    if(opts.resetCursor){
      clearPendingInput();
      keyBar.resetModifiers();
      attached.set(false);
    }
    const existingOnly=Boolean(opts.resumeOnly) || (attachedRoot===root && !!repo.request.foregroundRevision);
    explicitlyClosedRoots.delete(root);
    const seq=++attachSeq;
    if(!untracked(attaching))engine.clearPendingEvents();
    clearResizeTimer();

    const cachedCursor=engine.prepareAttach(root,Boolean(opts.resetCursor));
    const activeInputStream=engine.inputStream;
    const local=untracked(localSize);
    const payload:TerminalAttachRequest={
      root,
      clientId,
      focus:!existingOnly,
      ...(activeInputStream?{inputStream:activeInputStream}:{}),
      ...(opts.forceFit?{forceFit:true}:{}),
      ...(local?{cols:local.cols,rows:local.rows}:{}),
      ...(cachedCursor?{generation:cachedCursor.generation,cursor:cachedCursor.cursor}:{})
    };

    batch(()=>{
      attaching.set(true);
      attachError.set('');
    });

    const route=existingOnly?TERMINAL_ROUTES.resume:TERMINAL_ROUTES.attach;
    void requestRegistration(route,payload,seq).then(res=>{
      if(res===undefined || seq!==attachSeq || !isActivelyTargeting(root))return;
      if(res===null){
        markRemoteClosed(root);
        return;
      }
      applyAttachResponse(root,res,{
        isRestart:false,
        passive:existingOnly,
        sentSize:local,
        useCachedCursor:cachedCursor!==null
      });
    }).catch(error=>{
      if(disposed || seq!==attachSeq || isAbortError(error))return;
      const queued=engine.takePendingEvents();
      batch(()=>{
        attaching.set(false);
        if(!existingOnly)attached.set(false);
        attachError.set(formatAccessError(error,'连接终端失败'));
      });
      if(existingOnly){
        for(const raw of queued){
          const event=fromNativeStreamEvent(raw);
          if(event.kind!=='resync')handleStreamEvent(event);
        }
      }
    });
  }

  function applyOutputEvent(event:TerminalOutputEvent){
    const result=engine.ingestOutput(
      event.root,
      event.generation,
      event.startOffset,
      event.cursor,
      event.data
    );
    if(result.flushed){
      cancelOutputFlush();
      applyFlushedOutput(result.flushed);
    }
    if(result.action==='reattachReset'){
      cancelOutputFlush();
      startAttach(event.root,{resetCursor:true});
      return;
    }
    if(result.action==='reattach'){
      cancelOutputFlush();
      startAttach(event.root);
      return;
    }
    if(result.action==='buffered'){
      if(batchOutput){
        scheduleOutputFlush();
      }else{
        flushOutputBatch();
      }
    }
  }

  function handleStreamEvent(event:TerminalStreamEvent){
    if(disposed)return;
    const root=untracked(options.root);
    if(!root)return;
    const rootMatches=event.root===root || (event.kind==='resync' && event.root==='*');
    if(!rootMatches)return;
    if(event.peerId && event.peerId!==repo.peerId)return;
    if(!untracked(options.active))return;

    if(untracked(attaching) || untracked(restarting)){
      engine.pushPendingEvent(root,toNativeStreamEvent(event));
      return;
    }
    if(!untracked(attached))return;

    if(event.kind==='output'){
      applyOutputEvent(event);
      return;
    }
    if(event.kind==='state'){
      const currentGen=untracked(generation);
      if(currentGen!==null && event.generation<currentGen)return;
      flushOutputBatch();
      if(currentGen!==null && event.generation>currentGen){
        startAttach(event.root,{resetCursor:true});
        return;
      }
      if(event.status==='exited'){
        clearPendingInput();
        keyBar.resetModifiers();
      }
      engine.noteStateGeneration(event.generation);
      batch(()=>{
        generation.set(event.generation);
        status.set(event.status);
        exitCode.set(event.exitCode);
        shell.set(event.shell);
        remoteSize.set({cols:event.cols,rows:event.rows});
        activeClientId.set(event.activeClientId);
      });
      if(typeof event.interacted==='boolean'){
        updateInteracted(event.root,event.interacted);
      }
      return;
    }
    if(event.kind==='resync'){
      const action=engine.evaluateResync(root,event.root,event.generation);
      if(action==='ignore')return;
      startAttach(root,{
        resumeOnly:true,
        resetCursor:action==='resumeReset'
      });
      return;
    }
    if(event.kind==='closed'){
      const currentGen=untracked(generation);
      if(currentGen!==null && event.generation<currentGen)return;
      markRemoteClosed(event.root);
    }
  }

  async function sendResize(
    root:string,
    size:TerminalSize,
    opts:{focus:boolean;force:boolean}
  ):Promise<boolean>{
    if(disposed || !root || !untracked(options.active) || untracked(disconnected))return false;
    const payload:TerminalResizeRequest={
      root,
      clientId,
      cols:size.cols,
      rows:size.rows,
      focus:opts.focus,
      force:opts.force
    };
    // The keyboard can return to the previous size before this request completes.
    const seq=attachSeq;
    const previous=lastSentSize;
    const sent={...size};
    lastSentSize=sent;
    try{
      const res=await repo.request<TerminalResizeResponse>(TERMINAL_ROUTES.resize,payload);
      if(disposed || seq!==attachSeq || lastSentSize!==sent || untracked(options.root)!==root)return false;
      batch(()=>{
        remoteSize.set({cols:res.cols,rows:res.rows});
        activeClientId.set(res.activeClientId);
      });
      return true;
    }catch(error){
      if(seq!==attachSeq || lastSentSize!==sent)return false;
      lastSentSize=previous;
      if(!disposed && opts.force){
        const msg=formatAccessError(error,'适配终端尺寸失败');
        attachError.set(msg);
        notifyToast(msg,'danger');
      }
      return false;
    }
  }

  function handleResize(cols:number,rows:number){
    const nextCols=Math.max(1,Math.trunc(cols));
    const nextRows=Math.max(1,Math.trunc(rows));
    const prev=untracked(localSize);
    if(prev && prev.cols===nextCols && prev.rows===nextRows)return;
    const nextSize:TerminalSize={cols:nextCols,rows:nextRows};
    localSize.set(nextSize);

    const root=untracked(options.root);
    if(!root || !untracked(options.active) || untracked(disconnected) || !untracked(attached) || untracked(status)!=='running'){
      return;
    }
    clearResizeTimer();
    if(lastSentSize && lastSentSize.cols===nextCols && lastSentSize.rows===nextRows)return;

    const isInitial=!lastSentSize;
    if(isInitial || resizeDebounceMs<=0){
      void sendResize(root,nextSize,{focus:isInitial,force:false});
      return;
    }
    resizeTimer=setTimeout(()=>{
      resizeTimer=undefined;
      const latest=untracked(localSize);
      const current=untracked(options.root);
      if(!latest || !current || current!==root || !untracked(attached) || untracked(disconnected))return;
      if(lastSentSize && lastSentSize.cols===latest.cols && lastSentSize.rows===latest.rows)return;
      void sendResize(current,latest,{focus:false,force:false});
    },resizeDebounceMs);
  }

  function abortInputRequests(){
    inputAbort.abort();
    inputAbort=new AbortController();
  }

  function clearPendingInput(){
    abortInputRequests();
    engine.clearPendingInput();
  }

  function pumpInput(){
    const root=attachedRoot;
    if(!root || !isActivelyTargeting(root) || !untracked(canSendInput)){
      if(engine.pendingInputBytes>0)clearPendingInput();
      return;
    }
    const chunks=engine.drainInputChunks();
    for(const chunk of chunks){
      if(!isActivelyTargeting(root) || !untracked(canSendInput)){
        clearPendingInput();
        return;
      }
      void sendInputChunk({
        root,clientId,data:chunk.data,
        ...(chunk.stream && chunk.seq!==undefined && chunk.seq!==null
          ? {order:{stream:chunk.stream,seq:chunk.seq}}
          : {})
      },chunk.ticket,inputAbort.signal);
    }
  }

  async function sendInputChunk(req:TerminalInputRequest,ticket:number,signal:AbortSignal){
    const {root}=req;
    try{
      const result=await repo.request<TerminalInputResponse>(TERMINAL_ROUTES.input,req,{signal});
      if(signal.aborted || !isActivelyTargeting(root))return;
      engine.ackInputChunk(ticket);
      if(!result?.buffered)updateInteracted(root,true);
      pumpInput();
    }catch(error){
      if(signal.aborted || !isActivelyTargeting(root))return;
      clearPendingInput();
      keyBar.resetModifiers();
      const msg=formatAccessError(error,'发送终端输入失败');
      if(msg.includes('终端会话已退出')){
        // The state event carries the final exit code and may follow the RPC error.
        batch(()=>{
          inputSuspended.set(true);
          status.set('exited');
        });
        return;
      }
      if(isDisconnectError(error,msg)){
        flushOutputBatch();
        attachSeq++;
        engine.clearPendingEvents();
        batch(()=>{
          attaching.set(false);
          attached.set(false);
          attachError.set(msg);
        });
        return;
      }else if(req.order || msg.includes('终端会话尚未启动')){
        inputSuspended.set(true);
        startAttach(root,{resumeOnly:true});
        return;
      }
      attachError.set(msg);
    }
  }

  function enqueueInput(data:string){
    if(!data || attachedRoot!==untracked(options.root) || !untracked(canSendInput))return;
    if(!engine.enqueueInput(data)){
      notifyToast('终端输入积压超过 4 MiB，本次未发送','danger');
      return;
    }
    pumpInput();
  }

  async function fitScreen():Promise<boolean>{
    const root=untracked(options.root);
    if(!root || !untracked(canFit))return false;
    const target=untracked(localSize)??untracked(remoteSize);
    if(!target)return false;
    clearResizeTimer();
    return sendResize(root,target,{focus:true,force:true});
  }

  const keyBar=createTerminalKeyBarController({
    sendInput:data=>enqueueInput(data),
    clearInput,
    onFitScreen:()=>{void fitScreen();},
    readClipboardText:options.readClipboardText,
    confirmMultilinePaste:options.confirmMultilinePaste,
    onError:message=>notifyToast(message,'danger'),
    disabled:()=>!canSendInput(),
    fitDisabled:()=>!canFit()
  });

  function handleData(rawData:string){
    if(!rawData)return;
    if(untracked(status)==='exited'){
      if(rawData==='\r' || rawData==='\n' || rawData==='\r\n'){
        clearInput();
        void restart();
      }
      return;
    }
    if(!untracked(canSendInput))return;
    const {data}=keyBar.applyDirectInput(rawData);
    if(!data)return;
    enqueueInput(data);
  }

  async function restart():Promise<boolean>{
    const root=untracked(options.root);
    if(!root || !isActivelyTargeting(root) || untracked(restarting) || untracked(closing))return false;
    flushOutputBatch();
    explicitlyClosedRoots.delete(root);
    const seq=++attachSeq;
    engine.clearPendingEvents();
    clearResizeTimer();
    clearPendingInput();
    clearInput();
    keyBar.resetModifiers();

    batch(()=>{
      restarting.set(true);
      attachError.set('');
    });

    const local=untracked(localSize);
    const payload:TerminalRestartRequest={
      root,
      clientId,
      ...(local?{cols:local.cols,rows:local.rows}:{})
    };
    try{
      const res=await requestRegistration(TERMINAL_ROUTES.restart,payload,seq);
      if(!res || seq!==attachSeq || !isActivelyTargeting(root))return false;
      applyAttachResponse(root,res,{isRestart:true,passive:false,sentSize:local,useCachedCursor:false});
      return true;
    }catch(error){
      if(disposed || seq!==attachSeq || isAbortError(error))return false;
      engine.clearPendingEvents();
      batch(()=>{
        attached.set(false);
        restarting.set(false);
        attachError.set(formatAccessError(error,'重启终端失败'));
      });
      return false;
    }
  }

  async function closeTerminal():Promise<boolean>{
    const root=untracked(options.root);
    if(!root || untracked(closing))return false;
    flushOutputBatch();
    explicitlyClosedRoots.add(root);
    closing.set(true);
    attachSeq++;
    engine.clearPendingEvents();
    clearResizeTimer();
    clearPendingInput();
    keyBar.resetModifiers();

    try{
      await runForRoot(root,()=>repo.request<TerminalCloseResponse>(TERMINAL_ROUTES.close,{
        root
      } satisfies TerminalCloseRequest));
      engine.removeRepo(root);
      engine.resetActiveSession();
      if(registrationRoot===root)registrationRoot='';
      if(attachedRoot===root)attachedRoot='';
      title.set('');
      emitReset();
      batch(()=>{
        attached.set(false);
        attaching.set(false);
        restarting.set(false);
        closedByRemote.set(false);
        attachError.set('');
        status.set('exited');
        exitCode.set(null);
        generation.set(null);
        cursor.set(0);
      });
      updateInteracted(root,false);
      options.onCloseView();
      return true;
    }catch(error){
      explicitlyClosedRoots.delete(root);
      if(!disposed){
        const msg=formatAccessError(error,'关闭终端失败');
        batch(()=>{
          attached.set(false);
          attachError.set(msg);
        });
        notifyToast(msg,'danger');
      }
      return false;
    }finally{
      if(!disposed)closing.set(false);
    }
  }

  function reconnect(){
    const root=untracked(options.root);
    if(!root || !untracked(options.active) || untracked(disconnected))return;
    startAttach(root);
  }

  const stopTerminalEvents=repo.request.subscribeTerminal?.(handleStreamEvent);
  const stopTopicEvents=repo.request.subscribe?.(topic=>{
    if(disposed)return;
    if(topic==='peer-link-changed' && repo.peerId){
      flushOutputBatch();
      clearPendingInput();
      keyBar.resetModifiers();
      batch(()=>{
        attached.set(false);
        linkRecoveryPending.set(true);
      });
      return;
    }
    if(topic!=='*')return;
    const root=untracked(options.root);
    if(
      root
      && untracked(options.active)
      && !untracked(disconnected)
      && !untracked(attached)
      && !untracked(attaching)
      && !untracked(restarting)
      && !untracked(closing)
      && untracked(attachError)
    ){
      startAttach(root);
    }
  });

  effect(()=>{
    if(!linkRecoveryPending() || restarting() || closing())return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled || disposed || !untracked(linkRecoveryPending) || untracked(restarting) || untracked(closing))return;
      linkRecoveryPending.set(false);
      const root=untracked(options.root);
      if(!root || !isActivelyTargeting(root) || untracked(closedByRemote) || explicitlyClosedRoots.has(root))return;
      attached.set(false);
      startAttach(root);
    });
    return ()=>{cancelled=true;};
  });

  let initialized=false;
  let prevRoot='';
  let prevDisconnected=false;
  let lifecycleSyncSeq=0;

  effect(()=>{
    const root=options.root();
    const isActive=Boolean(options.active());
    const isOff=disconnected();
    const seq=++lifecycleSyncSeq;

    queueMicrotask(()=>{
      if(disposed || seq!==lifecycleSyncSeq)return;
      const rootChanged=initialized && root!==prevRoot;
      const wasOff=prevDisconnected;
      initialized=true;
      prevRoot=root;
      prevDisconnected=isOff;

      if(rootChanged){
        flushOutputBatch();
        attachSeq++;
        clearResizeTimer();
        abortInputRequests();
        engine.resetActiveSession();
        keyBar.resetModifiers();
        releaseRegistration(!wasOff);
        lastSentSize=null;
        title.set('');
        emitReset();
        batch(()=>{
          attached.set(false);
          attaching.set(false);
          restarting.set(false);
          closedByRemote.set(false);
          attachError.set('');
          shell.set('');
          status.set('running');
          exitCode.set(null);
          generation.set(null);
          cursor.set(0);
          interacted.set(Boolean(root && engine.isInteracted(root)));
          remoteSize.set(null);
          activeClientId.set(null);
        });
        if(isActive && !isOff && root){
          startAttach(root);
        }
        return;
      }

      if(!isActive){
        flushOutputBatch();
        attachSeq++;
        clearResizeTimer();
        abortInputRequests();
        engine.detachView();
        keyBar.resetModifiers();
        releaseRegistration(!isOff);
        batch(()=>{
          attached.set(false);
          attaching.set(false);
          restarting.set(false);
        });
        return;
      }

      if(isOff){
        flushOutputBatch();
        attachSeq++;
        clearResizeTimer();
        abortInputRequests();
        engine.detachView();
        keyBar.resetModifiers();
        releaseRegistration(false);
        batch(()=>{
          attached.set(false);
          attaching.set(false);
          restarting.set(false);
        });
        return;
      }

      if(root && !untracked(attached) && !untracked(attaching) && !untracked(restarting) && !untracked(closing)){
        startAttach(root);
      }
    });
  });

  const foregroundRevision=repo.request.foregroundRevision;
  if(foregroundRevision){
    let syncedRevision=untracked(foregroundRevision);
    effect(()=>{
      const revision=foregroundRevision();
      if(revision===syncedRevision)return;
      const root=options.root();
      const visible=root && isActivelyTargeting(root) && !closing();
      if(visible && (attaching() || restarting()))return;
      syncedRevision=revision;
      if(visible && attachedRoot===root){
        queueMicrotask(()=>{
          if(disposed || syncedRevision!==revision || attachedRoot!==root || !isActivelyTargeting(root))return;
          if(untracked(closing) || untracked(attaching) || untracked(restarting))return;
          startAttach(root);
        });
      }
    });
  }

  function dispose(){
    if(disposed)return;
    cancelOutputFlush();
    engine.flushOutputBatch();
    disposed=true;
    attachSeq++;
    clearResizeTimer();
    abortInputRequests();
    engine.resetActiveSession();
    stopTerminalEvents?.();
    stopTopicEvents?.();
    releaseRegistration(!untracked(disconnected));
    termRef=null;
  }

  cleanup(dispose);

  return {
    clientId,
    shell,
    title,
    status,
    exitCode,
    generation,
    cursor,
    interacted,
    fontSize,
    localSize,
    remoteSize,
    activeClientId,
    attached,
    attaching,
    restarting,
    closing,
    closedByRemote,
    attachError,
    disconnected,
    canSendInput,
    canFit,
    needsFit,
    isSizeOwner,
    sizeMismatched,
    syncLabel,
    sizeLabel,
    keyBar,
    bindTerminal,
    handleData,
    handleTitleChange,
    handleResize,
    setFontSize,
    stepFontSize,
    fitScreen,
    restart,
    closeTerminal,
    reconnect,
    dispose,
    getCachedState:(root=untracked(options.root))=>toCacheEntry(root?engine.cachedState(root):null)
  };
}

export type RepoTerminalController=ReturnType<typeof createRepoTerminalController>;

export type RepoTerminalLayout='drawer'|'fullscreen';

export interface RepoTerminalProps{
  repo:RepoStore;
  root:string;
  active:()=>boolean;
  onCloseView:()=>void;
  layout?:RepoTerminalLayout;
  maximized?:()=>boolean;
  onToggleMaximize?:()=>void;
  onCollapse?:()=>void;
  onInteractedChange?:(root:string,interacted:boolean)=>void;
}

function MobileTerminalButton(p:{
  icon:SymbolName;
  label:string;
  hint:string;
  selected?:boolean;
  disabled?:boolean;
  busy?:boolean;
  onPress:()=>void;
}){
  const target=mobileTouchSize()??44;
  return <Button
    focusable={false}
    accessibilityLabel={p.label}
    accessibilityHint={p.hint}
    selected={p.selected}
    disabled={p.disabled || p.busy}
    busy={p.busy}
    onPressDown={hapticSelection}
    onPress={p.onPress}
    class={'items-center justify-center rounded-lg active:bg-accent '+(p.busy?'':'disabled:opacity-40 ')+focusRingClass}
    classList={{'bg-action-soft':!!p.selected}}
    activeStyle={pressScale(true)}
    hitSlop={{top:space.xs,bottom:space.xs}}
    style={{width:target,height:target-2*space.xs,flexShrink:0,...pressTransition(true)}}>
    <If when={p.busy} else={<Glyph name={p.icon} size={18} tone={p.selected?'action-soft':'muted'}/>}>
      <Spinner size={16}/>
    </If>
  </Button>;
}

// The published nsh-base 0.10.0 linked with our Rust extensions still uses fixed ANSI colors.
export function terminalOutputFilter(mobile:boolean){
  if(mobile)return undefined;
  return colorScheme()==='dark'
    ? 'contrast(0.7) brightness(1.2)'
    : 'brightness(0.45) saturate(1.8) hue-rotate(-12deg)';
}

export function RepoTerminal(p:RepoTerminalProps){
  const r=p.repo;
  const fontReady=signal(!r.mobile);
  const sizeReady=signal(false);
  const viewportHeight=signal(0);
  const layoutReady=computed(()=>!r.mobile || (sizeReady() && viewportHeight()>0));
  const ctrl=createTerminalController({
    repo:r,
    root:()=>p.root,
    active:()=>p.active() && layoutReady(),
    batchOutput:true,
    onCloseView:()=>p.onCloseView(),
    onInteractedChange:(root,interacted)=>p.onInteractedChange?.(root,interacted)
  },()=>fontReady.set(true));

  const metrics=computed(()=>{
    // Terminal scales both metrics with the app. Keep its grid in terminal points.
    const scale=fontScale();
    const fontSize=ctrl.fontSize()/scale;
    const lineHeight=terminalLineHeight(ctrl.fontSize());
    if(!r.mobile)return {fontSize,lineHeight:lineHeight/scale,paddingTop:space.sm,paddingBottom:space.sm};
    // Native rows are bottom-aligned. Fit whole rows in device pixels and leave the remainder below.
    const ratio=pixelRatio();
    const row=Math.round(lineHeight*ratio);
    const padding=Math.round(MOBILE_TERMINAL_PADDING_Y*ratio);
    const available=Math.max(0,Math.round(viewportHeight()*ratio)-2*padding);
    return {
      fontSize,
      lineHeight:row/ratio/scale,
      paddingTop:padding/ratio,
      paddingBottom:(padding+available%row)/ratio
    };
  });

  const isDrawer=computed(()=>!r.mobile && (p.layout??'drawer')==='drawer');
  const isMaximized=computed(()=>Boolean(p.maximized?.()));
  const handleCollapse=()=>{
    if(p.onCollapse)p.onCollapse();
    else p.onCloseView();
  };

  const shellLabel=computed(()=>formatShellName(ctrl.shell()));
  const statusTone=computed<SemanticTone>(()=>{
    if(ctrl.disconnected())return 'danger';
    if(ctrl.attaching() || ctrl.restarting())return 'warning';
    if(ctrl.status()==='exited')return ctrl.exitCode()===0?'muted':'danger';
    if(!ctrl.attached())return 'muted';
    if(ctrl.needsFit())return 'warning';
    return 'success';
  });
  const statusText=computed(()=>{
    if(ctrl.disconnected())return '已断开';
    if(ctrl.restarting())return '正在重启';
    if(ctrl.attaching())return '正在连接';
    if(ctrl.status()==='exited'){
      if(ctrl.closedByRemote())return '已关闭';
      return ctrl.exitCode()!==null?`已退出 (${ctrl.exitCode()})`:'已退出';
    }
    return ctrl.attached()?'运行中':'未连接';
  });
  const metaSummary=computed(()=>{
    const showSync=ctrl.attached() && !ctrl.disconnected() && !ctrl.attaching() && !ctrl.restarting();
    const parts=[statusText(),ctrl.sizeLabel(),showSync?ctrl.syncLabel():''].filter(Boolean);
    return parts.join(' · ');
  });
  const mobileStatusMeta=computed(()=>{
    if(ctrl.disconnected())return '已断开';
    if(ctrl.restarting())return '重启中';
    if(ctrl.attaching())return '连接中';
    if(ctrl.status()==='exited'){
      if(ctrl.closedByRemote())return '已关闭';
      return ctrl.exitCode()!==null?`退出 ${ctrl.exitCode()}`:'已退出';
    }
    if(!ctrl.attached())return '未连接';
    return ctrl.sizeLabel() || '运行中';
  });
  const exitBannerMessage=computed(()=>{
    if(ctrl.closedByRemote())return '其他设备已关闭终端。按回车重启。';
    return ctrl.exitCode()!==null
      ? `Shell 已退出，退出码 ${ctrl.exitCode()}。按回车重启。`
      : 'Shell 已退出。按回车重启。';
  });
  const mobileBottomInset=computed(()=>terminalKeyBarBottomInset(r.mobile,keyboardFrame().height,safeArea().bottom));
  let terminal:TerminalRef|null=null;
  let terminalFocused=false;
  const bindMobileTerminal=(ref:TerminalRef|null)=>{
    terminal=ref;
    ctrl.bindTerminal(ref);
  };
  const toggleKeyboard=()=>{
    if(keyboardFrame().height>0)Keyboard.dismiss();
    else if(ctrl.canSendInput())terminal?.focus();
  };
  if(r.mobile){
    effect(()=>{
      if(!p.active() && terminalFocused)Keyboard.dismiss();
    });
    cleanup(BackHandler.on('press',()=>{
      if(!p.active() || !terminalFocused || keyboardFrame().height<=0)return false;
      Keyboard.dismiss();
      return true;
    }));
  }

  const renderTerminal=()=><View testID="repo-terminal" class="flex-1 bg-card" style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
    <If when={r.mobile} else={
      <View
        testID="terminal-status-bar"
        accessibilityLabel="终端状态栏"
        onAuxClick={e=>{if(e.button==='middle')handleCollapse();}}
        class="flex-row items-center justify-between gap-2 bg-sidebar border-b border-border px-3 py-1"
        style={{minHeight:isDrawer()?36:40}}>
        <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
          <View style={{flexShrink:0}}><Glyph name="terminal" size={14} tone="muted"/></View>
          <View style={{flexShrink:0}}>
            <StatusDot tone={statusTone()} pulse={ctrl.attaching() || ctrl.restarting()}/>
          </View>
          <Text
            testID="terminal-repo-name"
            class={`${typeClass.caption} font-semibold text-foreground`}
            style={{minWidth:0,flexShrink:1,maxWidth:140,numberOfLines:1,textOverflow:'ellipsis'}}>
            {repoBasename(p.root)}
          </Text>
          <Text class={captionClass} style={{flexShrink:0}}>/</Text>
          <Text
            testID="terminal-shell-name"
            class={`${typeClass.caption} font-medium text-foreground/85`}
            style={{fontFamily:codeFontFamily,minWidth:0,flexShrink:1,maxWidth:120,numberOfLines:1,textOverflow:'ellipsis'}}>
            {shellLabel()}
          </Text>
          <If when={!!ctrl.title()}>
            <Text
              testID="terminal-osc-title"
              class={`${typeClass.caption} text-foreground/80`}
              style={{minWidth:0,flexShrink:2,numberOfLines:1,textOverflow:'ellipsis'}}>
              {'· '+ctrl.title()}
            </Text>
          </If>
          <Text
            testID="terminal-status-meta"
            accessibilityLiveRegion="polite"
            class={captionClass}
            style={{...tabular,minWidth:0,flexShrink:2,numberOfLines:1,textOverflow:'ellipsis'}}>
            {'· '+metaSummary()}
          </Text>
        </View>

        <View class="flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
          <Action
            size="sm"
            compact
            variant={ctrl.needsFit()?'tonal':'ghost'}
            leadingIcon="focus"
            label="适配屏幕"
            hint="按窗口大小重绘宿主终端"
            disabled={!ctrl.canFit()}
            onPress={()=>void ctrl.fitScreen()}/>
          <IconButton
            size="sm"
            compact
            icon="refresh"
            label="重启终端"
            hint="重启宿主终端"
            busy={ctrl.restarting()}
            disabled={ctrl.disconnected() || ctrl.closing()}
            onPress={()=>void ctrl.restart()}/>
          <If when={!!p.onToggleMaximize}>
            <IconButton
              size="sm"
              compact
              icon={isMaximized()?'contract':'expand'}
              label={isMaximized()?'还原终端高度':'放大全屏'}
              hint={isMaximized()?'还原终端高度':'让终端占满工作区'}
              selected={isMaximized()}
              onPress={()=>p.onToggleMaximize?.()}/>
          </If>
          <IconButton
            size="sm"
            compact
            icon={isDrawer()?'chevronDown':'arrowLeft'}
            label={isDrawer()?'收起终端':'返回对话'}
            hint={isDrawer()?'收起终端，后台继续运行':'返回对话，终端在后台运行'}
            onPress={handleCollapse}/>
        </View>
      </View>
    }>
      <View
        testID="terminal-status-bar"
        class="flex-row items-center bg-sidebar border-b border-border"
        style={{
          paddingTop:safeArea().top+space.xs,
          paddingBottom:space.xs,
          paddingLeft:safeArea().left,
          paddingRight:safeArea().right,
          flexShrink:0
        }}>
        <MobileTerminalButton
          icon="back"
          label="返回对话"
          hint="返回对话，终端在后台运行"
          onPress={handleCollapse}/>
        <View class="flex-1" style={{minWidth:0,paddingRight:space.xs}}>
          <Text
            testID="terminal-shell-name"
            role="header"
            accessibilityLevel={2}
            class="text-foreground"
            style={{
              ...chatType.role,
              ...(ctrl.title()?{}:{fontFamily:codeFontFamily}),
              numberOfLines:1,textOverflow:'ellipsis'
            }}>
            {ctrl.title() || shellLabel()}
          </Text>
          <View class="flex-row items-center gap-1">
            <View style={{flexShrink:0}}>
              <StatusDot tone={statusTone()} pulse={ctrl.attaching() || ctrl.restarting()}/>
            </View>
            <Text
              testID="terminal-status-meta"
              accessibilityLiveRegion="polite"
              class={captionClass}
              style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {mobileStatusMeta()}
            </Text>
          </View>
        </View>
        <View class="flex-row items-center rounded-lg bg-muted/65" style={{flexShrink:0}}>
          <MobileTerminalButton
            icon="minus"
            label="减小终端字号"
            hint={`减小字号（当前 ${ctrl.fontSize()}pt）`}
            disabled={ctrl.fontSize()<=MOBILE_TERMINAL_FONT_SIZE_MIN}
            onPress={()=>ctrl.stepFontSize(-1)}/>
          <Text
            testID="terminal-font-size"
            accessibilityLabel={`终端字号 ${ctrl.fontSize()}pt`}
            class="text-foreground"
            style={{...chatType.role,...tabular,minWidth:space.xl,textAlign:'center',numberOfLines:1}}>
            {String(ctrl.fontSize())}
          </Text>
          <MobileTerminalButton
            icon="plus"
            label="增大终端字号"
            hint={`增大字号（当前 ${ctrl.fontSize()}pt）`}
            disabled={ctrl.fontSize()>=MOBILE_TERMINAL_FONT_SIZE_MAX}
            onPress={()=>ctrl.stepFontSize(1)}/>
        </View>
        <MobileTerminalButton
          icon="focus"
          label="适配屏幕"
          hint="按屏幕大小重绘宿主终端"
          selected={ctrl.needsFit()}
          disabled={!ctrl.canFit()}
          onPress={()=>void ctrl.fitScreen()}/>
        <MobileTerminalButton
          icon="refresh"
          label="重启终端"
          hint="重启宿主终端"
          busy={ctrl.restarting()}
          disabled={ctrl.disconnected() || ctrl.closing()}
          onPress={()=>void ctrl.restart()}/>
      </View>
    </If>

    <If when={ctrl.disconnected() || !!ctrl.attachError()}>
      <View
        testID="terminal-disconnect-banner"
        accessibilityLiveRegion="polite"
        class={`flex-row flex-wrap items-center justify-between gap-2 border-b border-border ${layoutSpace.rowPad}`}
        classList={{
          'bg-warning/10':ctrl.disconnected(),
          'bg-destructive/10':!ctrl.disconnected() && !!ctrl.attachError()
        }}
        style={r.mobile?{paddingLeft:safeArea().left+space.md,paddingRight:safeArea().right+space.md}:undefined}>
        <View class="flex-1 flex-row items-center gap-2" style={{minWidth:160,maxWidth:'100%'}}>
          <View style={{flexShrink:0}}>
            <StatusDot tone={ctrl.disconnected()?'warning':'danger'} activity={ctrl.disconnected()?'waiting':'static'}/>
          </View>
          <Text
            class={`flex-1 ${typeClass.caption} font-medium`}
            classList={{
              'text-foreground':ctrl.disconnected(),
              'text-destructive':!ctrl.disconnected()
            }}
            style={{minWidth:0}}>
            {ctrl.disconnected()
              ? '网络已断开。恢复后自动重连并续传。'
              : ctrl.attachError()}
          </Text>
        </View>
        <If when={!ctrl.disconnected() && !!ctrl.attachError()}>
          <View class="shrink-0">
            <Action
              size={r.mobile?'md':'sm'}
              compact={!r.mobile}
              touch={r.mobile}
              variant="secondary"
              label="重试连接"
              busy={ctrl.attaching()}
              busyLabel="连接中"
              onPress={()=>ctrl.reconnect()}/>
          </View>
        </If>
      </View>
    </If>

    <If when={ctrl.status()==='exited'}>
      <View
        testID="terminal-exited-banner"
        accessibilityLiveRegion="polite"
        class={`flex-row flex-wrap items-center justify-between gap-2 border-b border-border ${layoutSpace.rowPad}`}
        classList={{
          'bg-muted/80':ctrl.exitCode()===0 && !ctrl.closedByRemote(),
          'bg-destructive/10':ctrl.exitCode()!==0 || ctrl.closedByRemote()
        }}
        style={r.mobile?{paddingLeft:safeArea().left+space.md,paddingRight:safeArea().right+space.md}:undefined}>
        <View class="flex-1 flex-row items-center gap-2" style={{minWidth:160,maxWidth:'100%'}}>
          <View style={{flexShrink:0}}>
            <StatusDot tone={ctrl.exitCode()===0 && !ctrl.closedByRemote()?'muted':'danger'}/>
          </View>
          <Text
            class={`flex-1 ${typeClass.caption} font-medium text-foreground`}
            style={{minWidth:0,...tabular}}>
            {exitBannerMessage()}
          </Text>
        </View>
        <View class="shrink-0">
          <Action
            size={r.mobile?'md':'sm'}
            compact={!r.mobile}
            touch={r.mobile}
            variant="tonal"
            leadingIcon="refresh"
            label="重启"
            busy={ctrl.restarting()}
            busyLabel="正在重启"
            disabled={ctrl.disconnected() || ctrl.closing()}
            onPress={()=>void ctrl.restart()}/>
        </View>
      </View>
    </If>

    <View class={r.mobile?'flex-1 bg-card':'flex-1 bg-background'} style={{minWidth:0,minHeight:0}}
      onFocusIn={r.mobile?()=>{terminalFocused=true;}:undefined}
      onFocusOut={r.mobile?()=>{terminalFocused=false;}:undefined}>
      <Terminal
        testID="repo-terminal-view"
        ref={r.mobile?bindMobileTerminal:ctrl.bindTerminal}
        sendComposing={false}
        scrollback={1000}
        fontFamily={codeFontFamily}
        fontSize={metrics().fontSize}
        lineHeight={metrics().lineHeight}
        cursorClass={r.mobile?'bg-primary/70':'w-0.5 bg-ring'}
        accessibilityLabel={'仓库终端 '+repoBasename(p.root)}
        class={r.mobile?'flex-1 bg-card':'flex-1 bg-transparent text-foreground'}
        style={{
          filter:terminalOutputFilter(r.mobile),
          minWidth:0,
          minHeight:0,
          paddingLeft:r.mobile?safeArea().left+space.sm:space.md,
          paddingRight:r.mobile?safeArea().right+space.sm:space.md,
          paddingTop:metrics().paddingTop,
          paddingBottom:metrics().paddingBottom
        }}
        onLayout={r.mobile?e=>{
          const {width,height}=e.bounds.size;
          if(width>0 && height>0 && Math.abs(height-untracked(viewportHeight))>0.5)viewportHeight.set(height);
        }:undefined}
        onData={e=>ctrl.handleData(e.data)}
        onResize={e=>{
          if(e.cols<1 || e.rows<1)return;
          ctrl.handleResize(e.cols,e.rows);
          sizeReady.set(true);
        }}
        onTitleChange={e=>ctrl.handleTitleChange(e.title)}/>
    </View>

    <If when={r.mobile}>
      <TerminalKeyBar
        controller={ctrl.keyBar}
        disabled={()=>!ctrl.canSendInput()}
        onToggleKeyboard={toggleKeyboard}
        bottomInset={mobileBottomInset}/>
    </If>
  </View>;
  return <If when={fontReady()}>{renderTerminal()}</If>;
}
