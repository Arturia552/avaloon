import {computed,effect,signal,untracked,type Signal} from 'nsh';
import type {RequestFn} from '../../../shared/request';
import {isRequirementLiveStream,type ChatStreamEvent} from '../../../shared/stream';
import type {RepoMessage,RepoSnapshot,Requirement} from '../repoTypes';
import {isLightweightSnapshot} from './snapshotSync';

const GAP_REFRESH_COOLDOWN_MS=350;
const UNSEEN_GRACE_MS=2000;
const MAX_CLOSED_ANALYSES=128;
const MAX_STREAMED_MESSAGES=128;

export type LiveStreamEntry={
  root:string;
  requirement:string;
  analysis:string;
  seq:number;
  text:string;
  finishing:boolean;
  pendingMessageId?:number|null;
};

type StoredLiveStreamEntry=LiveStreamEntry & {
  seenInSnapshot:boolean;
  updatedAt:number;
};

export type StreamControllerDeps={
  request:RequestFn;
  peerId:string;
  isClosed:()=>boolean;
  networkOffline:()=>boolean;
  activeRepo:Signal<string>;
  requirement:Signal<string>;
  snapshots:()=>Record<string,RepoSnapshot>;
  refresh:(topic?:string)=>Promise<void>;
};

function streamKey(root:string,requirement:string):string{
  return root+'\0'+requirement;
}

function analysisKey(root:string,requirement:string,analysis:string):string{
  return root+'\0'+requirement+'\0'+analysis;
}

function messageKey(root:string,requirement:string,messageId:number):string{
  return root+'\0'+requirement+'\0'+messageId;
}

function pushBounded(set:Set<string>,value:string,max:number){
  if(set.has(value))return;
  set.add(value);
  if(set.size>max){
    const oldest=set.values().next().value;
    if(oldest!==undefined)set.delete(oldest);
  }
}

function hasMessageId(messages:readonly RepoMessage[],requirement:string,messageId:number):boolean{
  for(let i=messages.length-1;i>=0;i--){
    const m=messages[i];
    if(m.requirement===requirement && m.id===messageId)return true;
  }
  return false;
}

function findNewAssistantMessageId(
  prev:RepoSnapshot|undefined,
  next:RepoSnapshot,
  requirement:string
):number|null{
  if(
    !prev
    || isLightweightSnapshot(prev)
    || isLightweightSnapshot(next)
    || next.seq<=prev.seq
    || prev.messages===next.messages
  )return null;
  let prevIds:Set<number>|undefined;
  for(const m of prev.messages){
    if(m.requirement===requirement && m.id!=null){
      prevIds??=new Set();
      prevIds.add(m.id);
    }
  }
  for(let i=next.messages.length-1;i>=0;i--){
    const m=next.messages[i];
    if(m.requirement===requirement && m.role!=='user' && m.id!=null && !prevIds?.has(m.id)){
      return m.id;
    }
  }
  return null;
}

export function createStreamController(deps:StreamControllerDeps){
  const {request,peerId,isClosed,networkOffline,activeRepo,requirement,snapshots,refresh}=deps;

  const entries=signal<Record<string,StoredLiveStreamEntry>>({});
  const closedAnalyses=new Set<string>();
  const streamedMessageIds=new Set<string>();
  const gapRefreshTimers=new Map<string,ReturnType<typeof setTimeout>>();
  const lastGapRefreshAt=new Map<string,number>();

  function recordStreamedMessage(root:string,rid:string,messageId:number){
    pushBounded(streamedMessageIds,messageKey(root,rid,messageId),MAX_STREAMED_MESSAGES);
  }

  function clearGapTimer(root:string){
    const timer=gapRefreshTimers.get(root);
    if(timer!==undefined){
      clearTimeout(timer);
      gapRefreshTimers.delete(root);
    }
  }

  function scheduleGapRefresh(root:string){
    if(!root || isClosed() || untracked(networkOffline))return;
    if(gapRefreshTimers.has(root))return;
    const elapsed=Date.now()-(lastGapRefreshAt.get(root)??0);
    if(elapsed>=GAP_REFRESH_COOLDOWN_MS){
      lastGapRefreshAt.set(root,Date.now());
      void refresh(root);
      return;
    }
    const timer=setTimeout(()=>{
      gapRefreshTimers.delete(root);
      if(isClosed() || untracked(networkOffline))return;
      lastGapRefreshAt.set(root,Date.now());
      void refresh(root);
    },GAP_REFRESH_COOLDOWN_MS-elapsed);
    gapRefreshTimers.set(root,timer);
  }

  function clearAllEntries(){
    for(const timer of gapRefreshTimers.values())clearTimeout(timer);
    gapRefreshTimers.clear();
    if(Object.keys(untracked(entries)).length)entries.set({});
  }

  function clearRoots(removedRoots:readonly string[]){
    if(!removedRoots.length)return;
    const removedSet=new Set(removedRoots);
    for(const root of removedRoots){
      clearGapTimer(root);
      lastGapRefreshAt.delete(root);
    }
    const cur=untracked(entries);
    let next:Record<string,StoredLiveStreamEntry>|undefined;
    for(const [k,entry] of Object.entries(cur)){
      if(removedSet.has(entry.root)){
        next??={...cur};
        delete next[k];
      }
    }
    if(next)entries.set(next);
  }

  function handleEvent(event:ChatStreamEvent){
    if(isClosed())return;
    if(event.peerId && event.peerId!==peerId)return;

    if(event.kind==='clear'){
      if(event.root==='*'){
        clearAllEntries();
        if(!untracked(networkOffline)){
          const active=untracked(activeRepo);
          if(active)void refresh(active);
        }
        return;
      }
      if(event.requirement==='*'){
        clearRoots([event.root]);
        return;
      }
      if(event.analysis){
        pushBounded(closedAnalyses,analysisKey(event.root,event.requirement,event.analysis),MAX_CLOSED_ANALYSES);
      }
      const key=streamKey(event.root,event.requirement);
      const curMap=untracked(entries);
      const cur=curMap[key];
      if(!cur)return;
      if(!event.analysis || cur.analysis===event.analysis){
        if(cur.analysis){
          pushBounded(closedAnalyses,analysisKey(cur.root,cur.requirement,cur.analysis),MAX_CLOSED_ANALYSES);
        }
        const nextMap={...curMap};
        delete nextMap[key];
        entries.set(nextMap);
      }
      return;
    }

    if(untracked(networkOffline))return;
    if(!event.analysis || event.seq<=0)return;
    const aKey=analysisKey(event.root,event.requirement,event.analysis);

    if(event.kind==='done'){
      pushBounded(closedAnalyses,aKey,MAX_CLOSED_ANALYSES);
      const key=streamKey(event.root,event.requirement);
      const curMap=untracked(entries);
      const cur=curMap[key];
      if(!cur || cur.analysis!==event.analysis)return;
      const pendingMessageId=event.messageId??cur.pendingMessageId??null;
      if(!cur.text){
        const nextMap={...curMap};
        delete nextMap[key];
        entries.set(nextMap);
        return;
      }
      const snap=untracked(snapshots)[event.root];
      if(pendingMessageId!=null && snap && !isLightweightSnapshot(snap) && hasMessageId(snap.messages,event.requirement,pendingMessageId)){
        recordStreamedMessage(event.root,event.requirement,pendingMessageId);
        const nextMap={...curMap};
        delete nextMap[key];
        entries.set(nextMap);
        return;
      }
      entries.set({
        ...curMap,
        [key]:{
          ...cur,
          seq:Math.max(cur.seq,event.seq),
          finishing:true,
          pendingMessageId,
          updatedAt:Date.now()
        }
      });
      if(event.seq>cur.seq+1)scheduleGapRefresh(event.root);
      return;
    }

    if(closedAnalyses.has(aKey))return;

    const key=streamKey(event.root,event.requirement);
    const curMap=untracked(entries);
    const cur=curMap[key];

    if(event.kind==='reset'){
      if(cur && cur.analysis===event.analysis){
        if(cur.finishing || event.seq<=cur.seq)return;
        entries.set({
          ...curMap,
          [key]:{
            ...cur,
            seq:event.seq,
            text:'',
            updatedAt:Date.now()
          }
        });
        return;
      }
      if(cur){
        pushBounded(closedAnalyses,analysisKey(cur.root,cur.requirement,cur.analysis),MAX_CLOSED_ANALYSES);
        if(cur.finishing && cur.pendingMessageId!=null && cur.text.length>0){
          recordStreamedMessage(cur.root,cur.requirement,cur.pendingMessageId);
        }
      }
      entries.set({
        ...curMap,
        [key]:{
          root:event.root,
          requirement:event.requirement,
          analysis:event.analysis,
          seq:event.seq,
          text:'',
          finishing:false,
          seenInSnapshot:false,
          updatedAt:Date.now()
        }
      });
      return;
    }

    // event.kind === 'delta'
    if(cur && cur.analysis===event.analysis){
      if(cur.finishing || event.seq<=cur.seq)return;
      if(event.seq===cur.seq+1){
        entries.set({
          ...curMap,
          [key]:{
            ...cur,
            seq:event.seq,
            text:cur.text+event.delta,
            updatedAt:Date.now()
          }
        });
        return;
      }
      scheduleGapRefresh(event.root);
      return;
    }

    if(event.seq===1){
      if(cur){
        pushBounded(closedAnalyses,analysisKey(cur.root,cur.requirement,cur.analysis),MAX_CLOSED_ANALYSES);
        if(cur.finishing && cur.pendingMessageId!=null && cur.text.length>0){
          recordStreamedMessage(cur.root,cur.requirement,cur.pendingMessageId);
        }
      }
      entries.set({
        ...curMap,
        [key]:{
          root:event.root,
          requirement:event.requirement,
          analysis:event.analysis,
          seq:1,
          text:event.delta,
          finishing:false,
          seenInSnapshot:false,
          updatedAt:Date.now()
        }
      });
      return;
    }

    scheduleGapRefresh(event.root);
  }

  function reconcileSnapshots(
    prevMap:Record<string,RepoSnapshot>,
    nextMap:Record<string,RepoSnapshot>
  ){
    if(isClosed())return;
    const offline=untracked(networkOffline);
    if(offline){
      clearAllEntries();
      for(const root of Object.keys(prevMap)){
        if(!(root in nextMap))lastGapRefreshAt.delete(root);
      }
      return;
    }
    const removedRoots:string[]=[];
    for(const root of Object.keys(prevMap)){
      if(!(root in nextMap))removedRoots.push(root);
    }
    const curMap=untracked(entries);
    let nextEntries:Record<string,StoredLiveStreamEntry>|undefined;
    const ensureMutable=()=>{
      if(!nextEntries)nextEntries={...curMap};
      return nextEntries;
    };

    if(removedRoots.length){
      const removedSet=new Set(removedRoots);
      for(const root of removedRoots){
        clearGapTimer(root);
        lastGapRefreshAt.delete(root);
      }
      for(const [k,entry] of Object.entries(curMap)){
        if(removedSet.has(entry.root)){
          delete ensureMutable()[k];
        }
      }
    }

    const now=Date.now();
    for(const [root,nextSnap] of Object.entries(nextMap)){
      const prevSnap=prevMap[root];
      if(prevSnap===nextSnap)continue;

      const reqById=new Map<string,Requirement>();
      for(const req of nextSnap.requirements)reqById.set(req.id,req);

      const source=nextEntries??curMap;
      for(const [key,entry] of Object.entries(source)){
        if(entry.root!==root)continue;
        const req=reqById.get(entry.requirement);
        if(!req){
          delete ensureMutable()[key];
          continue;
        }
        const live=isRequirementLiveStream(req.liveStream)?req.liveStream:null;
        const nextLightweight=isLightweightSnapshot(nextSnap);

        if(entry.finishing){
          const hasPending=!nextLightweight
            && entry.pendingMessageId!=null
            && hasMessageId(nextSnap.messages,req.id,entry.pendingMessageId);
          const settledByState=!nextLightweight
            && req.state!=='planning'
            && req.analysis!==entry.analysis
            && (entry.seenInSnapshot || now-entry.updatedAt>=UNSEEN_GRACE_MS);
          const supersededByNextTurn=req.state==='planning'
            && !!req.analysis
            && req.analysis!==entry.analysis
            && (entry.seenInSnapshot || (live!=null && live.analysis!==entry.analysis));
          const fallbackNewMsg=entry.pendingMessageId==null
            ? findNewAssistantMessageId(prevSnap,nextSnap,req.id)
            : null;
          if(hasPending || settledByState || supersededByNextTurn || fallbackNewMsg!=null){
            if(entry.text.length>0){
              const settledId=entry.pendingMessageId??fallbackNewMsg??findNewAssistantMessageId(prevSnap,nextSnap,req.id);
              if(settledId!=null)recordStreamedMessage(root,req.id,settledId);
            }
            delete ensureMutable()[key];
          }else{
            if(!nextLightweight && entry.pendingMessageId!=null && !hasPending && req.state!=='planning'){
              scheduleGapRefresh(root);
            }
            if(live && live.analysis===entry.analysis && live.seq>entry.seq && live.text.length>=entry.text.length){
              ensureMutable()[key]={
                ...entry,
                seq:live.seq,
                text:live.text,
                seenInSnapshot:true,
                updatedAt:now
              };
            }else if(
              !entry.seenInSnapshot
              && ((req.state==='planning' && req.analysis===entry.analysis)
                || (live!=null && live.analysis===entry.analysis))
            ){
              ensureMutable()[key]={
                ...entry,
                seenInSnapshot:true
              };
            }
          }
          continue;
        }

        if(live && live.analysis===entry.analysis){
          if(live.seq>entry.seq || !entry.seenInSnapshot){
            ensureMutable()[key]={
              ...entry,
              seq:Math.max(entry.seq,live.seq),
              text:live.seq>entry.seq?live.text:entry.text,
              seenInSnapshot:true,
              updatedAt:now
            };
          }
          continue;
        }
        if(req.state==='planning' && req.analysis===entry.analysis){
          if(!entry.seenInSnapshot){
            ensureMutable()[key]={...entry,seenInSnapshot:true};
          }
          continue;
        }

        const newMsgId=findNewAssistantMessageId(prevSnap,nextSnap,req.id);
        const shouldClear=
          (live!=null && live.analysis!==entry.analysis)
          || (req.state!=='planning' && (entry.seenInSnapshot || newMsgId!=null || now-entry.updatedAt>=UNSEEN_GRACE_MS))
          || (req.state==='planning' && !!req.analysis && req.analysis!==entry.analysis && (entry.seenInSnapshot || newMsgId!=null));
        if(shouldClear){
          pushBounded(closedAnalyses,analysisKey(root,req.id,entry.analysis),MAX_CLOSED_ANALYSES);
          if(entry.text.length>0 && newMsgId!=null){
            recordStreamedMessage(root,req.id,newMsgId);
          }
          delete ensureMutable()[key];
        }
      }

      for(const req of nextSnap.requirements){
        if(req.state!=='planning')continue;
        const live=isRequirementLiveStream(req.liveStream)?req.liveStream:null;
        if(!live)continue;
        const aKey=analysisKey(root,req.id,live.analysis);
        if(closedAnalyses.has(aKey))continue;
        const key=streamKey(root,req.id);
        const cur=(nextEntries??curMap)[key];
        if(!cur || cur.analysis!==live.analysis){
          if(cur){
            pushBounded(closedAnalyses,analysisKey(root,req.id,cur.analysis),MAX_CLOSED_ANALYSES);
            if(cur.finishing && cur.pendingMessageId!=null && cur.text.length>0){
              recordStreamedMessage(root,req.id,cur.pendingMessageId);
            }
          }
          ensureMutable()[key]={
            root,
            requirement:req.id,
            analysis:live.analysis,
            seq:live.seq,
            text:live.text,
            finishing:false,
            seenInSnapshot:true,
            updatedAt:now
          };
        }else if(!cur.finishing && live.seq>cur.seq){
          ensureMutable()[key]={
            ...cur,
            seq:live.seq,
            text:live.text,
            seenInSnapshot:true,
            updatedAt:now
          };
        }
      }
    }

    if(nextEntries){
      entries.set(nextEntries);
    }
  }

  const activeLiveStream=computed<LiveStreamEntry|null>(()=>{
    const root=activeRepo(),rid=requirement();
    if(!root || !rid)return null;
    return entries()[streamKey(root,rid)]??null;
  });

  function liveStreamFor(root:string,rid:string):LiveStreamEntry|null{
    if(!root || !rid)return null;
    return entries()[streamKey(root,rid)]??null;
  }

  function wasStreamedMessage(message:Pick<RepoMessage,'id'|'requirement'>,root=untracked(activeRepo)):boolean{
    if(!root || message.id==null || !message.requirement)return false;
    return streamedMessageIds.has(messageKey(root,message.requirement,message.id));
  }

  effect(()=>{
    if(isClosed() || !networkOffline())return;
    if(!Object.keys(untracked(entries)).length)return;
    queueMicrotask(()=>{
      if(!isClosed() && untracked(networkOffline))clearAllEntries();
    });
  });

  const fgRev=request.foregroundRevision;
  if(fgRev){
    let lastRev=untracked(fgRev);
    effect(()=>{
      const rev=fgRev();
      if(rev===lastRev || isClosed())return;
      lastRev=rev;
      if(untracked(networkOffline))return;
      const root=untracked(activeRepo);
      if(!root)return;
      const snap=untracked(snapshots)[root];
      const hasLive=Object.values(untracked(entries)).some(e=>e.root===root)
        || !!snap?.requirements.some(r=>r.state==='planning');
      if(hasLive){
        queueMicrotask(()=>{
          if(!isClosed() && !untracked(networkOffline))void refresh(root);
        });
      }
    });
  }

  const unsubscribe=request.subscribeStream?.(handleEvent);

  function dispose(){
    unsubscribe?.();
    for(const timer of gapRefreshTimers.values())clearTimeout(timer);
    gapRefreshTimers.clear();
    lastGapRefreshAt.clear();
    closedAnalyses.clear();
    streamedMessageIds.clear();
  }

  return {
    activeLiveStream,
    liveStreamFor,
    wasStreamedMessage,
    reconcileSnapshots,
    clearRoots,
    dispose
  };
}

export type StreamController=ReturnType<typeof createStreamController>;
