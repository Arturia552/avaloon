import {
  getNativeSnapshotEngine,
  type NativeSnapshotEngine,
  type NativeSnapshotIngestResult
} from '../../shared/nativeEngines';
import type {BoardPost,RepoMessage,RepoSnapshot,RepoSnapshotResponse} from './repoTypes';

type StoredMessageDelta={
  base:WeakRef<RepoMessage[]>;
  updated:number[];
  attachmentsChanged:number[];
};

export type MessageDelta={
  updated:readonly number[];
  attachmentsChanged:readonly number[];
};

// Keep the exact delta base without retaining old message arrays.
const messageDeltas=new WeakMap<RepoMessage[],StoredMessageDelta>();
const messageCursors=new WeakMap<RepoMessage[],number|null>();
const boardPostCursors=new WeakMap<BoardPost[],number>();

function requireSnapshotEngine():NativeSnapshotEngine{
  const engine=getNativeSnapshotEngine();
  if(!engine)throw new Error('SnapshotEngine 原生模块未注册');
  return engine;
}

export function recordMessageCursor(messages:RepoMessage[],cursor:number|null):void{
  messageCursors.set(messages,cursor);
}

export function recordBoardPostCursor(boardPosts:BoardPost[],cursor:number):void{
  boardPostCursors.set(boardPosts,cursor);
}

export function boardPostCursor(boardPosts:BoardPost[]|undefined):number{
  if(!boardPosts?.length)return 0;
  const cached=boardPostCursors.get(boardPosts);
  if(cached!==undefined)return cached;
  const cursor=requireSnapshotEngine().boardPostCursor(boardPosts);
  boardPostCursors.set(boardPosts,cursor);
  return cursor;
}

export function recordMessageDelta(
  messages:RepoMessage[],
  base:RepoMessage[],
  updated:number[],
  attachmentsChanged:number[],
  cursor:number|null
):void{
  messageCursors.set(messages,cursor);
  messageDeltas.set(messages,{
    base:new WeakRef(base),
    updated,
    attachmentsChanged
  });
}

export function messageCursor(messages:RepoMessage[]):number|null{
  const cached=messageCursors.get(messages);
  if(cached!==undefined)return cached;
  const cursor=requireSnapshotEngine().messageCursor(messages.map(message=>({id:message.id??null})));
  messageCursors.set(messages,cursor);
  return cursor;
}

export function messageAppendBase(messages:RepoMessage[]){
  const delta=messageDeltas.get(messages);
  return delta && !delta.updated.length?delta.base.deref():undefined;
}

export function messageDelta(messages:RepoMessage[],base:RepoMessage[]):MessageDelta|undefined{
  const delta=messageDeltas.get(messages);
  if(!delta || delta.base.deref()!==base)return undefined;
  return {updated:delta.updated,attachmentsChanged:delta.attachmentsChanged};
}

export function sameTaskDelivery(a:RepoMessage,b:RepoMessage){
  return a.targetTaskId===b.targetTaskId && a.deliveryStatus===b.deliveryStatus &&
    (a.correction===b.correction || JSON.stringify(a.correction)===JSON.stringify(b.correction));
}

export function sameAnalysisSteps(a:RepoMessage['analysisSteps'],b:RepoMessage['analysisSteps']){
  return a===b || (!!a && !!b && a.length===b.length && a.every((step,i)=>
    step.kind===b[i].kind && step.label===b[i].label && step.command===b[i].command &&
    step.running===b[i].running && step.error===b[i].error
  ));
}

export function sameParsedAttachments(a:RepoMessage['parsedAttachments'],b:RepoMessage['parsedAttachments']):boolean{
  if(a===b)return true;
  if(!a || !b || a.length!==b.length)return false;
  for(let i=0;i<a.length;i++){
    const x=a[i],y=b[i];
    if(x!==y && (x.name!==y.name || x.path!==y.path || x.mime!==y.mime || x.bytes!==y.bytes))return false;
  }
  return true;
}

function patchMessagesInPlace(
  prevMessages:RepoMessage[],
  updatedIndices:number[],
  attachmentsChanged:number[],
  updatedMessages:RepoMessage[],
  appendedMessages:RepoMessage[],
  cursor:number|null
):RepoMessage[]{
  const merged=prevMessages.slice();
  const changedAttachments=attachmentsChanged.length?new Set(attachmentsChanged):null;
  for(let i=0;i<updatedIndices.length;i++){
    const idx=updatedIndices[i];
    const prevMsg=prevMessages[idx];
    const nextMsg=updatedMessages[i];
    if(
      prevMsg
      && nextMsg
      && (!changedAttachments || !changedAttachments.has(idx))
      && prevMsg.parsedAttachments!==undefined
      && 'parsedAttachments' in nextMsg
    ){
      nextMsg.parsedAttachments=prevMsg.parsedAttachments;
    }
    if(nextMsg)merged[idx]=nextMsg;
  }
  for(const msg of appendedMessages)merged.push(msg);
  recordMessageDelta(merged,prevMessages,updatedIndices,attachmentsChanged,cursor);
  return merged;
}

export function applyIngestedSnapshotDelta(
  prev:RepoSnapshot|undefined,
  prevFull:boolean,
  response:RepoSnapshotResponse,
  result:NativeSnapshotIngestResult,
  fetchFull:()=>RepoSnapshot|null
):RepoSnapshot|undefined{
  if(result.kind==='ignored')return undefined;
  const cursor=result.cursor??null;
  if(result.kind==='unchanged'){
    if(prev && prevFull)return prev;
    const full=fetchFull();
    if(full){
      recordMessageCursor(full.messages,cursor);
      if(full.boardPosts)recordBoardPostCursor(full.boardPosts,result.afterBoardPost);
    }
    return full??prev;
  }
  if(prev && prevFull && 'unchanged' in response && response.unchanged){
    return {
      ...prev,
      seq:response.seq,
      ...(response.stateHash!==undefined?{stateHash:response.stateHash}:{})
    };
  }
  if(prev && prevFull && 'delta' in response && response.delta){
    let fullCache:RepoSnapshot|null|undefined;
    const readFull=()=>{
      if(fullCache===undefined)fullCache=fetchFull();
      return fullCache;
    };
    let messages:RepoMessage[];
    if(!result.messagesChanged){
      messages=prev.messages;
    }else if(result.canTrackDelta){
      messages=patchMessagesInPlace(
        prev.messages,
        result.updated,
        result.attachmentsChanged,
        result.updatedMessages as RepoMessage[],
        result.appendedMessages as RepoMessage[],
        cursor
      );
    }else{
      const full=readFull();
      if(!full)return undefined;
      messages=full.messages;
      recordMessageCursor(messages,cursor);
    }
    let timeline=prev.timeline;
    if(result.timelineChanged){
      const full=readFull();
      if(!full)return undefined;
      timeline=full.timeline;
    }
    let boardPosts=prev.boardPosts;
    if(result.boardPostsChanged){
      const full=readFull();
      if(!full)return undefined;
      boardPosts=full.boardPosts??[];
      recordBoardPostCursor(boardPosts,result.afterBoardPost);
    }
    const stateHash=response.stateHash??prev.stateHash;
    const cached=response.cached??prev.cached;
    const boardPostsTruncated=response.boardPostsTruncated??prev.boardPostsTruncated;
    const canvases=response.canvases??prev.canvases;
    const pendingMemoryCount=response.pendingMemoryCount??prev.pendingMemoryCount;
    const activeMemoryCount=response.activeMemoryCount??prev.activeMemoryCount;
    return {
      seq:response.seq,
      ...(stateHash!==undefined?{stateHash}:{}),
      ...(cached!==undefined?{cached}:{}),
      ...(boardPosts!==undefined?{boardPosts}:{}),
      ...(boardPostsTruncated!==undefined?{boardPostsTruncated}:{}),
      ...(canvases!==undefined?{canvases}:{}),
      ...(pendingMemoryCount!==undefined?{pendingMemoryCount}:{}),
      ...(activeMemoryCount!==undefined?{activeMemoryCount}:{}),
      repo:response.repo??prev.repo,
      project:response.project??prev.project,
      spaces:response.spaces??prev.spaces,
      requirements:response.requirements??prev.requirements,
      tasks:response.tasks??prev.tasks,
      messages,
      timeline
    };
  }
  const full=fetchFull();
  if(!full)return undefined;
  recordMessageCursor(full.messages,cursor);
  if(full.boardPosts)recordBoardPostCursor(full.boardPosts,result.afterBoardPost);
  return full;
}

export function applyRepoSnapshotResponse(prev:RepoSnapshot,response:RepoSnapshotResponse):RepoSnapshot;
export function applyRepoSnapshotResponse(prev:RepoSnapshot|undefined,response:RepoSnapshot):RepoSnapshot;
export function applyRepoSnapshotResponse(prev:RepoSnapshot|undefined,response:RepoSnapshotResponse):RepoSnapshot|undefined;
export function applyRepoSnapshotResponse(prev:RepoSnapshot|undefined,response:RepoSnapshotResponse):RepoSnapshot|undefined{
  const result=requireSnapshotEngine().applyRepoSnapshotResponse(prev??null,response);
  if(result.kind==='ignored')return undefined;
  if(result.kind==='unchanged')return prev;
  const next=result.snapshot as RepoSnapshot|undefined;
  if(!next)return undefined;
  const cursor=result.cursor??null;
  if(prev){
    if(!result.messagesChanged){
      next.messages=prev.messages;
    }else if(result.canTrackDelta){
      const updatedMsgs=result.updated.map(idx=>next.messages[idx]);
      const appendedMsgs=next.messages.slice(prev.messages.length);
      next.messages=patchMessagesInPlace(
        prev.messages,
        result.updated,
        result.attachmentsChanged,
        updatedMsgs,
        appendedMsgs,
        cursor
      );
    }else{
      recordMessageCursor(next.messages,cursor);
    }
    if(!result.timelineChanged){
      next.timeline=prev.timeline;
    }
    if(!result.boardPostsChanged && prev.boardPosts!==undefined){
      next.boardPosts=prev.boardPosts;
    }else if(next.boardPosts){
      recordBoardPostCursor(next.boardPosts,result.afterBoardPost);
    }
    if('delta' in response && response.delta){
      if(response.requirements===undefined)next.requirements=prev.requirements;
      if(response.tasks===undefined)next.tasks=prev.tasks;
      if(response.repo===undefined)next.repo=prev.repo;
      if(response.project===undefined)next.project=prev.project;
      if(response.spaces===undefined)next.spaces=prev.spaces;
      if(response.canvases===undefined && prev.canvases!==undefined)next.canvases=prev.canvases;
    }
  }else{
    recordMessageCursor(next.messages,cursor);
    if(next.boardPosts)recordBoardPostCursor(next.boardPosts,result.afterBoardPost);
  }
  return next;
}
