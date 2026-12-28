export type RequirementLiveStream={
  analysis:string;
  seq:number;
  text:string;
};

export type ChatStreamDeltaEvent={
  kind:'delta';
  root:string;
  requirement:string;
  analysis:string;
  seq:number;
  delta:string;
  peerId?:string;
};

export type ChatStreamResetEvent={
  kind:'reset';
  root:string;
  requirement:string;
  analysis:string;
  seq:number;
  peerId?:string;
};

export type ChatStreamDoneEvent={
  kind:'done';
  root:string;
  requirement:string;
  analysis:string;
  seq:number;
  messageId?:number|null;
  peerId?:string;
};

export type ChatStreamClearEvent={
  kind:'clear';
  root:string;
  requirement:string;
  analysis:string;
  seq:number;
  peerId?:string;
};

export type ChatStreamEvent=
  | ChatStreamDeltaEvent
  | ChatStreamResetEvent
  | ChatStreamDoneEvent
  | ChatStreamClearEvent;

export function isRequirementLiveStream(value:unknown):value is RequirementLiveStream{
  if(!value || typeof value!=='object')return false;
  const record=value as Record<string,unknown>;
  return (
    typeof record.analysis==='string'
    && record.analysis.length>0
    && typeof record.seq==='number'
    && Number.isFinite(record.seq)
    && record.seq>=0
    && typeof record.text==='string'
  );
}

export function isChatStreamEvent(value:unknown):value is ChatStreamEvent{
  if(!value || typeof value!=='object')return false;
  const record=value as Record<string,unknown>;
  if(
    typeof record.root!=='string'
    || record.root.length===0
    || typeof record.requirement!=='string'
    || record.requirement.length===0
    || typeof record.analysis!=='string'
    || typeof record.seq!=='number'
    || !Number.isFinite(record.seq)
    || record.seq<0
  ){
    return false;
  }
  if(record.peerId!==undefined && typeof record.peerId!=='string'){
    return false;
  }
  switch(record.kind){
    case 'delta':
      return typeof record.delta==='string';
    case 'reset':
    case 'clear':
      return true;
    case 'done':
      return (
        record.messageId===undefined
        || record.messageId===null
        || (typeof record.messageId==='number' && Number.isFinite(record.messageId))
      );
    default:
      return false;
  }
}
