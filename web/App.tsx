import {ErrorBoundary,mount,Text,View} from 'nsh';
import {WorkbenchApp} from '../desktop/WorkbenchApp';
import type {RetroTokens} from '../desktop/components/TokenAnalysis';
import {Action,captionClass,headingClass} from '../shared/ui';
import type {RepoSnapshot,Requirement,TaskRow} from '../desktop/store/repoStore';
import {
  isRequirementActive,isRequirementHandedOff,repoBasename,requirementStateLabel,
  skipFullVerificationOf,skipModuleVerificationOf
} from '../desktop/store/repoSelectors';
import {effectiveAgents,normalizeAgentConfig,type AgentConfig,type AgentOptions,type AgentSelection} from '../shared/agents';
import {
  AUTH_ROUTES,
  AUTH_TOPIC,
  isAuthProviderId,
  type AuthLoginMethod,
  type AuthLoginSession,
  type AuthProviderId,
  type AuthStatusSnapshot,
  type ProviderAuthStatus
} from '../shared/auth';
import {
  CANVAS_ROUTES,
  isCanvasKind,
  sanitizeSvg,
  type CanvasActionKind,
  type CanvasDetail,
  type CanvasKind,
  type CanvasSummary,
  type CanvasTheme,
  type CanvasVersionMeta
} from '../shared/canvas';
import {
  COMPOSER_PREDICT_CONFIG_TOPIC,
  COMPOSER_PREDICT_ROUTES,
  DEFAULT_COMPOSER_PREDICT_CONFIG,
  normalizeComposerPredictModel,
  type ComposerPredictConfig,
  type ComposerPredictResponse
} from '../shared/composerPredict';
import {
  registerNativeEngines,
  type NativeActiveSessionSlice,
  type NativeCrossPcAttentionItem,
  type NativeDiffFileStat,
  type NativeFederatedSessionSearchHit,
  type NativeFederationMachineScope,
  type NativeFederationSearchMachine,
  type NativeFederationSearchRoot,
  type NativeFederationSnapshotStore,
  type NativeLeadingSkills,
  type NativeOutgoingSkillHit,
  type NativePreparedOutgoingSkills,
  type NativeRepoSnapshotSummary,
  type NativeSessionSearchHit,
  type NativeSkill,
  type NativeSkillCaretMatch,
  type NativeSkillInput,
  type NativeSkillMention,
  type NativeSnapshotApplyResult,
  type NativeSnapshotCursor,
  type NativeSnapshotEngine,
  type NativeSnapshotIngestResult,
  type NativeSnapshotSessionRepoInput,
  type NativeTextEngine
} from '../shared/nativeEngines';
import type {RequestFn,RequestOptions} from '../shared/request';
import {release} from '../shared/version';

function isRecord(value:unknown):value is Record<string,unknown>{
  return !!value && typeof value==='object' && !Array.isArray(value);
}

function cloneJson<T>(value:T):T{
  return JSON.parse(JSON.stringify(value)) as T;
}

function webMessageCursor(messages:unknown[]):number|null{
  let max=0;
  for(const item of messages){
    const id=isRecord(item)?item.id:undefined;
    if(typeof id!=='number' || !Number.isSafeInteger(id))return null;
    if(id>max)max=id;
  }
  return max;
}

function webMaxIdCursor(items:unknown[]):number{
  let max=0;
  for(const item of items){
    const id=isRecord(item)?item.id:undefined;
    if(typeof id==='number' && Number.isSafeInteger(id) && id>max)max=id;
  }
  return max;
}

function webSnapMessageCursor(snap:Record<string,unknown>|null):number|null{
  return Array.isArray(snap?.messages)?webMessageCursor(snap.messages):0;
}

function webSnapIdCursor(snap:Record<string,unknown>|null,field:'timeline'|'boardPosts'):number{
  const items=snap?.[field];
  return Array.isArray(items)?webMaxIdCursor(items):0;
}

function sameParsedAttachmentsForWeb(a:unknown,b:unknown):boolean{
  if(a===b)return true;
  if(!Array.isArray(a) || !Array.isArray(b) || a.length!==b.length)return false;
  return a.every((x,i)=>{
    const y=b[i];
    return x===y || (isRecord(x) && isRecord(y)
      && x.name===y.name && x.path===y.path && x.mime===y.mime && x.bytes===y.bytes);
  });
}

function webApplyRepoSnapshotResponse(prevRaw:unknown|null,responseRaw:unknown):NativeSnapshotApplyResult{
  const prev=isRecord(prevRaw)?prevRaw:null;
  const ignored=():NativeSnapshotApplyResult=>({
    kind:'ignored',
    messagesChanged:false,
    canTrackDelta:false,
    updated:[],
    attachmentsChanged:[],
    cursor:webSnapMessageCursor(prev),
    timelineChanged:false,
    afterTimeline:webSnapIdCursor(prev,'timeline'),
    boardPostsChanged:false,
    afterBoardPost:webSnapIdCursor(prev,'boardPosts')
  });
  const unchanged=(snap:Record<string,unknown>):NativeSnapshotApplyResult=>({
    kind:'unchanged',
    messagesChanged:false,
    canTrackDelta:false,
    updated:[],
    attachmentsChanged:[],
    cursor:webSnapMessageCursor(snap),
    timelineChanged:false,
    afterTimeline:webSnapIdCursor(snap,'timeline'),
    boardPostsChanged:false,
    afterBoardPost:webSnapIdCursor(snap,'boardPosts')
  });
  if(!isRecord(responseRaw))return ignored();
  const prevSeq=typeof prev?.seq==='number'?prev.seq:-Infinity;
  const respSeq=typeof responseRaw.seq==='number'?responseRaw.seq:null;

  if(responseRaw.unchanged===true){
    if(!prev || respSeq===null)return ignored();
    if(prevSeq>respSeq)return unchanged(prev);
    if(prevSeq===respSeq && (responseRaw.stateHash===undefined || prev.stateHash===responseRaw.stateHash)){
      return unchanged(prev);
    }
    const merged:Record<string,unknown>={...cloneJson(prev),seq:respSeq};
    if(responseRaw.stateHash!==undefined)merged.stateHash=responseRaw.stateHash;
    return {
      kind:'updated',
      snapshot:merged,
      messagesChanged:false,
      canTrackDelta:false,
      updated:[],
      attachmentsChanged:[],
      cursor:webSnapMessageCursor(merged),
      timelineChanged:false,
      afterTimeline:webSnapIdCursor(merged,'timeline'),
      boardPostsChanged:false,
      afterBoardPost:webSnapIdCursor(merged,'boardPosts')
    };
  }

  if(responseRaw.delta===true){
    if(!prev || respSeq===null)return ignored();
    if(prevSeq>respSeq)return unchanged(prev);
    const hasReqs=Array.isArray(responseRaw.requirements);
    const requirements=hasReqs?cloneJson(responseRaw.requirements):(Array.isArray(prev.requirements)?cloneJson(prev.requirements):[]);
    const liveReqs=hasReqs
      ? new Set((requirements as unknown[]).map(r=>isRecord(r) && typeof r.id==='string'?r.id:'').filter(Boolean))
      : null;
    const isLive=(item:unknown)=>!liveReqs || (isRecord(item) && typeof item.requirement==='string' && liveReqs.has(item.requirement));

    const prevMessages=Array.isArray(prev.messages)?cloneJson(prev.messages as unknown[]):[];
    const messages=liveReqs?prevMessages.filter(isLive):prevMessages;
    const pruned=messages.length<prevMessages.length;
    const baseLen=messages.length;
    let cursor=webMessageCursor(messages);
    let messagesChanged=pruned;
    const updated:number[]=[];
    const updatedSeen=new Set<number>();
    const attachmentsChanged:number[]=[];
    const attachmentsSeen=new Set<number>();
    if(Array.isArray(responseRaw.messages) && responseRaw.messages.length){
      const byId=new Map<string|number,number>();
      messages.forEach((m,i)=>{
        const id=isRecord(m)?m.id:undefined;
        if(typeof id==='number' || typeof id==='string')byId.set(id,i);
      });
      for(const rawMsg of responseRaw.messages){
        if(!isLive(rawMsg))continue;
        const msg=cloneJson(rawMsg);
        const id=isRecord(msg) && (typeof msg.id==='number' || typeof msg.id==='string')?msg.id:undefined;
        const idx=id!==undefined?byId.get(id):undefined;
        if(idx!==undefined){
          const saved=messages[idx];
          if(JSON.stringify(saved)===JSON.stringify(msg))continue;
          const savedRec=isRecord(saved)?saved:null;
          const msgRec=isRecord(msg)?msg:null;
          const hasParsed=!!msgRec && 'parsedAttachments' in msgRec;
          const attachmentsDiff=savedRec?.attachments!==msgRec?.attachments
            || (hasParsed && !sameParsedAttachmentsForWeb(savedRec?.parsedAttachments,msgRec?.parsedAttachments));
          if(!attachmentsDiff && hasParsed && savedRec && savedRec.parsedAttachments!==undefined && msgRec){
            msgRec.parsedAttachments=savedRec.parsedAttachments;
          }
          messages[idx]=msg;
          messagesChanged=true;
          if(!pruned && idx<baseLen){
            if(!updatedSeen.has(idx)){updatedSeen.add(idx);updated.push(idx);}
            if(attachmentsDiff && !attachmentsSeen.has(idx)){attachmentsSeen.add(idx);attachmentsChanged.push(idx);}
          }
        }else{
          if(id!==undefined)byId.set(id,messages.length);
          cursor=cursor!==null && typeof id==='number' && Number.isSafeInteger(id)?Math.max(cursor,id):null;
          messages.push(msg);
          messagesChanged=true;
        }
      }
    }

    const prevTimeline=Array.isArray(prev.timeline)?cloneJson(prev.timeline as unknown[]):[];
    const timeline=liveReqs?prevTimeline.filter(isLive):prevTimeline;
    let timelineChanged=timeline.length<prevTimeline.length;
    if(Array.isArray(responseRaw.timeline) && responseRaw.timeline.length){
      const seen=new Set<number|string>(
        timeline.map(t=>isRecord(t)?t.id:undefined).filter((id):id is number|string=>typeof id==='number' || typeof id==='string')
      );
      for(const item of responseRaw.timeline){
        if(!isLive(item))continue;
        const id=isRecord(item)?item.id:undefined;
        if((typeof id!=='number' && typeof id!=='string') || !seen.has(id)){
          if(typeof id==='number' || typeof id==='string')seen.add(id);
          timeline.push(cloneJson(item));
          timelineChanged=true;
        }
      }
    }

    const prevBoardPosts=Array.isArray(prev.boardPosts)?cloneJson(prev.boardPosts as unknown[]):[];
    const boardPosts=liveReqs?prevBoardPosts.filter(isLive):prevBoardPosts;
    let boardPostsChanged=boardPosts.length<prevBoardPosts.length;
    if(Array.isArray(responseRaw.boardPosts) && responseRaw.boardPosts.length){
      const byId=new Map<number|string,number>();
      boardPosts.forEach((p,i)=>{
        const id=isRecord(p)?p.id:undefined;
        if(typeof id==='number' || typeof id==='string')byId.set(id,i);
      });
      for(const rawItem of responseRaw.boardPosts){
        if(!isLive(rawItem))continue;
        const item=cloneJson(rawItem);
        const id=isRecord(item) && (typeof item.id==='number' || typeof item.id==='string')?item.id:undefined;
        if(id!==undefined){
          const idx=byId.get(id);
          if(idx!==undefined){
            if(JSON.stringify(boardPosts[idx])!==JSON.stringify(item)){
              boardPosts[idx]=item;
              boardPostsChanged=true;
            }
          }else{
            byId.set(id,boardPosts.length);
            boardPosts.push(item);
            boardPostsChanged=true;
          }
        }else{
          boardPosts.push(item);
          boardPostsChanged=true;
        }
      }
    }

    const out:Record<string,unknown>={seq:respSeq};
    for(const key of ['stateHash','cached','repo','project','spaces'] as const){
      const val=responseRaw[key]!==undefined && responseRaw[key]!==null?responseRaw[key]:prev[key];
      if(val!==undefined)out[key]=cloneJson(val);
    }
    out.requirements=requirements;
    const tasks=responseRaw.tasks!==undefined && responseRaw.tasks!==null?responseRaw.tasks:prev.tasks;
    if(tasks!==undefined)out.tasks=cloneJson(tasks);
    const canvases=responseRaw.canvases!==undefined && responseRaw.canvases!==null
      ? responseRaw.canvases
      : (Array.isArray(prev.canvases)?(liveReqs?(prev.canvases as unknown[]).filter(isLive):prev.canvases):undefined);
    if(canvases!==undefined)out.canvases=cloneJson(canvases);
    out.messages=messages;
    out.timeline=timeline;
    out.boardPosts=boardPosts;
    return {
      kind:'updated',
      snapshot:out,
      messagesChanged,
      canTrackDelta:!pruned && messagesChanged,
      updated,
      attachmentsChanged,
      cursor,
      timelineChanged,
      afterTimeline:webMaxIdCursor(timeline),
      boardPostsChanged,
      afterBoardPost:webMaxIdCursor(boardPosts)
    };
  }

  if(prev){
    if(respSeq!==null && prevSeq>respSeq)return unchanged(prev);
    if(prev.seq===responseRaw.seq && prev.stateHash===responseRaw.stateHash && JSON.stringify(prev)===JSON.stringify(responseRaw)){
      return unchanged(prev);
    }
  }
  const next=cloneJson(responseRaw);
  return {
    kind:'updated',
    snapshot:next,
    messagesChanged:true,
    canTrackDelta:false,
    updated:[],
    attachmentsChanged:[],
    cursor:webSnapMessageCursor(next),
    timelineChanged:true,
    afterTimeline:webSnapIdCursor(next,'timeline'),
    boardPostsChanged:true,
    afterBoardPost:webSnapIdCursor(next,'boardPosts')
  };
}

function webAttentionRank(req:Requirement):{rank:number;badge:string;tone:string}|null{
  if(isRequirementHandedOff(req))return null;
  if(req.question && !req.question.mergeCandidate)return {rank:1,badge:'待回答',tone:'warning'};
  if(req.state==='ready')return {rank:2,badge:'待确认计划',tone:'warning'};
  if(!req.readOnly && req.state==='artifact_ready')return {rank:3,badge:'待审查合并',tone:'success'};
  if(['failed','inspect','integration_conflict','delivery_interrupted'].includes(req.state))return {rank:0,badge:'需处理',tone:'danger'};
  return null;
}

function webSearchRank(state:string,reviewStatus?:string|null):number{
  if(['failed','inspect','integration_conflict','delivery_interrupted','ready','artifact_ready'].includes(state)
    || reviewStatus==='running' || reviewStatus==='failed'){
    return 0;
  }
  if(isRequirementActive(state))return 1;
  if(['draft','paused','stopped','waiting','queued'].includes(state))return 2;
  return 3;
}

function webCleanSnippet(text:string):string{
  return text.replace(/```[\s\S]*?(?:```|$)/g,'[代码]').replace(/\s+/g,' ').trim();
}

function webSearchSnapshotSessions(
  repos:NativeSnapshotSessionRepoInput[],
  pcName:string,
  rawTokens:string[],
  limit:number
):NativeSessionSearchHit[]{
  const maxHits=Math.max(1,Math.min(200,Math.floor(limit || 1)));
  const tokens=[...new Set(rawTokens.map(t=>t.trim().toLowerCase()).filter(Boolean))];
  const seenRoots=new Set<string>();
  const hits:NativeSessionSearchHit[]=[];
  let order=0;

  for(const repo of repos){
    if(seenRoots.has(repo.root))continue;
    seenRoots.add(repo.root);
    const repoName=repoBasename(repo.root);
    const msgsByReq=new Map<string,string[]>();
    for(const msg of repo.messages){
      const list=msgsByReq.get(msg.requirement);
      if(list)list.push(msg.content);
      else msgsByReq.set(msg.requirement,[msg.content]);
    }
    for(let i=repo.requirements.length-1;i>=0;i--){
      const req=repo.requirements[i];
      const title=req.goal.trim() || '未命名会话';
      const statusLabel=requirementStateLabel({state:req.state});
      const metaHay=[title,req.id,repoName,repo.root,repo.branch,pcName,statusLabel].join(' ').toLowerCase();
      const reqMsgs=msgsByReq.get(req.id)??[];
      const missing=tokens.filter(t=>!metaHay.includes(t));
      let score=0;
      let subtitle='';
      if(missing.length){
        score=1;
        const matched=new Set<string>();
        let hitLine='';
        for(let j=reqMsgs.length-1;j>=0;j--){
          const body=reqMsgs[j];
          const lower=body.toLowerCase();
          let any=false;
          for(const tok of missing){
            if(lower.includes(tok)){matched.add(tok);any=true;}
          }
          if(any && !hitLine)hitLine=webCleanSnippet(body);
          if(matched.size===missing.length)break;
        }
        if(matched.size<missing.length)continue;
        subtitle=hitLine || statusLabel || '暂无消息记录';
      }else{
        const latest=reqMsgs.length?webCleanSnippet(reqMsgs[reqMsgs.length-1]):'';
        subtitle=statusLabel || latest || '暂无消息记录';
      }
      hits.push({
        root:repo.root,
        id:req.id,
        state:req.state,
        title,
        subtitle:subtitle.length>120?subtitle.slice(0,119)+'…':subtitle,
        score,
        rank:webSearchRank(req.state,req.candidateReview?.status),
        order:order++
      });
    }
  }
  hits.sort((a,b)=>a.score-b.score || a.rank-b.rank || a.order-b.order);
  return hits.slice(0,maxHits);
}

const webSnapshotEngine:NativeSnapshotEngine={
  applyRepoSnapshotResponse:webApplyRepoSnapshotResponse,
  messageCursor:webMessageCursor,
  timelineCursor:webMaxIdCursor,
  boardPostCursor:webMaxIdCursor
};

class WebFederationSnapshotStore implements NativeFederationSnapshotStore{
  private readonly machines=new Map<string,Map<string,RepoSnapshot>>();
  private disposed=false;

  private assertAlive():void{
    if(this.disposed)throw new Error('FederationSnapshotStore 已释放');
  }

  private getStored(pcId:string,root:string):RepoSnapshot|null{
    return this.machines.get(pcId)?.get(root)??null;
  }

  get machineCount():number{
    this.assertAlive();
    return this.machines.size;
  }

  get repoCount():number{
    this.assertAlive();
    let total=0;
    for(const repos of this.machines.values())total+=repos.size;
    return total;
  }

  ingestResponse(pcId:string,root:string,response:unknown):NativeSnapshotIngestResult{
    this.assertAlive();
    const prev=this.getStored(pcId,root);
    const prevMsgLen=prev?.messages.length??0;
    const outcome=webApplyRepoSnapshotResponse(prev,response);
    let stored=prev;
    if(outcome.kind==='updated' && isRecord(outcome.snapshot)){
      stored=outcome.snapshot as unknown as RepoSnapshot;
      let repos=this.machines.get(pcId);
      if(!repos){
        repos=new Map();
        this.machines.set(pcId,repos);
      }
      repos.set(root,stored);
    }
    const msgs=stored?.messages??[];
    const updatedMessages=outcome.kind==='updated' && outcome.canTrackDelta
      ? outcome.updated.filter(idx=>idx>=0 && idx<msgs.length).map(idx=>cloneJson(msgs[idx]))
      : [];
    const appendedMessages=outcome.kind==='updated' && outcome.canTrackDelta
      ? cloneJson(msgs.slice(prevMsgLen))
      : [];
    return {
      kind:outcome.kind,
      seq:stored?.seq??null,
      stateHash:stored?.stateHash??null,
      messagesChanged:outcome.messagesChanged,
      canTrackDelta:outcome.canTrackDelta,
      updated:outcome.updated,
      attachmentsChanged:outcome.attachmentsChanged,
      cursor:outcome.cursor??null,
      timelineChanged:outcome.timelineChanged,
      afterTimeline:outcome.afterTimeline,
      boardPostsChanged:outcome.boardPostsChanged,
      afterBoardPost:outcome.afterBoardPost,
      updatedMessages,
      appendedMessages
    };
  }

  removeMachine(pcId:string):boolean{
    this.assertAlive();
    return this.machines.delete(pcId);
  }

  removeRepo(pcId:string,root:string):boolean{
    this.assertAlive();
    const repos=this.machines.get(pcId);
    if(!repos)return false;
    const removed=repos.delete(root);
    if(repos.size===0)this.machines.delete(pcId);
    return removed;
  }

  clear():void{
    this.assertAlive();
    this.machines.clear();
  }

  snapshot(pcId:string,root:string):unknown|null{
    this.assertAlive();
    const stored=this.getStored(pcId,root);
    return stored?cloneJson(stored):null;
  }

  lightweightSnapshot(pcId:string,root:string):unknown|null{
    this.assertAlive();
    const stored=this.getStored(pcId,root);
    if(!stored)return null;
    const tasks:TaskRow[]=stored.tasks.map(t=>({
      id:t.id,
      requirement:t.requirement,
      plan_key:t.plan_key,
      definition:'{}',
      enabled:t.enabled,
      ordinal:t.ordinal,
      state:t.state,
      stage:'',
      current_attempt:null,
      ...(t.artifact!==undefined?{artifact:t.artifact}:{}),
      dir:t.dir,
      error:null
    }));
    return {
      seq:stored.seq,
      ...(stored.stateHash!==undefined?{stateHash:stored.stateHash}:{}),
      ...(stored.cached!==undefined?{cached:stored.cached}:{}),
      repo:cloneJson(stored.repo),
      project:cloneJson(stored.project),
      requirements:cloneJson(stored.requirements),
      spaces:[],
      messages:[],
      timeline:[],
      boardPosts:[],
      ...(stored.canvases!==undefined?{canvases:cloneJson(stored.canvases)}:{}),
      tasks
    };
  }

  activeSessionSlice(pcId:string,root:string,requirementId:string):NativeActiveSessionSlice|null{
    this.assertAlive();
    const stored=this.getStored(pcId,root);
    if(!stored)return null;
    const req=requirementId?stored.requirements.find(r=>r.id===requirementId):undefined;
    const storedBoardPosts=Array.isArray(stored.boardPosts)?stored.boardPosts:[];
    return {
      seq:stored.seq,
      stateHash:stored.stateHash??null,
      repo:cloneJson(stored.repo),
      project:cloneJson(stored.project),
      spaces:cloneJson(stored.spaces),
      ...(req?{requirement:cloneJson(req)}:{}),
      tasks:requirementId?cloneJson(stored.tasks.filter(t=>t.requirement===requirementId)):[],
      messages:requirementId?cloneJson(stored.messages.filter(m=>m.requirement===requirementId)):[],
      timeline:requirementId?cloneJson(stored.timeline.filter(t=>t.requirement===requirementId)):[],
      boardPosts:requirementId?cloneJson(storedBoardPosts.filter(p=>isRecord(p) && p.requirement===requirementId)):[],
      cursor:webMessageCursor(stored.messages),
      afterTimeline:webMaxIdCursor(stored.timeline),
      afterBoardPost:webMaxIdCursor(storedBoardPosts)
    };
  }

  cursor(pcId:string,root:string):NativeSnapshotCursor|null{
    this.assertAlive();
    const stored=this.getStored(pcId,root);
    if(!stored)return null;
    const storedBoardPosts=Array.isArray(stored.boardPosts)?stored.boardPosts:[];
    return {
      seq:stored.seq,
      stateHash:stored.stateHash??null,
      afterMessage:webMessageCursor(stored.messages),
      afterTimeline:webMaxIdCursor(stored.timeline),
      afterBoardPost:webMaxIdCursor(storedBoardPosts)
    };
  }

  repoSummary(pcId:string,root:string):NativeRepoSnapshotSummary|null{
    this.assertAlive();
    const stored=this.getStored(pcId,root);
    if(!stored)return null;
    let activeCount=0;
    let runningCount=0;
    const requirements=stored.requirements.map(req=>{
      if(isRequirementActive(req.state)){activeCount++;runningCount++;}
      else if(isRequirementActive(req.executionState)){runningCount++;}
      return {
        id:req.id,
        goal:req.goal,
        state:req.state,
        executionState:req.executionState??null,
        readOnly:Boolean(req.readOnly),
        handedOff:isRequirementHandedOff(req),
        hasQuestion:Boolean(req.question && !req.question.mergeCandidate),
        candidate:req.candidate??null,
        reviewStatus:req.candidateReview?.status??null
      };
    });
    return {
      pcId,
      root,
      repoName:repoBasename(root),
      branch:stored.repo?.branch??'',
      seq:stored.seq,
      stateHash:stored.stateHash??null,
      requirementCount:requirements.length,
      activeCount,
      runningCount,
      latestRequirementId:requirements.at(-1)?.id??null,
      requirements
    };
  }

  repoSummaries(machines:NativeFederationMachineScope[]):NativeRepoSnapshotSummary[]{
    this.assertAlive();
    const out:NativeRepoSnapshotSummary[]=[];
    for(const machine of machines){
      for(const root of machine.roots){
        const summary=this.repoSummary(machine.pcId,root);
        if(summary)out.push(summary);
      }
    }
    return out;
  }

  machineRunningCount(pcId:string,roots:string[]):number{
    this.assertAlive();
    let count=0;
    for(const root of roots){
      const stored=this.getStored(pcId,root);
      if(!stored)continue;
      for(const req of stored.requirements){
        if(isRequirementActive(req.state) || isRequirementActive(req.executionState))count++;
      }
    }
    return count;
  }

  attentionInbox(machines:NativeFederationMachineScope[]):NativeCrossPcAttentionItem[]{
    this.assertAlive();
    const ranked:Array<{rank:number;item:NativeCrossPcAttentionItem}>=[];
    for(const machine of machines){
      for(const root of machine.roots){
        const stored=this.getStored(machine.pcId,root);
        if(!stored)continue;
        const repoName=repoBasename(root);
        for(const req of stored.requirements){
          const hit=webAttentionRank(req);
          if(!hit)continue;
          ranked.push({
            rank:hit.rank,
            item:{
              key:machine.pcId+'\0'+root+'\0'+req.id,
              pcId:machine.pcId,
              pcName:machine.pcName??'',
              isLocal:Boolean(machine.isLocal),
              root,
              repoName,
              requirementId:req.id,
              title:req.goal.trim() || '未命名会话',
              badge:hit.badge,
              tone:hit.tone
            }
          });
        }
      }
    }
    ranked.sort((a,b)=>a.rank-b.rank);
    return ranked.map(entry=>entry.item);
  }

  searchMachine(
    pcId:string,
    roots:NativeFederationSearchRoot[],
    pcName:string,
    tokens:string[],
    limit:number
  ):NativeSessionSearchHit[]{
    this.assertAlive();
    const entries:NativeSnapshotSessionRepoInput[]=[];
    for(const item of roots){
      const stored=this.getStored(pcId,item.root);
      if(!stored)continue;
      entries.push({
        root:item.root,
        branch:item.branch || stored.repo?.branch || '',
        requirements:stored.requirements,
        messages:stored.messages
      });
    }
    return webSearchSnapshotSessions(entries,pcName,tokens,limit);
  }

  searchSessions(
    machines:NativeFederationSearchMachine[],
    tokens:string[],
    limit:number
  ):NativeFederatedSessionSearchHit[]{
    this.assertAlive();
    if(!machines.length)return [];
    const clamped=Math.max(1,Math.min(200,Math.floor(limit || 1)));
    const combined:Array<{machineIdx:number;hit:NativeFederatedSessionSearchHit}>=[];
    machines.forEach((machine,machineIdx)=>{
      for(const hit of this.searchMachine(machine.pcId,machine.roots,machine.pcName??'',tokens,clamped)){
        combined.push({machineIdx,hit:{...hit,pcId:machine.pcId,pcName:machine.pcName??''}});
      }
    });
    combined.sort((a,b)=>a.hit.score-b.hit.score || a.hit.rank-b.hit.rank || a.machineIdx-b.machineIdx || a.hit.order-b.hit.order);
    return combined.slice(0,clamped).map(entry=>entry.hit);
  }

  dispose():void{
    this.disposed=true;
    this.machines.clear();
  }
}

function webSplitPatchSections(patch:string):Array<{path:string;section:string;added:number;removed:number;binary:boolean}>{
  if(!patch)return [];
  const sections:string[]=[];
  const lines=patch.replace(/\r\n/g,'\n').split('\n');
  let cur:string[]|null=null;
  for(const line of lines){
    if(line.startsWith('diff --git ')){
      if(cur)sections.push(cur.join('\n'));
      cur=[line];
    }else if(cur){
      cur.push(line);
    }
  }
  if(cur)sections.push(cur.join('\n'));
  return sections.map(section=>{
    let path='',added=0,removed=0,binary=false;
    for(const line of section.split('\n')){
      if(line.startsWith('diff --git ')){
        const m=line.match(/^diff --git a\/(.+?) b\/(.+)$/);
        if(m)path=m[2];
      }else if(line.startsWith('rename to '))path=line.slice('rename to '.length).trim();
      else if(line.startsWith('+++ b/'))path=line.slice('+++ b/'.length).trim();
      else if(line.startsWith('Binary files ') || line.startsWith('GIT binary patch'))binary=true;
      else if(line.startsWith('+') && !line.startsWith('+++'))added++;
      else if(line.startsWith('-') && !line.startsWith('---'))removed++;
    }
    return {path,section,added,removed,binary};
  }).filter(item=>!!item.path);
}

function webSkillMentions(text:string):NativeSkillMention[]{
  if(!text || !text.includes('$'))return [];
  const mentions:NativeSkillMention[]=[];
  const pattern=/```[\s\S]*?(?:```|$)|`[^`\n]*(?:`|(?=\n|$))|(?<![\w$\\])\$([a-zA-Z0-9][\w.:-]*)/g;
  for(const match of text.matchAll(pattern)){
    if(!match[1] || match.index===undefined)continue;
    const name=match[1].replace(/[.:]+$/,'');
    mentions.push({name,start:match.index,end:match.index+1+name.length});
  }
  return mentions;
}

function webSkillAtCaret(text:string,start:number,end:number):NativeSkillCaretMatch|null{
  if(start!==end || start<=0 || start>text.length || !Number.isSafeInteger(start))return null;
  let nameStart=start;
  while(nameStart>0 && /[\w.:-]/.test(text[nameStart-1]))nameStart--;
  if(nameStart===0 || text[nameStart-1]!=='$')return null;
  const dollar=nameStart-1;
  if(dollar>0 && /[\w$\\]/.test(text[dollar-1]))return null;
  if(nameStart<start && !/[a-zA-Z0-9]/.test(text[nameStart]))return null;
  const probe=text.slice(0,start)+'x';
  if(!webSkillMentions(probe).some(m=>m.start===dollar && m.end===probe.length))return null;
  let tailEnd=start;
  while(tailEnd<text.length && /[\w.:-]/.test(text[tailEnd]))tailEnd++;
  return {start:dollar,end:tailEnd,query:text.slice(nameStart,start)};
}

function webCompareVersions(a:string,b:string):number|null{
  const parse=(raw:string)=>{
    const m=raw.trim().match(/^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$/);
    if(!m)return null;
    const nums=[m[1],m[2],m[3]];
    if(nums.some(n=>n.length>1 && n.startsWith('0')))return null;
    const pre=m[4]?m[4].split('.'):[];
    if(pre.some(p=>!p || (/^\d+$/.test(p) && p.length>1 && p.startsWith('0'))))return null;
    return {major:Number(m[1]),minor:Number(m[2]),patch:Number(m[3]),pre};
  };
  const va=parse(a),vb=parse(b);
  if(!va || !vb)return null;
  for(const [x,y] of [[va.major,vb.major],[va.minor,vb.minor],[va.patch,vb.patch]]){
    if(x!==y)return x<y?-1:1;
  }
  if(!va.pre.length && !vb.pre.length)return 0;
  if(!va.pre.length)return 1;
  if(!vb.pre.length)return -1;
  const len=Math.max(va.pre.length,vb.pre.length);
  for(let i=0;i<len;i++){
    const pa=va.pre[i],pb=vb.pre[i];
    if(pa===undefined)return -1;
    if(pb===undefined)return 1;
    if(pa===pb)continue;
    const na=/^\d+$/.test(pa),nb=/^\d+$/.test(pb);
    if(na && nb)return Number(pa)<Number(pb)?-1:1;
    if(na)return -1;
    if(nb)return 1;
    return pa<pb?-1:1;
  }
  return 0;
}

const webTextEngine:NativeTextEngine={
  parsePatchStats(patch:string):NativeDiffFileStat[]{
    return webSplitPatchSections(patch).map(({path,added,removed,binary})=>binary?{path,added,removed,binary:true}:{path,added,removed});
  },
  extractFileDiff(patch:string,targetPath:string):string|null{
    return webSplitPatchSections(patch).find(item=>item.path===targetPath)?.section??null;
  },
  skillMentions:webSkillMentions,
  skillAtCaret:webSkillAtCaret,
  splitLeadingSkills(text:string,catalog:NativeSkillInput[]):NativeLeadingSkills{
    const byName=new Map(catalog.map(s=>[s.name,s]));
    const skills:NativeSkill[]=[];
    const seen=new Set<string>();
    const pattern=/\$([a-zA-Z0-9][\w.:-]*)(?:\s+|$)/y;
    let pos=0;
    while(pos<text.length){
      pattern.lastIndex=pos;
      const match=pattern.exec(text);
      if(!match)break;
      const name=match[1].replace(/[.:]+$/,'');
      const skill=byName.get(name);
      if(!skill)break;
      if(match[0].length===1+name.length && pos+match[0].length===text.length)break;
      if(!seen.has(name)){seen.add(name);skills.push(skill);}
      pos+=match[0].length;
    }
    return {skills,prefix:text.slice(0,pos),body:text.slice(pos)};
  },
  filterSkills(catalog:NativeSkillInput[],query:string):NativeSkill[]{
    const lower=query.trim().toLowerCase();
    if(!lower)return [...catalog];
    const ranked:Array<{skill:NativeSkill;rank:number}>=[];
    for(const skill of catalog){
      const name=skill.name.toLowerCase();
      let rank=-1;
      if(name===lower)rank=0;
      else if(name.startsWith(lower))rank=1;
      else if(name.split(/[-_.:]+/).some(part=>part.startsWith(lower)))rank=2;
      else if(name.includes(lower))rank=3;
      else if((skill.description??'').toLowerCase().includes(lower))rank=4;
      if(rank>=0)ranked.push({skill,rank});
    }
    return ranked.sort((a,b)=>a.rank-b.rank).map(item=>item.skill);
  },
  prepareOutgoingSkills(body:string,skills:NativeSkillInput[]):NativePreparedOutgoingSkills|null{
    if(!skills.length || !body || !body.includes('$'))return null;
    const byName=new Map(skills.map(skill=>[skill.name,skill]));
    const hits:Array<{skill:NativeSkill;start:number;end:number}>=[];
    for(const m of webSkillMentions(body)){
      const skill=byName.get(m.name);
      if(skill)hits.push({skill,start:m.start,end:m.end});
    }
    if(!hits.length)return null;
    let prefix='SKM';
    while(body.includes(prefix))prefix+='X';
    const tokens:NativeOutgoingSkillHit[]=[];
    let offset=0,markdown='';
    for(let i=0;i<hits.length;i++){
      const hit=hits[i];
      const token=prefix+i+'Z';
      tokens.push({token,skill:hit.skill,start:hit.start});
      markdown+=body.slice(offset,hit.start)+token;
      offset=hit.end;
    }
    markdown+=body.slice(offset);
    return {markdown,tokens,extensions:[{name:'skill-mention',pattern:prefix+'[0-9]+Z'}]};
  },
  searchSnapshotSessions:webSearchSnapshotSessions,
  compareVersions:webCompareVersions
};

registerNativeEngines({
  SnapshotEngine:webSnapshotEngine,
  FederationSnapshotStore:WebFederationSnapshotStore,
  TextEngine:webTextEngine
});

const started=Date.now()-45000;
const pastedFiles=new Map<string,{name:string;mime:string;data:string}>();
const previewAgyModels=[
  {id:'gemini-4-neon',label:'Gemini 4 Neon',efforts:['low','medium','high','xhigh']},
  {id:'gemini-4-carbon',label:'Gemini 4 Carbon',efforts:['low','medium','high']}
];

const sampleRepoRoot='D:/projects/agent-workbench';
function previewTokens():RetroTokens{
  const summary={recorded:true,records:6,input:48200,cached:31900,uncached:16300,output:5420,total:53620,cacheHitRate:0.662};
  const lead={recorded:true,records:2,input:10000,cached:6000,uncached:4000,output:1000,total:11000,cacheHitRate:0.6};
  const worker={recorded:true,records:3,input:34000,cached:24500,uncached:9500,output:4000,total:38000,cacheHitRate:0.721};
  const inspector={recorded:true,records:2,input:20000,cached:14000,uncached:6000,output:2500,total:22500,cacheHitRate:0.7};
  const model={provider:'codex',model:'gpt-5'};
  const point={...model,recorded:true,records:1,source:'usage',tokenSource:'thread_delta'} as const;
  const call={...point,role:'lead',taskId:null,attempt:'lead-1',source:'coordinator_call'} as const;
  const task={...point,role:'worker',taskId:'t-1'} as const;
  const context={size:64000,source:'estimated'} as const;
  const origin=Date.now()-184000;
  const first={...call,at:origin+9000,offsetMs:9000,contextUsage:{...context,used:4400},
    input:4000,cached:2000,uncached:2000,output:400,total:4400,cacheHitRate:0.5};
  const second={...call,at:origin+28000,offsetMs:28000,contextUsage:{...context,used:9800},
    input:6000,cached:4000,uncached:2000,output:600,total:6600,cacheHitRate:0.667};
  const initial={...task,attempt:'att-1a',at:origin+118000,offsetMs:118000,contextUsage:{...context,used:12100},
    input:8000,cached:4000,uncached:4000,output:1000,total:9000,cacheHitRate:0.5};
  const cards={...point,role:'worker',taskId:'t-2',attempt:'att-2',at:origin+130000,offsetMs:130000,contextUsage:{...context,used:19300},
    input:14000,cached:10500,uncached:3500,output:1500,total:15500,cacheHitRate:0.75} as const;
  const retry={...task,attempt:'att-1',at:origin+166000,offsetMs:166000,contextUsage:{...context,used:25400},
    input:12000,cached:10000,uncached:2000,output:1500,total:13500,cacheHitRate:0.833};
  const build={...point,role:'build',taskId:null,attempt:'build-1',at:origin+184000,offsetMs:184000,contextUsage:null,
    input:4200,cached:1400,uncached:2800,output:420,total:4620,cacheHitRate:0.333} as const;
  return {...summary,breakdown:{
    summary,byRole:[{...lead,role:'lead'},{...worker,role:'worker'},build],
    byTask:[
      {...inspector,taskId:'t-1',taskTitle:'对齐右侧检查器与标题栏玻璃质感'},
      {...cards,taskTitle:'规范计划卡、问题卡与进度摘要排版'}
    ],
    byAttempt:[{...lead,role:'lead',taskId:null,attempt:call.attempt,contextUsage:second.contextUsage},initial,cards,retry,build],
    byModel:[{...summary,...model}],
    timeline:[first,second,initial,cards,retry,build]
  }};
}

const sampleDiff=`diff --git a/desktop/CoordinatorPanel.tsx b/desktop/CoordinatorPanel.tsx
index 1a2b3c4..5d6e7f8 100644
--- a/desktop/CoordinatorPanel.tsx
+++ b/desktop/CoordinatorPanel.tsx
@@ -185,4 +185,4 @@ export function CoordinatorPanel(p:{repo:RepoStore;compact:()=>boolean;gutter?:(
     <If when={showControlBar()}>
-      <View class="flex-row flex-wrap items-center justify-between gap-2 border-b border-border bg-background"
+      <View class="flex-row flex-wrap items-center justify-between gap-2 border-b border-border bg-sidebar/40"
         style={{paddingHorizontal:gutter(),paddingVertical:8}}>
         <View class="flex-row items-center gap-2 flex-1" style={{minWidth:160}}>
diff --git a/desktop/components/RepoInspector.tsx b/desktop/components/RepoInspector.tsx
index 8f7e6d5..9c0b1a2 100644
--- a/desktop/components/RepoInspector.tsx
+++ b/desktop/components/RepoInspector.tsx
@@ -91,4 +91,4 @@ export function RepoInspector(p:{repo:RepoStore;docked:boolean}){
   const showSteps=signal(false);
   const steps=()=>(r.snapshot()?.timeline??[]).filter(e=>e.requirement===r.requirement() && !e.task && e.attempt===req()?.candidate);
-  return <View class="flex-1 bg-card border border-border rounded-xl gap-2 p-2" style={{minHeight:0}}>
+  return <View class="flex-1 bg-card border border-border rounded-[14px] overflow-hidden" style={{minHeight:0}}>
     <View class="flex-row items-center">
`;

type PreviewCanvasRecord={
  summary:CanvasSummary;
  versions:Array<{meta:CanvasVersionMeta;content:string}>;
  svgCache:Map<string,string>;
};

function previewHash(text:string):string{
  let h=2166136261>>>0;
  for(let i=0;i<text.length;i++){
    h^=text.charCodeAt(i);
    h=Math.imul(h,16777619)>>>0;
  }
  return h.toString(16).padStart(8,'0');
}

const previewCanvasStore=new Map<string,PreviewCanvasRecord>();
function seedPreviewCanvas(record:PreviewCanvasRecord){
  previewCanvasStore.set(record.summary.id,record);
}

const sampleCanvasMdV1='# 检查器与画布架构概览\n\n## 目标\n\n- 原生对话与编排模式共用会话画布\n- 一期支持 Markdown、代码、SVG 与 `nsh/base/plot` 原生图表\n';
const sampleCanvasMdV2='# 检查器与画布架构概览\n\n## 核心目标\n\n- 原生对话与编排模式共用会话画布\n- 一期支持 Markdown、代码、SVG 与 `nsh/base/plot` 原生图表\n- 二期接入受控 WebView 沙箱，支持 HTML 原型与离线 Mermaid\n\n$$T_{total} = T_{parse} + T_{render}$$\n';
const sampleCanvasChart=JSON.stringify({
  chartType:'bar',
  title:'各阶段渲染耗时 (ms)',
  subtitle:'Web 预览样例数据',
  xField:'stage',
  yField:'ms',
  data:[
    {stage:'解析',ms:4},
    {stage:'净化',ms:2},
    {stage:'布局',ms:9},
    {stage:'绘制',ms:6}
  ]
},null,2);
const sampleCanvasSvg='<svg viewBox="0 0 360 120" xmlns="http://www.w3.org/2000/svg"><rect x="12" y="24" width="96" height="72" rx="10" fill="#e3efef" stroke="#2f6b70" stroke-width="2"/><text x="60" y="64" text-anchor="middle" font-size="13" fill="#1e201f">MCP 工具</text><line x1="108" y1="60" x2="140" y2="60" stroke="#5a605d" stroke-width="2"/><rect x="140" y="24" width="96" height="72" rx="10" fill="#f0efe9" stroke="#2f6b70" stroke-width="2"/><text x="188" y="64" text-anchor="middle" font-size="13" fill="#1e201f">Rust 引擎</text><line x1="236" y1="60" x2="268" y2="60" stroke="#5a605d" stroke-width="2"/><rect x="268" y="24" width="80" height="72" rx="10" fill="#e3efe8" stroke="#23654d" stroke-width="2"/><text x="308" y="64" text-anchor="middle" font-size="13" fill="#1e201f">画布视图</text></svg>';

seedPreviewCanvas({
  summary:{
    id:'cv-1',
    requirement:'req-1',
    slug:'canvas-architecture',
    title:'画布架构设计说明',
    kind:'markdown',
    currentVersion:2,
    pinned:true,
    archived:false,
    createdByKind:'coordinator',
    createdByKey:'lead',
    sourceMessageId:2,
    createdAt:started+12000,
    updatedAt:started+24000
  },
  versions:[
    {meta:{version:1,contentSha256:previewHash(sampleCanvasMdV1),changeNote:'初稿',authorKind:'coordinator',authorKey:'lead',createdAt:started+12000},content:sampleCanvasMdV1},
    {meta:{version:2,contentSha256:previewHash(sampleCanvasMdV2),changeNote:'补充二期沙箱与公式',authorKind:'coordinator',authorKey:'lead',createdAt:started+24000},content:sampleCanvasMdV2}
  ],
  svgCache:new Map()
});
seedPreviewCanvas({
  summary:{
    id:'cv-2',
    requirement:'req-1',
    slug:'render-latency',
    title:'渲染阶段耗时分布',
    kind:'chart',
    currentVersion:1,
    pinned:false,
    archived:false,
    createdByKind:'worker',
    createdByKey:'ui-inspector',
    createdAt:started+26000,
    updatedAt:started+26000
  },
  versions:[
    {meta:{version:1,contentSha256:previewHash(sampleCanvasChart),changeNote:'初始基准数据',authorKind:'worker',authorKey:'ui-inspector',createdAt:started+26000},content:sampleCanvasChart}
  ],
  svgCache:new Map()
});
seedPreviewCanvas({
  summary:{
    id:'cv-3',
    requirement:'req-1',
    slug:'pipeline-diagram',
    title:'画布渲染管线示意图',
    kind:'svg',
    currentVersion:1,
    pinned:false,
    archived:false,
    createdByKind:'native',
    createdByKey:'native',
    createdAt:started+28000,
    updatedAt:started+28000
  },
  versions:[
    {meta:{version:1,contentSha256:previewHash(sampleCanvasSvg),changeNote:'初始矢量图',authorKind:'native',authorKey:'native',createdAt:started+28000},content:sampleCanvasSvg}
  ],
  svgCache:new Map()
});

function syncPreviewCanvasesToSnapshot(snap:RepoSnapshot){
  const list=[...previewCanvasStore.values()]
    .map(r=>cloneJson(r.summary))
    .filter(s=>!s.archived);
  snap.canvases=list;
}

const repoSnapshots=new Map<string,RepoSnapshot>([[sampleRepoRoot,{
  seq:1,
  repo:{root:sampleRepoRoot,branch:'main',head:'f2d90328a1bc45de901234567890abcdef123456',changes:['desktop/CoordinatorPanel.tsx']},
  project:{
    root:sampleRepoRoot
  },
  canvases:[...previewCanvasStore.values()].map(r=>cloneJson(r.summary)),
  spaces:[
    {id:'sp-1',dir:'D:/projects/.worktrees/agent-workbench/candidate-9a8b7c6d',status:'候选',requirement:'req-1',goal:'对齐项目视图与光棱观测台设计规范',active:0,idle:0},
    {id:'sp-2',dir:'D:/projects/.worktrees/agent-workbench/ui-inspector-1a2b3c4d',status:'已完成',requirement:'req-1',goal:'对齐项目视图与光棱观测台设计规范',active:0,idle:1}
  ],
  requirements:[
    {
      id:'req-1',rev:2,goal:'对齐项目视图与光棱观测台设计规范',state:'artifact_ready',
      plan:JSON.stringify({tasks:[
        {key:'ui-inspector',title:'对齐右侧检查器与标题栏玻璃质感',delivery:'复用 inspectorGlassSurface 与统一头部高度'},
        {key:'ui-cards',title:'规范计划卡、问题卡与进度摘要排版',delivery:'按 DESIGN.md 间距、字号和圆角统一收口'}
      ]}),
      error:null,
      question:{
        mode:'single',
        prompt:'检查器中的代码改动面板默认使用哪种视图？',
        options:['逐文件左右分栏对比 (Split)','多文件折叠统一补丁 (Unified)'],
        recommendedIndex:1,
        recommendation:'右侧检查器宽度较窄时，统一补丁更易阅读且支持行级引用。'
      },
      base:'f2d90328a1bc45de901234567890abcdef123456',
      branch:'main',
      candidate:'9a8b7c6d5e4f3a2b1c0d',
      dir:'D:/projects/.worktrees/agent-workbench-req-1'
    },
    {
      id:'req-2',rev:1,goal:'优化子任务执行状态栏与错误详情折叠样式',state:'running',
      plan:null,
      error:'Error: thread-store conflict: repository lock held by worker-2\n  at ext/workbench-native/src/coordinator.rs:214',
      question:null,
      base:'f2d90328a1bc45de901234567890abcdef123456',
      branch:'main',
      candidate:null,
      dir:null
    }
  ],
  tasks:[
    {
      id:'t-1',requirement:'req-1',plan_key:'ui-inspector',
      definition:JSON.stringify({key:'ui-inspector',title:'对齐右侧检查器与标题栏玻璃质感',delivery:'复用 inspectorGlassSurface 与统一头部高度'}),
      enabled:1,ordinal:1,state:'artifact_ready',stage:'已完成',current_attempt:'att-1',dir:'D:/projects/.worktrees/t-1',error:null
    },
    {
      id:'t-2',requirement:'req-1',plan_key:'ui-cards',
      definition:JSON.stringify({key:'ui-cards',title:'规范计划卡、问题卡与进度摘要排版',delivery:'按 DESIGN.md 间距、字号和圆角统一收口'}),
      enabled:1,ordinal:2,state:'artifact_ready',stage:'已完成',current_attempt:'att-2',dir:'D:/projects/.worktrees/t-2',error:null
    },
    {
      id:'t-3',requirement:'req-2',plan_key:'err-card',
      definition:JSON.stringify({key:'err-card',title:'重构错误提示卡片与可折叠详情',delivery:'遵循 DESIGN.md 状态与操作规范'}),
      enabled:1,ordinal:1,state:'running',stage:'子代理编写中',current_attempt:'att-3',dir:'D:/projects/.worktrees/t-3',error:null
    }
  ],
  messages:[
    {id:1,requirement:'req-1',role:'user',content:'请检查项目相关界面的样式，并按 DESIGN.md 对齐标题栏、检查器、计划卡片与代码改动视图。',attachments:'[]'},
    {id:2,requirement:'req-1',role:'assistant',content:'已核对 `RepositoryWorkbench`、`CoordinatorPanel` 与 `RepoInspector`，拆分为两项并行任务并已完成候选改动。\n\n1. 右侧检查器对齐光学玻璃表面、标题栏高度和关闭按钮位置。\n2. 计划卡、选择题卡与内嵌进度区按 `DESIGN.md` 间距与字号收敛。',attachments:'[]'},
    {id:3,requirement:'req-2',role:'user',content:'排查并发写入提示时的错误卡片样式。',attachments:'[]'},
    {id:4,requirement:'req-2',role:'assistant',content:'正在分析受影响模块并更新错误卡片布局，当前子任务运行中。',attachments:'[]'}
  ],
  timeline:[
    {id:1,requirement:'req-1',task:'t-1',attempt:'att-1',at:started+2000,event:{kind:'command',command:'nsh check',exit:0,duration:840}},
    {id:2,requirement:'req-1',task:'t-1',attempt:'att-1',at:started+4000,event:{kind:'file_change',text:'修改了检查器容器样式',files:[{path:'desktop/components/RepoInspector.tsx',kind:'modify'}]}},
    {id:3,requirement:'req-1',task:'t-2',attempt:'att-2',at:started+5000,event:{kind:'file_change',text:'调整了协调员控制栏底色',files:[{path:'desktop/CoordinatorPanel.tsx',kind:'modify'}]}},
    {id:4,requirement:'req-1',task:null,attempt:'9a8b7c6d5e4f3a2b1c0d',at:started+7000,event:{kind:'command',command:'nsh test',exit:0,duration:600}},
    {id:5,requirement:'req-2',task:'t-3',attempt:'att-3',at:started+8000,event:{kind:'plan',op:'plan',text:'已完成 定位并发写入入口\n进行中 调整异常详情布局'}},
    {id:6,requirement:'req-2',task:'t-3',attempt:'att-3',at:started+9000,event:{kind:'partial_answer',op:'reply',text:'已复现长错误信息挤压操作按钮的问题。'}},
    {id:7,requirement:'req-2',task:'t-3',attempt:'att-3',at:started+10000,event:{kind:'commentary',op:'progress',text:'正在核对窄屏下的展开和收起效果。'}}
  ]
}]]);

let projects=[sampleRepoRoot];
let nextReq=3;
let nextMsg=5;
let nextEditSeq=1;
let nextPreviewLogin=1;
const listeners=new Set<(topic:string)=>void>();
function emitTopic(topic:string){
  queueMicrotask(()=>{
    for(const fn of [...listeners])fn(topic);
  });
}

const previewAuth:Record<AuthProviderId,ProviderAuthStatus>={
  codex:{
    provider:'codex',
    status:'authenticated',
    installed:true,
    authenticated:true,
    version:'Codex CLI · 样例',
    authMode:'chatgpt',
    account:{email:'preview@avalonz.dev',plan:'pro'},
    canLogin:true,
    canLogout:true,
    supportedMethods:['browser','device_code','api_key'],
    login:null,
    checkedAt:started
  },
  antigravity:{
    provider:'antigravity',
    status:'authenticated',
    installed:true,
    authenticated:true,
    version:'1.6.3',
    authMode:'google',
    account:{email:'preview@avalonz.dev',name:'Avalonz Preview'},
    canLogin:true,
    canLogout:true,
    supportedMethods:['browser','code'],
    login:null,
    checkedAt:started
  }
};

function previewAuthSnapshot():AuthStatusSnapshot{
  const updatedAt=Date.now();
  return cloneJson({
    updatedAt,
    providers:[previewAuth.codex,previewAuth.antigravity]
  });
}

let previewPredictConfig:ComposerPredictConfig={...DEFAULT_COMPOSER_PREDICT_CONFIG};
const pendingPredictions=new Map<string,{root:string;requirement:string;cancel:()=>void}>();

function buildPreviewPrediction(snap:RepoSnapshot,req:Requirement):string{
  if(req.error)return '根据刚才的报错排查根因并给出修复方案';
  if(req.state==='artifact_ready'){
    if(req.candidateReview?.findings?.length)return '按审查建议逐项修复问题并重新验证';
    return '先检查本次候选改动是否还有遗漏的边界情况';
  }
  if(req.state==='ready')return '按当前计划开始拆解并推进执行';
  if(req.readOnly)return '结合当前代码结构继续展开说明关键实现';
  const reqMessages=snap.messages.filter(m=>m.requirement===req.id);
  const lastUser=[...reqMessages].reverse().find(m=>m.role==='user')?.content??'';
  if(/测试|检查|验证/.test(lastUser))return '继续补充边界场景并核对检查结果';
  if(/样式|界面|UI|布局/i.test(lastUser))return '继续核对暗色模式与窄屏下的排版细节';
  return '结合当前仓库代码给出具体修改方案并开始实现';
}

function copySnapshot(snapshot:RepoSnapshot):RepoSnapshot{return JSON.parse(JSON.stringify(snapshot));}

const sampleSourceTree:Record<string,Array<{name:string;path:string;kind:'directory'|'file'}>>={
  '':[
    {name:'desktop',path:'desktop',kind:'directory'},
    {name:'README.md',path:'README.md',kind:'file'}
  ],
  desktop:[
    {name:'components',path:'desktop/components',kind:'directory'},
    {name:'CoordinatorPanel.tsx',path:'desktop/CoordinatorPanel.tsx',kind:'file'}
  ],
  'desktop/components':[
    {name:'RepoInspector.tsx',path:'desktop/components/RepoInspector.tsx',kind:'file'}
  ]
};
const sampleSourceFiles=new Map<string,string>([
  ['README.md','# Avalonz\n\nWarm Paper Minimalist Atelier workbench preview.\n'],
  ['desktop/CoordinatorPanel.tsx','export function CoordinatorPanel() {\n  return null;\n}\n'],
  ['desktop/components/RepoInspector.tsx','export function RepoInspector() {\n  return null;\n}\n']
]);
const previewSourceEdits=new Map<string,string>();

type PreviewRequestBody={
  kind?:'repo'|CanvasKind;
  id?:string;
  canvasId?:string;
  slug?:string;
  title?:string;
  language?:string|null;
  changeNote?:string|null;
  expectedVersion?:number;
  version?:number;
  theme?:CanvasTheme;
  svg?:string;
  includeArchived?:boolean;
  sourceMessageId?:number|null;
  agents?:AgentSelection;
  provider?:string;
  method?:AuthLoginMethod;
  apiKey?:string;
  code?:string;
  loginId?:string;
  openBrowser?:boolean;
  model?:string|null;
  text?:string;
  content?:string;
  name?:string;
  data?:string;
  attachments?:string[];
  path?:string;
  listedOnly?:boolean;
  root?:string;
  requirement?:string;
  action?:string;
  skip?:boolean;
  module?:boolean;
  full?:boolean;
  enabled?:boolean;
  readOnly?:boolean;
  reviewerEnabled?:boolean;
  reviewerConfig?:AgentConfig|null;
  worktree?:string;
  findingIds?:string[];
  requestId?:string;
  fingerprint?:string;
};

const request:RequestFn=async <T,>(route:string,rawBody:object,options?:RequestOptions):Promise<T>=>{
  const body=rawBody as PreviewRequestBody;
  if(route===COMPOSER_PREDICT_ROUTES.config){
    return cloneJson(previewPredictConfig) as T;
  }
  if(route===COMPOSER_PREDICT_ROUTES.setConfig){
    if(!isRecord(rawBody))throw Error('请求格式无效');
    let nextEnabled:boolean|undefined;
    const rawEnabled=rawBody.enabled;
    if(rawEnabled!==undefined){
      if(typeof rawEnabled!=='boolean')throw Error('字段 enabled 必须为布尔值');
      nextEnabled=rawEnabled;
    }
    let hasModel=false;
    let nextModel:AgentConfig|null=null;
    const rawModel=rawBody.model;
    if(rawModel!==undefined){
      hasModel=true;
      if(rawModel===null){
        nextModel=null;
      }else{
        if(!isRecord(rawModel))throw Error('预测模型配置格式无效');
        const rawProvider=rawModel.provider;
        const rawModelId=rawModel.model;
        const rawEffort=rawModel.effort;
        if(
          typeof rawProvider!=='string'
          || (rawModelId!==undefined && rawModelId!==null && typeof rawModelId!=='string')
          || (rawEffort!==undefined && rawEffort!==null && typeof rawEffort!=='string')
        ){
          throw Error('预测模型配置格式无效');
        }
        const parsed=normalizeComposerPredictModel({
          provider:rawProvider.trim(),
          model:rawModelId??null,
          effort:rawEffort??null
        });
        if(!parsed)throw Error('预测模型配置格式无效');
        if(parsed.model && (Array.from(parsed.model).length>256 || /[\u0000-\u001f\u007f-\u009f]/.test(parsed.model))){
          throw Error('预测模型名称无效');
        }
        if(parsed.effort && (Array.from(parsed.effort).length>64 || /[\u0000-\u001f\u007f-\u009f]/.test(parsed.effort))){
          throw Error('预测推理强度无效');
        }
        nextModel=parsed;
      }
    }
    previewPredictConfig={
      enabled:nextEnabled!==undefined?nextEnabled:previewPredictConfig.enabled,
      model:hasModel?nextModel:previewPredictConfig.model
    };
    if(!previewPredictConfig.enabled){
      for(const [,entry] of [...pendingPredictions.entries()])entry.cancel();
    }
    emitTopic(COMPOSER_PREDICT_CONFIG_TOPIC);
    return cloneJson(previewPredictConfig) as T;
  }
  if(route===COMPOSER_PREDICT_ROUTES.cancel){
    const root=body.root||sampleRepoRoot;
    const reqId=body.requirement||'';
    const requestId=typeof body.requestId==='string'?body.requestId:'';
    let cancelled=false;
    if(requestId){
      const entry=pendingPredictions.get(requestId);
      if(entry){
        entry.cancel();
        cancelled=true;
      }
    }else{
      for(const [,entry] of [...pendingPredictions.entries()]){
        if(entry.root===root && (!reqId || entry.requirement===reqId)){
          entry.cancel();
          cancelled=true;
        }
      }
    }
    return {ok:true,cancelled} as T;
  }
  if(route===COMPOSER_PREDICT_ROUTES.predict){
    const root=body.root||sampleRepoRoot;
    const reqId=body.requirement||'';
    const requestId=typeof body.requestId==='string' && body.requestId?body.requestId:'preview-predict-'+Date.now();
    const fingerprint=typeof body.fingerprint==='string'?body.fingerprint:undefined;
    if(!previewPredictConfig.enabled){
      const res:ComposerPredictResponse={suggestion:null,fingerprint,requestId,skipped:true,reason:'disabled'};
      return res as T;
    }
    const snap=repoSnapshots.get(root)??repoSnapshots.get(sampleRepoRoot)!;
    const target=reqId?snap.requirements.find(r=>r.id===reqId):undefined;
    if(!target){
      const res:ComposerPredictResponse={suggestion:null,fingerprint,requestId,skipped:true,reason:'missing_requirement'};
      return res as T;
    }
    const suggestion=buildPreviewPrediction(snap,target);
    return await new Promise<T>((resolve,reject)=>{
      const signal=options?.signal;
      let settled=false;
      let timer:ReturnType<typeof setTimeout>|undefined;
      const cleanupPending=()=>{
        if(timer!==undefined){
          clearTimeout(timer);
          timer=undefined;
        }
        pendingPredictions.delete(requestId);
        signal?.removeEventListener('abort',onAbort);
      };
      const finishCancelled=()=>{
        if(settled)return;
        settled=true;
        cleanupPending();
        const res:ComposerPredictResponse={suggestion:null,fingerprint,requestId,skipped:true,reason:'cancelled'};
        resolve(res as T);
      };
      const onAbort=()=>{
        if(settled)return;
        settled=true;
        cleanupPending();
        const err=new Error('预测请求已取消');
        err.name='AbortError';
        reject(err);
      };
      if(signal?.aborted){
        onAbort();
        return;
      }
      pendingPredictions.get(requestId)?.cancel();
      timer=setTimeout(()=>{
        if(settled)return;
        settled=true;
        cleanupPending();
        const res:ComposerPredictResponse={suggestion,fingerprint,requestId};
        resolve(res as T);
      },120);
      pendingPredictions.set(requestId,{root,requirement:reqId,cancel:finishCancelled});
      signal?.addEventListener('abort',onAbort,{once:true});
    });
  }
  if(route==='/agent-options'){
    if(body.provider!=='antigravity')throw Error('网页预览未连接 Codex CLI，无法查询模型目录');
    const model=body.model==null || body.model==='default'?previewAgyModels[0]:previewAgyModels.find(m=>m.id===body.model);
    const options:AgentOptions={
      models:previewAgyModels.map(({id,label})=>({id,label})),
      efforts:(model?.efforts??[]).map(id=>({id,label:id}))
    };
    return options as T;
  }
  if(route===CANVAS_ROUTES.list){
    const rid=body.requirement||'';
    const includeArchived=Boolean(body.includeArchived);
    const canvases=[...previewCanvasStore.values()]
      .map(entry=>cloneJson(entry.summary))
      .filter(item=>(!rid || item.requirement===rid) && (includeArchived || !item.archived));
    return {canvases} as T;
  }
  if(route===CANVAS_ROUTES.get){
    const rec=body.canvasId?previewCanvasStore.get(body.canvasId):undefined;
    if(!rec)throw Error('找不到指定画布');
    const ver=typeof body.version==='number' && body.version>=1?body.version:rec.summary.currentVersion;
    const found=rec.versions.find(v=>v.meta.version===ver)??rec.versions[rec.versions.length-1];
    if(!found)throw Error('找不到指定画布版本');
    const theme=body.theme==='dark'?'dark':'light';
    const cachedSvg=rec.svgCache.get(`${found.meta.version}:${theme}`)??null;
    const detail:CanvasDetail={
      ...cloneJson(rec.summary),
      version:found.meta.version,
      content:found.content,
      ...(cachedSvg?{renderedSvg:cachedSvg}:{}),
      versions:cloneJson(rec.versions.map(v=>v.meta).reverse())
    };
    return detail as T;
  }
  if(route===CANVAS_ROUTES.save){
    const snap=repoSnapshots.get(body.root||sampleRepoRoot)??repoSnapshots.get(sampleRepoRoot)!;
    const rid=body.requirement||'req-1';
    const slug=(body.slug||'untitled').trim();
    const title=(body.title||slug).trim();
    const kind:CanvasKind=isCanvasKind(body.kind)?body.kind:'markdown';
    const rawContent=body.content??'';
    const finalContent=kind==='svg'?sanitizeSvg(rawContent).svg:rawContent;
    const hash=previewHash(finalContent);
    const nowMs=Date.now();
    let rec=[...previewCanvasStore.values()].find(r=>r.summary.requirement===rid && r.summary.slug===slug);
    if(rec){
      if(typeof body.expectedVersion==='number' && body.expectedVersion!==rec.summary.currentVersion){
        throw Error(`画布版本冲突：当前版本为 v${rec.summary.currentVersion}`);
      }
      const latest=rec.versions[rec.versions.length-1];
      if(!latest || latest.meta.contentSha256!==hash){
        const nextVer=rec.summary.currentVersion+1;
        rec.summary={
          ...rec.summary,
          title,
          kind,
          ...(body.language!==undefined?{language:body.language}:{}),
          currentVersion:nextVer,
          archived:false,
          updatedAt:nowMs
        };
        rec.versions.push({
          meta:{version:nextVer,contentSha256:hash,changeNote:body.changeNote??null,authorKind:'user',authorKey:'user',createdAt:nowMs},
          content:finalContent
        });
      }
    }else{
      const id='cv-'+(previewCanvasStore.size+1);
      rec={
        summary:{
          id,
          requirement:rid,
          slug,
          title,
          kind,
          ...(body.language?{language:body.language}:{}),
          currentVersion:1,
          pinned:false,
          archived:false,
          createdByKind:'user',
          createdByKey:'user',
          ...(body.sourceMessageId!==undefined?{sourceMessageId:body.sourceMessageId}:{}),
          createdAt:nowMs,
          updatedAt:nowMs
        },
        versions:[{
          meta:{version:1,contentSha256:hash,changeNote:body.changeNote??null,authorKind:'user',authorKey:'user',createdAt:nowMs},
          content:finalContent
        }],
        svgCache:new Map()
      };
      previewCanvasStore.set(id,rec);
    }
    syncPreviewCanvasesToSnapshot(snap);
    snap.seq++;
    const latest=rec.versions[rec.versions.length-1];
    return {
      ...cloneJson(rec.summary),
      version:latest.meta.version,
      content:latest.content,
      versions:cloneJson(rec.versions.map(v=>v.meta).reverse())
    } as T;
  }
  if(route===CANVAS_ROUTES.action){
    const snap=repoSnapshots.get(body.root||sampleRepoRoot)??repoSnapshots.get(sampleRepoRoot)!;
    const rec=body.canvasId?previewCanvasStore.get(body.canvasId):undefined;
    if(!rec)throw Error('找不到指定画布');
    const act=body.action as CanvasActionKind;
    const nowMs=Date.now();
    if(act==='delete'){
      previewCanvasStore.delete(rec.summary.id);
      syncPreviewCanvasesToSnapshot(snap);
      snap.seq++;
      return {ok:true,canvas:null} as T;
    }
    if(act==='pin')rec.summary.pinned=true;
    else if(act==='unpin')rec.summary.pinned=false;
    else if(act==='archive')rec.summary.archived=true;
    else if(act==='restore_archive')rec.summary.archived=false;
    else if(act==='restore_version'){
      const target=rec.versions.find(v=>v.meta.version===body.version);
      if(!target)throw Error('找不到要恢复的历史版本');
      const nextVer=rec.summary.currentVersion+1;
      rec.summary.currentVersion=nextVer;
      rec.summary.archived=false;
      rec.versions.push({
        meta:{version:nextVer,contentSha256:target.meta.contentSha256,changeNote:`恢复自 v${target.meta.version}`,authorKind:'user',authorKey:'user',createdAt:nowMs},
        content:target.content
      });
    }
    rec.summary.updatedAt=nowMs;
    syncPreviewCanvasesToSnapshot(snap);
    snap.seq++;
    return {ok:true,canvas:cloneJson(rec.summary)} as T;
  }
  if(route===CANVAS_ROUTES.cacheSvg){
    const rec=body.canvasId?previewCanvasStore.get(body.canvasId):undefined;
    if(!rec)throw Error('找不到指定画布');
    const cleaned=sanitizeSvg(body.svg??'').svg;
    const ver=typeof body.version==='number'?body.version:rec.summary.currentVersion;
    const theme=body.theme==='dark'?'dark':'light';
    rec.svgCache.set(`${ver}:${theme}`,cleaned);
    return {ok:true,svg:cleaned} as T;
  }
  if(route==='/peers/list')return [] as T;
  if(route==='/projects' || route==='/projects/migrate')return [...projects] as T;
  if(route==='/projects/remove'){
    projects=projects.filter(root=>root!==body.root);
    return [...projects] as T;
  }
  if(route==='/open'){
    const dir=(body.path||sampleRepoRoot).trim();
    const snap=repoSnapshots.get(dir)??repoSnapshots.get(sampleRepoRoot)!;
    if(!projects.includes(snap.project.root)){
      if(body.listedOnly)throw Error('仓库已从列表移除');
      projects.push(snap.project.root);
    }
    return copySnapshot(snap) as T;
  }
  if(route==='/snapshot'){
    const snap=repoSnapshots.get(body.root||sampleRepoRoot)??repoSnapshots.get(sampleRepoRoot)!;
    return copySnapshot(snap) as T;
  }
  if(route==='/coordinator'){
    const snap=repoSnapshots.get(body.root||sampleRepoRoot)??repoSnapshots.get(sampleRepoRoot)!;
    if(body.action==='diff')return {diff:sampleDiff} as T;
    if(body.action==='remove-worktree' && body.worktree){
      snap.spaces=snap.spaces.filter(s=>s.id!==body.worktree);
      snap.seq++;
      return copySnapshot(snap) as T;
    }
    if(body.action==='prune-worktrees'){
      snap.spaces=snap.spaces.filter(s=>!s.idle || !!s.active);
      snap.seq++;
      return copySnapshot(snap) as T;
    }
    if((body.action==='set-skip-verification' || body.action==='set-reviewer-enabled' || body.action==='set-reviewer-config') && body.requirement){
      const target=snap.requirements.find(r=>r.id===body.requirement);
      if(target){
        if(body.action==='set-reviewer-enabled'){
          target.reviewerEnabled=!!body.enabled;
        }else if(body.action==='set-reviewer-config'){
          target.reviewerConfig=normalizeAgentConfig(body.reviewerConfig);
        }else{
          const hasModule=typeof body.module==='boolean';
          const hasFull=typeof body.full==='boolean';
          const hasSkip=typeof body.skip==='boolean';
          const nextModule=hasModule?body.module!:hasSkip?body.skip!:skipModuleVerificationOf(target);
          const nextFull=hasFull?body.full!:hasSkip?body.skip!:skipFullVerificationOf(target);
          target.skipModuleVerification=nextModule;
          target.skipFullVerification=nextFull;
          target.skipVerification=nextModule || nextFull;
        }
      }
      snap.seq++;
      return {...copySnapshot(snap),requirement:body.requirement} as T;
    }
    if(body.action==='rename' && body.requirement && body.text?.trim()){
      const target=snap.requirements.find(r=>r.id===body.requirement);
      if(target)target.goal=body.text.trim();
      snap.seq++;
      return {...copySnapshot(snap),requirement:body.requirement} as T;
    }
    if(body.action==='delete' && body.requirement){
      snap.requirements=snap.requirements.filter(r=>r.id!==body.requirement);
      snap.tasks=snap.tasks.filter(t=>t.requirement!==body.requirement);
      snap.messages=snap.messages.filter(m=>m.requirement!==body.requirement);
      snap.timeline=snap.timeline.filter(t=>t.requirement!==body.requirement);
      for(const [cid,entry] of [...previewCanvasStore.entries()]){
        if(entry.summary.requirement===body.requirement)previewCanvasStore.delete(cid);
      }
      syncPreviewCanvasesToSnapshot(snap);
      snap.seq++;
      return copySnapshot(snap) as T;
    }
    if(body.action==='discuss'){
      const rid=body.requirement || 'req-'+(nextReq++);
      const existing=snap.requirements.find(r=>r.id===rid);
      if(existing && body.agents)existing.agents=effectiveAgents(body.agents);
      if(!existing){
        snap.requirements.push({
          agents:effectiveAgents(body.agents),
          reviewerEnabled:!!body.reviewerEnabled,
          reviewerConfig:body.readOnly?null:normalizeAgentConfig(body.reviewerConfig),
          id:rid,rev:1,goal:(body.text||'新会话').slice(0,28),state:'draft',
          plan:null,error:null,question:null,
          base:snap.repo.head,branch:snap.repo.branch,candidate:null,dir:null
        });
      }
      const attachments=JSON.stringify((body.attachments??[]).map(path=>({path,name:path.split(/[\\/]/).pop()||path})));
      if(body.text || body.attachments?.length){
        snap.messages.push({id:nextMsg++,requirement:rid,role:'user',content:body.text||'',attachments});
      }
      snap.messages.push({id:nextMsg++,requirement:rid,role:'assistant',content:'已收到消息（Web 样式预览示例回复）。',attachments:'[]'});
      snap.seq++;
      return {...copySnapshot(snap),requirement:rid} as T;
    }
    snap.seq++;
    return {...copySnapshot(snap),requirement:body.requirement||snap.requirements[0]?.id||''} as T;
  }
  if(route==='/review/submit'){
    const snap=repoSnapshots.get(body.root||sampleRepoRoot)??repoSnapshots.get(sampleRepoRoot)!;
    const target=body.requirement?snap.requirements.find(r=>r.id===body.requirement):undefined;
    if(target?.candidateReview){
      target.candidateReview.submission={sourceMessage:nextMsg,findingIds:body.findingIds??[],status:'submitted'};
      target.reviewerEnabled=false;
    }
    snap.seq++;
    return {...copySnapshot(snap),requirement:body.requirement||'',submission:'submitted'} as T;
  }
  if(route==='/pick')return {path:sampleRepoRoot} as T;
  if(route==='/reveal')return {} as T;
  if(route==='/files/list'){
    const dir=(body.path??'').replace(/^\/+|\/+$/g,'');
    return (sampleSourceTree[dir]??[]) as T;
  }
  if(route==='/files/read'){
    const rel=(body.path??'').replace(/^\/+/,'');
    const wsKey=`${body.root||sampleRepoRoot}\0workspace\0${rel}`;
    const content=previewSourceEdits.get(wsKey)??sampleSourceFiles.get(rel);
    if(content===undefined)throw Error('文件不存在: '+rel);
    return content as T;
  }
  if(route==='/source/read'){
    const root=body.root||sampleRepoRoot;
    const rel=(body.path??'').replace(/^\/+/,'');
    if(!rel || rel.split(/[\\/]/).includes('..'))throw Error('文件路径无效');
    const snap=repoSnapshots.get(root)??repoSnapshots.get(sampleRepoRoot)!;
    const req=body.requirement?snap.requirements.find(r=>r.id===body.requirement):undefined;
    const lockedStates=new Set(['planning','running','building','delivering','deleting','handing_off','handed_off','integration_conflict']);
    const isCandidate=Boolean(req?.dir && req?.candidate && !['running','building','delivering'].includes(req.state));
    const target=isCandidate?'candidate':'workspace';
    const writable=!req || !lockedStates.has(req.state);
    const editKey=target==='candidate'?`${root}\0candidate:${req!.id}\0${rel}`:`${root}\0workspace\0${rel}`;
    const content=previewSourceEdits.get(editKey)??sampleSourceFiles.get(rel);
    if(content===undefined)throw Error('文件不存在: '+rel);
    return {content,target,writable} as T;
  }
  if(route==='/source/write'){
    const root=body.root||sampleRepoRoot;
    const rel=(body.path??'').replace(/^\/+/,'');
    const content=typeof body.content==='string'?body.content:'';
    if(!rel || rel.split(/[\\/]/).includes('..'))throw Error('文件路径无效');
    const snap=repoSnapshots.get(root)??repoSnapshots.get(sampleRepoRoot)!;
    const req=body.requirement?snap.requirements.find(r=>r.id===body.requirement):undefined;
    const lockedStates=new Set(['planning','running','building','delivering','deleting','handing_off','handed_off','integration_conflict']);
    if(req && lockedStates.has(req.state))throw Error('当前会话正在执行，暂时无法直接编辑源码');
    if(req?.dir && req?.candidate){
      const editKey=`${root}\0candidate:${req.id}\0${rel}`;
      const prev=previewSourceEdits.get(editKey)??sampleSourceFiles.get(rel);
      previewSourceEdits.set(editKey,content);
      if(prev!==content){
        req.candidate='ed17'+String(nextEditSeq++).padStart(16,'0');
        snap.seq++;
        for(const fn of listeners)fn(snap.project.root);
      }
      return {ok:true,target:'candidate',candidate:req.candidate} as T;
    }
    const wsKey=`${root}\0workspace\0${rel}`;
    previewSourceEdits.set(wsKey,content);
    if(!snap.repo.changes.includes(rel))snap.repo.changes.push(rel);
    snap.seq++;
    for(const fn of listeners)fn(snap.project.root);
    return {ok:true,target:'workspace',candidate:null} as T;
  }
  if(route==='/skills')return [
    {name:'check-log',description:'按时间顺序核对日志并定位首因'},
    {name:'frontend-design',description:'构建风格鲜明、生产级的高品质前端界面，避免千篇一律的通用生成感'},
    {name:'grill-me',description:'围绕方案或设计沿决策树逐项追问澄清，给出推荐选项直至达成共识'},
    {name:'review',description:'按 P0-P3 优先级、仓库规则溯源与整体正确性结论审查代码改动'},
    {name:'review-text',description:'审校改动说明与交付文档'},
    {name:'rust-review',description:'检查 Rust 模块惯用法与错误处理'},
    {name:'simplify',description:'从复用、精简、效率与根因深度四个维度审查并行为等价地简化改动代码'}
  ] as T;
  if(route==='/attachments/pick')return {paths:[]} as T;
  if(route==='/attachments/paste' && typeof body.data==='string'){
    const name=body.name || 'screenshot.png';
    const path='/pasted/'+Date.now()+'-'+name;
    pastedFiles.set(path,{name,mime:'image/png',data:body.data});
    return {path,name,mime:'image/png',size:body.data.length} as T;
  }
  if(route==='/attachments/paste-clipboard')return {found:false} as T;
  if(route==='/attachments/preview' && body.path){
    const saved=pastedFiles.get(body.path);
    if(saved)return {mime:saved.mime,dataUrl:'data:'+saved.mime+';base64,'+saved.data} as T;
    return {mime:'image/png',dataUrl:''} as T;
  }
  if(route==='/retrospective'){
    const root=body.root||sampleRepoRoot;
    const snap=repoSnapshots.get(root)??repoSnapshots.get(sampleRepoRoot)!;
    const target=snap.requirements.find(r=>r.id===body.id);
    const baseData={
      kind:'repo' as const,
      id:body.id||target?.id||'req-1',
      root,
      title:target?.goal||'对齐项目视图与光棱观测台设计规范',
      state:target?.state||'artifact_ready',
      error:target?.error??null,
      metrics:{
        wallMs:184000,
        activeWallMs:184000,
        waitOnlyWallMs:0,
        unobservedMs:0,
        leadMs:28000,
        workerSumMs:228000,
        workerWallMs:138000,
        waitMs:12000,
        buildMs:18000,
        speedup:1.65,
        taskCount:2,
        succeededTasks:2,
        failedTasks:0,
        retryCount:1,
        commandCount:6,
        failedCommandCount:1,
        conflictCount:0,
        tokens:previewTokens()
      },
      spans:[
        {id:'lead-1',role:'lead',label:'协调员分析',state:'done',startMs:0,waitMs:0,execStartMs:0,endMs:28000,durationMs:28000,commandCount:2,failedCommands:0,critical:false},
        {id:'t-1',role:'worker',label:'1. 对齐右侧检查器与标题栏玻璃质感',state:'done',startMs:28000,waitMs:0,execStartMs:28000,endMs:166000,durationMs:138000,commandCount:2,failedCommands:1,critical:true},
        {id:'t-2',role:'worker',label:'2. 规范计划卡、问题卡与进度摘要排版',state:'done',startMs:28000,waitMs:12000,execStartMs:40000,endMs:130000,durationMs:90000,commandCount:1,failedCommands:0,critical:false},
        {id:'build-1',role:'build',label:'候选合成与验证',state:'done',startMs:166000,waitMs:0,execStartMs:166000,endMs:184000,durationMs:18000,commandCount:1,failedCommands:0,critical:false,
          reason:'首次合成候选',decisions:['首次执行模块检查'],phases:[{text:'模块检查',durationMs:9800,passed:true}]}
      ],
      slowCommands:[
        {owner:'1. 对齐右侧检查器与标题栏玻璃质感',command:'nsh check',durationMs:14200,exit:0,error:null},
        {owner:'候选合成与验证',command:'nsh test desktop/ChatApp.test.tsx',durationMs:9800,exit:0,error:null},
        {owner:'1. 对齐右侧检查器与标题栏玻璃质感',command:'bunx tsc --noEmit',durationMs:3400,exit:2,error:'TS2345: Type mismatch on RepoInspector.tsx'}
      ],
      failedCommands:[
        {owner:'1. 对齐右侧检查器与标题栏玻璃质感',command:'bunx tsc --noEmit',durationMs:3400,exit:2,error:'TS2345: Type mismatch on RepoInspector.tsx'}
      ]
    };
    return baseData as T;
  }
  if(route===AUTH_ROUTES.status){
    return previewAuthSnapshot() as T;
  }
  if(route===AUTH_ROUTES.loginStart){
    if(!isAuthProviderId(body.provider))throw Error('不支持的认证提供方');
    const providerId=body.provider;
    const entry=previewAuth[providerId];
    const nowMs=Date.now();
    const method:AuthLoginMethod=body.method??(providerId==='codex'?'browser':'code');
    if(method==='api_key'){
      const key=body.apiKey?.trim();
      if(!key)throw Error('请输入 API Key');
      previewAuth[providerId]={
        ...entry,
        status:'authenticated',
        installed:true,
        authenticated:true,
        authMode:'api_key',
        account:null,
        canLogout:true,
        login:null,
        checkedAt:nowMs
      };
      emitTopic(AUTH_TOPIC);
      emitTopic('quota');
      return {ok:true,session:null,snapshot:previewAuthSnapshot()} as T;
    }
    const loginId='preview-login-'+(nextPreviewLogin++);
    const session:AuthLoginSession=method==='device_code'
      ? {
        loginId,
        provider:providerId,
        method:'device_code',
        state:'pending',
        authUrl:'https://auth.openai.com/codex/device',
        verificationUrl:'https://auth.openai.com/codex/device',
        userCode:'AVLZ-2026',
        requiresCode:false,
        startedAt:nowMs,
        expiresAt:nowMs+15*60_000,
        message:'在浏览器中打开验证链接并输入设备码（Web 预览模拟）'
      }
      : method==='code'
        ? {
          loginId,
          provider:providerId,
          method:'code',
          state:'awaiting_code',
          authUrl:'https://accounts.google.com/o/oauth2/v2/auth?preview=1',
          requiresCode:true,
          startedAt:nowMs,
          expiresAt:nowMs+10*60_000,
          message:'请打开链接完成授权后粘贴授权码（Web 预览模拟）'
        }
        : {
          loginId,
          provider:providerId,
          method:'browser',
          state:'pending',
          authUrl:providerId==='codex'
            ?'https://auth.openai.com/oauth/authorize?preview=1'
            :'https://accounts.google.com/o/oauth2/v2/auth?preview=1',
          requiresCode:false,
          startedAt:nowMs,
          expiresAt:nowMs+10*60_000,
          message:'等待浏览器完成登录（Web 预览模拟）'
        };
    previewAuth[providerId]={...entry,login:session,checkedAt:nowMs};
    emitTopic(AUTH_TOPIC);
    return {ok:true,session:cloneJson(session),snapshot:previewAuthSnapshot()} as T;
  }
  if(route===AUTH_ROUTES.loginSubmitCode){
    if(!isAuthProviderId(body.provider))throw Error('不支持的认证提供方');
    if(!body.code?.trim())throw Error('请输入授权码');
    const providerId=body.provider;
    const entry=previewAuth[providerId];
    const nowMs=Date.now();
    previewAuth[providerId]={
      ...entry,
      status:'authenticated',
      installed:true,
      authenticated:true,
      authMode:providerId==='codex'?'chatgpt':'google',
      account:providerId==='codex'
        ? {email:'preview@avalonz.dev',plan:'pro'}
        : {email:'preview@avalonz.dev',name:'Avalonz Preview'},
      canLogout:true,
      login:null,
      checkedAt:nowMs
    };
    emitTopic(AUTH_TOPIC);
    emitTopic('quota');
    return {ok:true,session:null,snapshot:previewAuthSnapshot()} as T;
  }
  if(route===AUTH_ROUTES.loginCancel){
    if(!isAuthProviderId(body.provider))throw Error('不支持的认证提供方');
    const providerId=body.provider;
    previewAuth[providerId]={
      ...previewAuth[providerId],
      login:null,
      checkedAt:Date.now()
    };
    emitTopic(AUTH_TOPIC);
    return {ok:true,session:null,snapshot:previewAuthSnapshot()} as T;
  }
  if(route===AUTH_ROUTES.logout){
    if(!isAuthProviderId(body.provider))throw Error('不支持的认证提供方');
    const providerId=body.provider;
    const nextEntry:ProviderAuthStatus={
      ...previewAuth[providerId],
      status:'unauthenticated',
      authenticated:false,
      account:null,
      canLogout:false,
      login:null,
      checkedAt:Date.now()
    };
    delete nextEntry.authMode;
    previewAuth[providerId]=nextEntry;
    emitTopic(AUTH_TOPIC);
    emitTopic('quota');
    return {ok:true,session:null,snapshot:previewAuthSnapshot()} as T;
  }
  if(route==='/system')return {
    release,schema:0,git:'git · Web 预览',state:'Web 样式预览',
    codex:{
      ready:previewAuth.codex.authenticated,
      version:'Codex CLI · 样例',
      ...(previewAuth.codex.authMode?{authMode:previewAuth.codex.authMode}:{}),
      ...(previewAuth.codex.account?{account:cloneJson(previewAuth.codex.account)}:{})
    },
    antigravity:{
      ready:previewAuth.antigravity.authenticated,
      version:'1.6.3',
      minVersion:'1.6.2',
      versionSupported:true,
      ...(previewAuth.antigravity.authMode?{authMode:previewAuth.antigravity.authMode}:{}),
      ...(previewAuth.antigravity.account?{account:cloneJson(previewAuth.antigravity.account)}:{})
    },
    active:0
  } as T;
  if(route==='/quota'){
    const nowMs=Date.now();
    const codexQuota=!previewAuth.codex.authenticated
      ? {
        provider:'codex' as const,
        status:'unauthenticated' as const,
        accountReady:false,
        fetchedAt:nowMs,
        windows:[],
        message:'需运行 codex login 登录'
      }
      : previewAuth.codex.authMode==='api_key'
        ? {
          provider:'codex' as const,
          status:'api_key' as const,
          accountReady:true,
          fetchedAt:nowMs,
          windows:[],
          message:'API Key 按量模式无订阅额度'
        }
        : {
          provider:'codex' as const,
          status:'ready' as const,
          accountReady:true,
          source:'live' as const,
          fetchedAt:nowMs,
          windows:[
            {id:'secondary',label:'5小时',remainingPercent:72,resetsAt:nowMs+3*3600_000+18*60_000,windowSeconds:18_000},
            {id:'primary',label:'7天',remainingPercent:14,resetsAt:nowMs+4*86_400_000+2*3600_000,windowSeconds:604_800}
          ]
        };
    const agyQuota=!previewAuth.antigravity.authenticated
      ? {
        provider:'antigravity' as const,
        status:'unauthenticated' as const,
        accountReady:false,
        fetchedAt:nowMs,
        windows:[],
        message:'请先运行 agy login 登录 Antigravity'
      }
      : {
        provider:'antigravity' as const,
        status:'ready' as const,
        accountReady:true,
        source:'live' as const,
        fetchedAt:nowMs,
        windows:[
          {id:'gemini-5h',label:'5小时',group:'Gemini',remainingPercent:98,resetsAt:nowMs+4*3600_000+23*60_000,windowSeconds:18_000},
          {id:'gemini-weekly',label:'周限额',group:'Gemini',remainingPercent:100,resetsAt:nowMs+6*86_400_000+23*3600_000,windowSeconds:604_800},
          {id:'3p-5h',label:'5小时',group:'Claude / GPT',remainingPercent:100,resetsAt:null,windowSeconds:18_000},
          {id:'3p-weekly',label:'周限额',group:'Claude / GPT',remainingPercent:100,resetsAt:null,windowSeconds:604_800}
        ]
      };
    return {
      updatedAt:nowMs,
      providers:[codexQuota,agyQuota]
    } as T;
  }
  throw Error('此操作仅在桌面端可用');
};

request.subscribe=(listener:(topic:string)=>void)=>{listeners.add(listener);return ()=>{listeners.delete(listener);};};

function App(){
  return <ErrorBoundary fallback={(err,reset)=><View class="flex-1 items-center justify-center p-6 gap-3 bg-background">
    <Text class={headingClass}>界面发生意外错误</Text>
    <Text class={captionClass}>可重新加载界面继续使用。</Text>
    <Text class={captionClass} style={{maxWidth:520,textAlign:'center'}}>{err instanceof Error && err.message ? err.message : String(err)}</Text>
    <Action variant="primary" label="重新加载界面" onPress={reset}/>
  </View>}>
    <WorkbenchApp request={request}/>
  </ErrorBoundary>;
}

mount(App);
