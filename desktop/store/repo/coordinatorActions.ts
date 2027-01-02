import {batch,untracked,type Signal} from 'nsh';
import {defaultAgents,normalizeAgentConfig,type AgentConfig,type AgentSelection,type SessionAgents} from '../../../shared/agents';
import {
  canonicalRepoFilePath,draftAttachmentBytes,draftAttachmentName,formatMobileUploadPath,
  formatRepoFileDraftPath,isDraftAudioAttachment,isDraftImageAttachment,isDraftVideoAttachment,
  isImageFilename,isReusableRepoFile,mediaMimeForFilename,mobileUploadPrefix,newId,parseMobileUploadRef
} from '../../../shared/chat';
import {formatAccessError,type CandidateReviewTarget,type RequestFn} from '../../../shared/request';
import {canonicalAttachmentPath,isBoardFilePath} from '../boardAttachments';
import {createDeliveryError,getMessageAttachments,getTaskSpec,parseDeliveryError,reviewBlocksMerge,type TaskAction} from '../repoSelectors';
import type {
  BoardPost,ConflictDeliveryPolicy,DeliveryError,DiffOptions,DiffResponse,NativeDiscussMode,QueuedNativeMessage,
  RecalledNativeMessage,RepoInspectorItem,RepoMessage,RepoMessageAttachment,RepoSnapshot,RepoSnapshotResponse,
  Requirement,StoreConfirmFn,StoreNotifyFn,TaskRow
} from '../repoTypes';
import {
  formatSkippedAttachmentsToast,type CoordinatorRetry,type DraftTask
} from './drafts';
import {
  optimisticConflictPattern,type RepoFederationBindings,type SnapshotCursor,type WorkItem
} from './snapshotSync';

function sameBoardPostAttachments(a:BoardPost['attachments'],b:BoardPost['attachments']):boolean{
  if(a===b)return true;
  const la=a?.length??0,lb=b?.length??0;
  if(la!==lb)return false;
  for(let i=0;i<la;i++){
    const x=a![i],y=b![i];
    if(x.path!==y.path || x.name!==y.name || x.mime!==y.mime || x.bytes!==y.bytes)return false;
  }
  return true;
}

function mergeReturnedBoardPost(next:RepoSnapshot,returned:BoardPost|undefined):RepoSnapshot{
  if(!returned)return next;
  const existing=next.boardPosts??[];
  const idx=existing.findIndex(p=>p.id===returned.id);
  if(idx>=0 && existing[idx].pinned===returned.pinned && existing[idx].body===returned.body
    && sameBoardPostAttachments(existing[idx].attachments,returned.attachments))return next;
  const boardPosts=idx>=0
    ? existing.map((p,i)=>i===idx?returned:p)
    : [...existing,returned].sort((a,b)=>a.id-b.id);
  return {...next,boardPosts};
}

export type CoordinatorActionsDeps={
  request:RequestFn;
  mobile:boolean;
  isRemotePeer:boolean;
  isClosed:()=>boolean;
  notify:StoreNotifyFn;
  confirm?:StoreConfirmFn;
  activeRepo:Signal<string>;
  requirement:Signal<string>;
  snapshots:Signal<Record<string,RepoSnapshot>>;
  workspacesRepo:Signal<string>;
  workspacesError:Signal<string>;
  diffFilePickerOpen:Signal<boolean>;
  deliveryError:Signal<DeliveryError|null>;
  setStatus:(v:string)=>void;
  snapshot:()=>RepoSnapshot|null;
  repo:()=>{root:string}|null;
  selectedRequirement:()=>Requirement|undefined;
  savedMessages:()=>RepoMessage[];
  sessionTasksById:()=>ReadonlyMap<string,TaskRow>;
  canRunTaskAction:(action:TaskAction,task:TaskRow|undefined)=>boolean;
  activeInspector:()=>RepoInspectorItem|null;
  activeQuestion:()=>Requirement['question'];
  questionKey:()=>string;
  reviewerEnabled:()=>boolean;
  readOnly:()=>boolean;
  busy:(root?:string,id?:string)=>boolean;
  isDisconnected:()=>boolean;
  getNavigation:()=>number;
  getFederation:()=>RepoFederationBindings|undefined;
  acceptedStops:Set<string>;
  answeredQuestions:Signal<Record<string,string>>;
  pending:Signal<Record<string,RepoSnapshot['messages']>>;
  pendingQueued:Signal<Record<string,QueuedNativeMessage[]>>;
  clearPending:(key:string,prune?:boolean)=>void;
  clearPendingQueued:(key:string,clientId:string,prune?:boolean)=>void;
  setInterruptingPending:(key:string,delta:1|-1)=>void;
  runAction:(item:WorkItem,fn:()=>Promise<void>,onError?:(message:string)=>void)=>Promise<boolean>;
  runUnrestrictedAction:(item:WorkItem,fn:()=>Promise<void>,onError?:(message:string)=>void)=>Promise<boolean>;
  snapshotCursor:(snap:RepoSnapshot|undefined,root?:string)=>SnapshotCursor;
  requestCoordinatorSnapshot:<R extends RepoSnapshotResponse>(
    root:string,body:object,base?:RepoSnapshot,route?:string
  )=>Promise<{response:R;snapshot:RepoSnapshot}>;
  ingestRepoSnapshot:(root:string,response:RepoSnapshotResponse,base?:RepoSnapshot,forceFull?:boolean)=>RepoSnapshot|undefined;
  storeSnapshot:(root:string,next:RepoSnapshot,syncNative?:boolean)=>void;
  patchStoredSnapshot:(root:string,patch:(snap:RepoSnapshot)=>RepoSnapshot)=>void;
  refresh:(topic?:string)=>Promise<void>;
  selectRequirement:(root:string,rid:string,tokens?:string[])=>Promise<void>;
  draftKey:()=>string;
  drafts:Signal<Record<string,string>>;
  draftFiles:Signal<Record<string,string[]>>;
  draftTasks:Signal<Record<string,DraftTask>>;
  discussionRetries:Map<string,CoordinatorRetry>;
  setDraftTask:(id:string,title:string)=>void;
  removeDraftTask:(key?:string)=>void;
  setComposerError:(message:string,key?:string)=>void;
  persistDrafts:(immediate?:boolean)=>void;
  bumpFillDraftSeq:()=>void;
  focusComposerAtPos:(pos:number)=>void;
  agentDrafts:Signal<Record<string,{selection:AgentSelection;expectedAgents?:SessionAgents}>>;
  draftReviewers:Signal<Record<string,boolean>>;
  draftReviewerConfigs:Signal<Record<string,AgentConfig|null>>;
  imagePreviews:Signal<Record<string,string>>;
  messagePreviews:Signal<Record<string,string>>;
  pruneDraftPreviews:()=>void;
  loadAttachmentPreview:(filePath:string,force?:boolean)=>void;
};

export function createCoordinatorActionsController(deps:CoordinatorActionsDeps){
  const {
    request,mobile,isRemotePeer,isClosed,notify,activeRepo,requirement,snapshots,
    workspacesRepo,workspacesError,diffFilePickerOpen,deliveryError,setStatus,snapshot,repo,
    selectedRequirement,savedMessages,sessionTasksById,
    activeQuestion,questionKey,reviewerEnabled,readOnly,busy,isDisconnected,getNavigation,
    getFederation,acceptedStops,answeredQuestions,pending,pendingQueued,clearPending,
    clearPendingQueued,setInterruptingPending,runAction,runUnrestrictedAction,snapshotCursor,
    requestCoordinatorSnapshot,ingestRepoSnapshot,storeSnapshot,patchStoredSnapshot,refresh,
    selectRequirement,draftKey,drafts,draftFiles,draftTasks,
    discussionRetries,setDraftTask,removeDraftTask,setComposerError,persistDrafts,
    bumpFillDraftSeq,focusComposerAtPos,agentDrafts,draftReviewers,draftReviewerConfigs,
    imagePreviews,messagePreviews,pruneDraftPreviews,loadAttachmentPreview
  }=deps;

  const retries=new Map<string,CoordinatorRetry>();
  const confirmingManage=new Set<string>();
  let nextOptimisticQueueId=-1;

  function submitFindings(target:CandidateReviewTarget,findingIds:readonly string[]){
    const sortedIds=[...findingIds].sort();
    if(!sortedIds.length)return Promise.resolve(false);
    const key=draftKey();
    return runAction({action:'submit-findings',root:activeRepo(),id:requirement()},async()=>{
      const current=repo();
      if(!current)throw new Error('请先打开仓库');
      const rid=requirement(),visit=getNavigation();
      if(current.root!==target.root || rid!==target.requirement)throw new Error('候选已切换，请在当前卡片上操作');
      const snap=snapshot();
      const snapReq=rid?snap?.requirements.find(r=>r.id===rid):undefined;
      const payload={...target,findingIds:sortedIds};
      const fingerprint=JSON.stringify(payload);
      const submission=snapReq?.candidateReview?.submission??null;
      const retryKey=JSON.stringify([key,'submit-findings',submission?.status==='failed'?submission.sourceMessage:null]);
      let retry=retries.get(retryKey);
      if(retry?.body!==fingerprint){
        retry={body:fingerprint,id:newId(),rev:target.expectedRev,messageCount:0,cursor:snapshotCursor(snap??undefined,current.root)};
        retries.set(retryKey,retry);
      }
      let next:RepoSnapshot;
      let nextReq=rid;
      try{
        const result=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string;submission?:'submitted'|'alreadySubmitted'}>(
          current.root,{...payload,...retry.cursor,id:retry.id},snap??undefined,'/review/submit'
        );
        next=result.snapshot;
        nextReq=result.response.requirement??rid;
        if(!result.response.submission)throw new Error('未收到协调员响应，请重试提交');
        const message=result.response.submission==='alreadySubmitted'
          ? '这些问题已提交给协调员'
          : `已将 ${sortedIds.length} 个问题提交给协调员`;
        notify(message,'success');
      }catch(e){
        const errText=formatAccessError(e);
        if(optimisticConflictPattern.test(errText)){
          retries.delete(retryKey);
        }
        await refresh(current.root);
        throw e;
      }
      retries.delete(retryKey);
      batch(()=>{
        storeSnapshot(current.root,next);
        if(visit!==getNavigation() || activeRepo()!==current.root || requirement()!==rid)return;
        if(nextReq!==rid)diffFilePickerOpen.set(false);
        requirement.set(nextReq);
        setStatus('');
        deliveryError.set(null);
      });
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  const confirmingRedo=new Set<string>();
  async function sendCoordinator(actionName:string,text:string,task?:string,attachments?:string[],candidate?:string){
    if(actionName==='wake-task')return task?wakeTask(task,text):false;
    if(actionName==='new-task-session' && task){
      const target=sessionTasksById().get(task);
      if(!target || !deps.canRunTaskAction(actionName,target))return false;
      const spec=getTaskSpec(target);
      if(spec.workspace==='direct'){
        const scope=draftKey(),key=scope+'\0'+task;
        const visit=getNavigation(),entry=deps.activeInspector(),rev=selectedRequirement()?.rev;
        if(!deps.confirm || confirmingRedo.has(key))return false;
        confirmingRedo.add(key);
        try{
          const answer=await deps.confirm({
            title:'在当前工作区重做任务？',
            description:spec.title+'\n将新建执行会话，仍会直接修改当前工作区。已有改动不会自动撤销。重做后如需回滚，只能恢复到本次重做前的文件状态。',
            actions:[{id:'cancel',label:'取消',role:'cancel'},{id:'redo',label:'在当前工作区重做',role:'destructive'}]
          });
          if(answer?.action!=='redo' || visit!==getNavigation() || entry!==deps.activeInspector()
            || scope!==draftKey() || rev!==selectedRequirement()?.rev || !deps.canRunTaskAction(actionName,target))return false;
        }finally{
          confirmingRedo.delete(key);
        }
      }
    }
    return coordinatorAction(actionName,text,{task,attachments,candidate});
  }
  function sendDiscussion(text:string,attachments:string[],questionTaskId?:string|null,mode?:NativeDiscussMode){
    if(questionTaskId && draftTasks()[draftKey()]?.id!==questionTaskId){
      const task=sessionTasksById().get(questionTaskId);
      setDraftTask(questionTaskId,task?getTaskSpec(task).title:questionTaskId);
    }
    return coordinatorAction('discuss',text,{attachments,mode});
  }
  function confirmDiscussion(discussionMessage:number,start:boolean){
    return coordinatorAction(start?'start':'confirm-discussion','',{discussionMessage});
  }
  function planDiscussion(discussionMessage:number){
    return coordinatorAction('plan-discussion','',{discussionMessage});
  }

  function coordinatorAction(actionName:string,text:string,{task,attachments,candidate,discussionMessage,mode}:{
    task?:string;attachments?:string[];candidate?:string;discussionMessage?:number;mode?:NativeDiscussMode
  }){
    const isMerge=['merge','test-and-merge','skip-test-and-merge'].includes(actionName);
    if(isMerge && reviewBlocksMerge(selectedRequirement()))return Promise.resolve(false);
    const isDelivery=isMerge || ['rebase','resolve','simplify'].includes(actionName);
    const isDiscuss=actionName==='discuss';
    const key=draftKey();
    const sentTask=isDiscuss?draftTasks()[key]:undefined;
    let optimisticQueuedId='';
    let optimisticInterruptKey='';
    return runAction({action:actionName,root:activeRepo(),id:requirement(),task},async()=>{
      if(isDelivery)deliveryError.set(null);
      const current=repo();
      if(!current)throw new Error('请先打开仓库');
      const rid=requirement(),visit=getNavigation();
      const snap=snapshot();
      const snapReq=rid?snap?.requirements.find(r=>r.id===rid):undefined;
      const selected=snapReq;
      if(actionName==='stop' && selected?.candidateRun){
        await request('/coordinator',{root:current.root,requirement:rid,action:'stop-candidate',run:selected.candidateRun});
        const latest=snapshots()[current.root];
        if(latest?.requirements.some(r=>r.candidateRun===selected.candidateRun)){
          acceptedStops.add(selected.candidateRun);
          patchStoredSnapshot(current.root,snap=>({
            ...snap,
            requirements:snap.requirements.map(r=>r.candidateRun===selected.candidateRun?{...r,stopping:true}:r)
          }));
        }
        void refresh(current.root);
        return;
      }
      const useExpectedRev=!!rid && snapReq?.rev!==undefined && !['stop','stop-analysis','stop-task','stop-review','pause'].includes(actionName);
      const newDiscussion=isDiscuss && !rid;
      const liveAnalysis=isDiscuss && !!rid && (snapReq?.nativeLive!==undefined
        ? (snapReq.nativeLive || !!snapReq.interrupting)
        : (snapReq?.state==='planning' || !!snapReq?.interrupting));
      const discussMode:NativeDiscussMode|undefined=liveAnalysis?mode:undefined;
      const optimisticQueue=liveAnalysis && discussMode!=='interrupt';
      const optimisticInterrupt=liveAnalysis && discussMode==='interrupt';
      const wireAttachments=attachments?.length
        ? attachments.map(p=>isReusableRepoFile(p)?canonicalRepoFilePath(p):p)
        : undefined;
      const agentDraft=isDiscuss || actionName==='start'?agentDrafts()[key]:undefined;
      const wireAgents=newDiscussion
        ? (agentDraft?.selection??defaultAgents)
        : agentDraft?.selection;
      const draftReviewerConfig=newDiscussion
        ? normalizeAgentConfig(draftReviewerConfigs()[current.root])
        : null;
      const body={
        root:current.root,
        requirement:rid||undefined,
        rev:selected?.rev,
        ...(useExpectedRev?{expectedRev:snapReq!.rev}:{}),
        ...((isMerge || actionName==='simplify' || actionName==='stop-review') && selected?.candidateReview
          ?{candidateVersion:selected.candidateReview.version}:{}),
        ...(actionName==='stop-analysis'?{analysis:selected?.analysis}:{}),
        ...(actionName==='skip-test-and-merge'?{candidate}:{}),
        ...(actionName==='test-and-merge'?{candidate:selected?.question?.mergeCandidate,command:text}:{}),
        ...(['simplify','review'].includes(actionName)?{candidate:selected?.candidate}:{}),
        ...(actionName==='merge' && (selected?.candidate || selected?.question?.mergeCandidate)?{candidate:selected?.candidate || selected?.question?.mergeCandidate}:{}),
        ...(task && ['stop-task','retry','new-task-session'].includes(actionName)?{attempt:sessionTasksById().get(task)?.current_attempt}:{}),
        ...(wireAgents?{agents:wireAgents}:{}),
        ...(rid && agentDraft?{expectedAgents:agentDraft.expectedAgents}:{}),
        ...(discussMode?{mode:discussMode}:{}),
        ...(newDiscussion?{
          ...(reviewerEnabled()?{reviewerEnabled:true}:{}),
          ...(draftReviewerConfig?{reviewerConfig:draftReviewerConfig}:{})
        }:{}),
        action:actionName,
        ...(sentTask?{targetTaskId:sentTask.id}:{}),
        discussionMessage,
        text:actionName==='test-and-merge'?undefined:text,
        attachments:wireAttachments,
        task
      };
      const fingerprint=JSON.stringify(isDiscuss?{...body,rev:undefined,expectedRev:undefined}:body);
      const attempts=isDiscuss?discussionRetries:retries;
      const retryKey=isDiscuss?key:JSON.stringify([key,actionName,task]);
      const priorMessages=isDiscuss?savedMessages():[];
      const question=isDiscuss?activeQuestion():null;
      const answering=question && !question.mergeCandidate && (!sentTask || sentTask.id===question.targetTaskId)?questionKey():'';
      let retry=attempts.get(retryKey);
      if(retry?.body!==fingerprint){
        retry={body:fingerprint,id:newId(),rev:body.rev,messageCount:priorMessages.length,cursor:snapshotCursor(snap??undefined,current.root)};
        attempts.set(retryKey,retry);
      }
      if(isDiscuss){
        const parsedAttachments:RepoMessageAttachment[]=(attachments??[]).map(path=>{
          const name=draftAttachmentName(path);
          const bytes=draftAttachmentBytes(path);
          const mime=isDraftImageAttachment(path) && !isImageFilename(name)
            ? 'image/*'
            : isDraftVideoAttachment(path)
              ? (mediaMimeForFilename(name) ?? 'video/*')
              : isDraftAudioAttachment(path)
                ? (mediaMimeForFilename(name) ?? 'audio/*')
                : undefined;
          return {
            path,
            name,
            ...(mime?{mime}:{}),
            ...(Number.isFinite(bytes) && bytes>=0?{bytes}:{})
          };
        });
        if(optimisticQueue){
          const queuedItem:QueuedNativeMessage={
            id:nextOptimisticQueueId--,
            clientId:retry.id,
            content:text,
            attachments:JSON.stringify(parsedAttachments),
            parsedAttachments,
            ...(sentTask?{targetTaskId:sentTask.id}:{}),
            createdAt:Date.now()
          };
          optimisticQueuedId=retry.id;
          pendingQueued.set({...untracked(pendingQueued),[key]:[...(untracked(pendingQueued)[key]??[]),queuedItem]});
          setComposerError('',key);
        }else if(optimisticInterrupt){
          optimisticInterruptKey=key;
          setInterruptingPending(key,1);
          setComposerError('',key);
        }else{
          const message:RepoMessage={clientId:retry.id,requirement:rid,role:'user',content:text,createdAt:Date.now(),analysisState:'queued',
            ...(sentTask?{targetTaskId:sentTask.id}:{}),
            attachments:JSON.stringify(parsedAttachments),parsedAttachments};
          const messages=priorMessages.slice(0,retry.messageCount);
          messages.push(message);
          pending.set({...pending(),[key]:messages});
          setComposerError('',key);
        }
      }
      let next:RepoSnapshot;
      let nextReq=rid;
      try{
        const result=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string}>(
          current.root,{...body,rev:retry.rev,...(useExpectedRev && retry.rev!==undefined?{expectedRev:retry.rev}:{}),...retry.cursor,id:retry.id},snap??undefined
        );
        next=result.snapshot;
        nextReq=result.response.requirement??rid;
      }catch(e){
        const errText=formatAccessError(e);
        const conflict=optimisticConflictPattern.test(errText);
        if(conflict){
          discussionRetries.delete(key);
          retries.delete(retryKey);
        }else if(isDiscuss && !drafts()[key]){
          discussionRetries.set(key,retry);
        }
        if(conflict)await refresh(current.root);
        if(isDelivery){
          const err=createDeliveryError(rid,actionName,e,errText);
          if(key===draftKey())deliveryError.set(err);
          else notify(parseDeliveryError(actionName,err.raw,err).title,'danger');
          return;
        }
        throw e;
      }
      attempts.delete(retryKey);
      batch(()=>{
        if(answering)answeredQuestions.set({...answeredQuestions(),[key]:answering});
        if(isDiscuss){
          if(optimisticQueuedId){
            clearPendingQueued(key,optimisticQueuedId);
            optimisticQueuedId='';
          }else if(optimisticInterruptKey){
            setInterruptingPending(optimisticInterruptKey,-1);
            optimisticInterruptKey='';
          }else{
            clearPending(key);
          }
        }
        if(sentTask && draftTasks()[key]===sentTask)removeDraftTask(key);
        if(newDiscussion && draftReviewers()[current.root]){
          const remaining={...draftReviewers()};
          delete remaining[current.root];
          draftReviewers.set(remaining);
        }
        if(newDiscussion && draftReviewerConfigs()[current.root]!==undefined){
          const remaining={...draftReviewerConfigs()};
          delete remaining[current.root];
          draftReviewerConfigs.set(remaining);
        }
        if(agentDraft && agentDraft===agentDrafts()[key]){
          const remaining={...agentDrafts()};
          delete remaining[key];
          agentDrafts.set(remaining);
        }
        storeSnapshot(current.root,next);
        if(visit!==getNavigation() || activeRepo()!==current.root || requirement()!==rid)return;
        if(nextReq!==rid)diffFilePickerOpen.set(false);
        requirement.set(nextReq);
        setStatus('');
        deliveryError.set(null);
      });
      if(actionName==='merge' && next.requirements.some(r=>r.id===nextReq && r.state==='merged'))notify('已合并候选提交到目标分支','success');
      else if(actionName==='rebase')notify('已开始基于目标分支最新提交重建候选');
      else if(actionName==='resolve')notify('已派发冲突解决任务');
    },message=>{
      if(isDiscuss)batch(()=>{
        if(optimisticQueuedId){
          clearPendingQueued(key,optimisticQueuedId,false);
          optimisticQueuedId='';
        }else if(optimisticInterruptKey){
          setInterruptingPending(optimisticInterruptKey,-1);
          optimisticInterruptKey='';
        }else{
          clearPending(key,false);
        }
        setComposerError(message,key);
      });
      else if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  function applyRecalledDraft(key:string,recalled:RecalledNativeMessage,targetTaskTitle?:string){
    if(isClosed())return;
    const crossDevice=mobile || isRemotePeer;
    const items:RepoMessageAttachment[]=[];
    const seen=new Set<string>();
    for(const item of recalled.attachments??[]){
      if(!item?.path)continue;
      const canonical=canonicalRepoFilePath(item.path);
      if(seen.has(canonical))continue;
      seen.add(canonical);
      items.push(item);
    }
    const recalledFiles:string[]=[];
    const skipped:Array<{name:string;reason:string}>=[];
    for(const item of items){
      if(item.path.startsWith(mobileUploadPrefix)){
        if(parseMobileUploadRef(item.path)){
          recalledFiles.push(item.path);
        }else{
          const handle=item.path.slice(mobileUploadPrefix.length).split('/')[0];
          recalledFiles.push(handle?formatMobileUploadPath(handle,item.bytes??0,item.name||handle):item.path);
        }
        continue;
      }
      if(isReusableRepoFile(item.path)){
        recalledFiles.push(formatRepoFileDraftPath(item.path,item.name,item.bytes,item.mime));
        continue;
      }
      if(isBoardFilePath(canonicalAttachmentPath(item.path))){
        recalledFiles.push(item.path);
        continue;
      }
      if(crossDevice){
        skipped.push({name:item.name || draftAttachmentName(item.path),reason:'不可跨端回填'});
      }else{
        recalledFiles.push(item.path);
      }
    }
    const prevText=untracked(drafts)[key]??'';
    const recalledText=recalled.content??'';
    const nextText=prevText.trim()
      ? (recalledText.trim()?recalledText+'\n\n'+prevText:prevText)
      : recalledText;
    const prevFiles=untracked(draftFiles)[key]??[];
    const nextFiles=recalledFiles.length
      ? [...new Set([...recalledFiles,...prevFiles])].slice(0,16)
      : prevFiles;
    const recalledTaskId=recalled.targetTaskId?.trim() || '';
    const seedPreviews:Record<string,string>={};
    const previewToLoad:string[]=[];
    const msgPrevs=untracked(messagePreviews);
    const imgPrevs=untracked(imagePreviews);
    for(const filePath of recalledFiles){
      if(!nextFiles.includes(filePath) || !isDraftImageAttachment(filePath))continue;
      const canonical=canonicalRepoFilePath(filePath);
      const existing=msgPrevs[canonical] ?? msgPrevs[filePath] ?? imgPrevs[filePath];
      if(existing && !existing.startsWith('blob:')){
        seedPreviews[filePath]=existing;
      }else{
        previewToLoad.push(filePath);
      }
    }
    batch(()=>{
      if(key===draftKey())bumpFillDraftSeq();
      discussionRetries.delete(key);
      drafts.set({...untracked(drafts),[key]:nextText});
      if(nextFiles!==prevFiles){
        const nextDraftFiles={...untracked(draftFiles)};
        if(nextFiles.length)nextDraftFiles[key]=nextFiles;
        else delete nextDraftFiles[key];
        draftFiles.set(nextDraftFiles);
      }
      if(recalledTaskId && targetTaskTitle){
        draftTasks.set({...untracked(draftTasks),[key]:{id:recalledTaskId,title:targetTaskTitle}});
      }
      setComposerError('',key);
      if(Object.keys(seedPreviews).length){
        imagePreviews.set({...untracked(imagePreviews),...seedPreviews});
      }
      pruneDraftPreviews();
      for(const filePath of previewToLoad){
        loadAttachmentPreview(filePath,false);
      }
    });
    persistDrafts(true);
    if(draftKey()===key)focusComposerAtPos(nextText.length);
    if(skipped.length){
      notify(formatSkippedAttachmentsToast(skipped,crossDevice),'warning');
    }
  }

  function promoteQueuedMessage(queueId:number):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    if(!root || !rid || !selected || readOnly() || isDisconnected())return Promise.resolve(false);
    if(!Number.isSafeInteger(queueId) || queueId<=0)return Promise.resolve(false);
    if(!(selected.queuedMessages??[]).some(item=>item.id===queueId))return Promise.resolve(false);
    const key=draftKey(),visit=getNavigation();
    let markedInterrupt=false;
    return runAction({action:'promote-queued',root,id:rid,task:String(queueId)},async()=>{
      const prev=snapshots()[root];
      const latestReq=prev?.requirements.find(r=>r.id===rid)??selected;
      if((latestReq.nativeLive ?? latestReq.state==='planning') || !!latestReq.interrupting){
        markedInterrupt=true;
        setInterruptingPending(key,1);
      }
      try{
        const {snapshot:next}=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string}>(
          root,
          {root,requirement:rid,action:'promote-queued',queueId,id:newId(),...snapshotCursor(prev,root)},
          prev
        );
        batch(()=>{
          if(markedInterrupt){
            setInterruptingPending(key,-1);
            markedInterrupt=false;
          }
          storeSnapshot(root,next);
          if(visit===getNavigation() && activeRepo()===root && requirement()===rid)setStatus('');
        });
      }catch(e){
        if(markedInterrupt){
          setInterruptingPending(key,-1);
          markedInterrupt=false;
        }
        void refresh(root);
        throw e;
      }
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  function recallQueuedMessage(queueId:number):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    if(!root || !rid || !selected || readOnly() || isDisconnected())return Promise.resolve(false);
    if(!Number.isSafeInteger(queueId) || queueId<=0)return Promise.resolve(false);
    const fallbackItem=(selected.queuedMessages??[]).find(item=>item.id===queueId);
    if(!fallbackItem)return Promise.resolve(false);
    const key=draftKey(),visit=getNavigation();
    return runAction({action:'recall-queued',root,id:rid,task:String(queueId)},async()=>{
      const prev=snapshots()[root];
      try{
        const {response,snapshot:next}=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string;recalled?:RecalledNativeMessage}>(
          root,
          {root,requirement:rid,action:'recall-queued',queueId,id:newId(),...snapshotCursor(prev,root)},
          prev
        );
        const recalled=response.recalled??(fallbackItem
          ? {
            id:fallbackItem.id,
            content:fallbackItem.content,
            attachments:getMessageAttachments(fallbackItem),
            ...(fallbackItem.targetTaskId?{targetTaskId:fallbackItem.targetTaskId}:{})
          }
          : undefined);
        const recalledTaskId=recalled?.targetTaskId?.trim() || '';
        const recalledTask=recalledTaskId
          ? next.tasks.find(t=>t.id===recalledTaskId && t.requirement===rid)
          : undefined;
        const recalledTaskTitle=recalledTaskId
          ? ((recalledTask && getTaskSpec(recalledTask).title) || recalledTaskId)
          : undefined;
        batch(()=>{
          storeSnapshot(root,next);
          if(visit===getNavigation() && activeRepo()===root && requirement()===rid)setStatus('');
        });
        if(recalled)applyRecalledDraft(key,recalled,recalledTaskTitle);
      }catch(e){
        void refresh(root);
        throw e;
      }
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  function deleteQueuedMessage(queueId:number):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    if(!root || !rid || !selected || readOnly() || isDisconnected())return Promise.resolve(false);
    if(!Number.isSafeInteger(queueId) || queueId<=0)return Promise.resolve(false);
    if(!(selected.queuedMessages??[]).some(item=>item.id===queueId))return Promise.resolve(false);
    const key=draftKey(),visit=getNavigation();
    return runAction({action:'delete-queued',root,id:rid,task:String(queueId)},async()=>{
      const prev=snapshots()[root];
      try{
        const {snapshot:next}=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string}>(
          root,
          {root,requirement:rid,action:'delete-queued',queueId,id:newId(),...snapshotCursor(prev,root)},
          prev
        );
        batch(()=>{
          storeSnapshot(root,next);
          if(visit===getNavigation() && activeRepo()===root && requirement()===rid)setStatus('');
        });
      }catch(e){
        void refresh(root);
        throw e;
      }
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  function runBoardAction(
    action:'wake-task',
    payload:Record<string,unknown>,
    opts?:{
      task?:string;
      onSuccess?:()=>void;
    }
  ):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    if(!root || !rid || !selected || readOnly() || isDisconnected())return Promise.resolve(false);
    const exec=selected.executionState??selected.state;
    if(exec==='merged' || exec==='applied')return Promise.resolve(false);
    const key=draftKey(),visit=getNavigation();
    return runAction({action,root,id:rid,...(opts?.task?{task:opts.task}:{})},async()=>{
      const prev=snapshots()[root];
      const cursor=snapshotCursor(prev,root);
      const {response,snapshot:next}=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string;task?:string;post?:BoardPost}>(
        root,
        {
          root,
          requirement:rid,
          action,
          ...payload,
          id:newId(),
          ...cursor
        },
        prev
      );
      const merged=mergeReturnedBoardPost(next,response.post);
      batch(()=>{
        storeSnapshot(root,merged,merged!==next);
        if(visit===getNavigation() && activeRepo()===root && requirement()===rid)setStatus('');
      });
      opts?.onSuccess?.();
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  function wakeTask(task:string,note?:string):Promise<boolean>{
    const taskRef=task.trim();
    const target=sessionTasksById().get(taskRef);
    if(!target || !deps.canRunTaskAction('wake-task',target))return Promise.resolve(false);
    const trimmedNote=note?.trim()||'';
    return runBoardAction(
      'wake-task',
      {task:taskRef,attempt:target.current_attempt,expectedRev:selectedRequirement()?.rev,...(trimmedNote?{note:trimmedNote}:{})},
      {task:taskRef,onSuccess:()=>notify('已唤醒任务','success')}
    );
  }

  function setReviewerEnabled(enabled:boolean){
    if(!requirement()){
      draftReviewers.set({...draftReviewers(),[activeRepo()]:enabled});
      return;
    }
    return setSessionOption('set-reviewer-enabled',{enabled});
  }
  function setReviewerConfig(config:AgentConfig|null){
    const normalized=normalizeAgentConfig(config);
    if(!requirement()){
      const root=activeRepo();
      if(!root)return Promise.resolve(false);
      const next={...draftReviewerConfigs()};
      if(normalized)next[root]=normalized;
      else delete next[root];
      draftReviewerConfigs.set(next);
      return Promise.resolve(true);
    }
    return setSessionOption('set-reviewer-config',{reviewerConfig:normalized});
  }
  function setSkipVerification(skip:boolean|{module?:boolean;full?:boolean}){
    const setting:{module?:boolean;full?:boolean}=typeof skip==='boolean'
      ? {module:skip,full:skip}
      : {
          ...(typeof skip.module==='boolean'?{module:skip.module}:{}),
          ...(typeof skip.full==='boolean'?{full:skip.full}:{})
        };
    if(setting.module===undefined && setting.full===undefined)return Promise.resolve(false);
    const scope=setting.module!==undefined && setting.full===undefined
      ? 'module'
      : setting.full!==undefined && setting.module===undefined
        ? 'full'
        : undefined;
    return setSessionOption('set-skip-verification',setting,scope);
  }
  function setConflictDeliveryPolicy(conflictDeliveryPolicy:ConflictDeliveryPolicy){
    if(readOnly() || isDisconnected())return Promise.resolve(false);
    return setSessionOption('set-conflict-delivery-policy',{conflictDeliveryPolicy});
  }
  function setSessionOption(
    action:'set-skip-verification'|'set-reviewer-enabled'|'set-reviewer-config'|'set-conflict-delivery-policy',
    setting:{module?:boolean;full?:boolean}|{enabled:boolean}|{reviewerConfig:AgentConfig|null}|{conflictDeliveryPolicy:ConflictDeliveryPolicy},
    task?:string
  ){
    const root=activeRepo(),rid=requirement();
    const selected=selectedRequirement();
    if(!root || !rid || !selected)return Promise.resolve(false);
    const exec=selected.executionState??selected.state;
    if(exec==='merged' || exec==='applied')return Promise.resolve(false);
    const key=draftKey(),visit=getNavigation();
    const sendExpectedRev=!!getFederation()?.optimisticLock?.();
    return runAction({action,root,id:rid,...(task?{task}:{})},async()=>{
      const prev=snapshots()[root];
      try{
        const {snapshot:next}=await requestCoordinatorSnapshot(root,{
          root,requirement:rid,action,...setting,
          ...(sendExpectedRev?{expectedRev:selected.rev}:{}),
          ...snapshotCursor(prev,root)
        },prev);
        batch(()=>{
          storeSnapshot(root,next);
          if(visit===getNavigation() && activeRepo()===root && requirement()===rid)setStatus('');
        });
      }catch(e){
        if('conflictDeliveryPolicy' in setting){
          await refresh(root);
          const current=snapshots()[root]?.requirements.find(row=>row.id===rid);
          if(current?.conflictDeliveryPolicy===setting.conflictDeliveryPolicy)return;
        }else if(optimisticConflictPattern.test(formatAccessError(e)))void refresh(root);
        throw e;
      }
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  async function manage(root:string,id:string,action:'rename'|'delete'){
    const confirmKey=root+'\0'+id;
    if(isClosed() || busy(root,id) || confirmingManage.has(confirmKey))return;
    const title=snapshots()[root]?.requirements.find(r=>r.id===id)?.goal || '';
    const rename=action==='rename';
    let description:string|undefined;
    if(!rename){
      const trimmed=title.trim();
      const chars=Array.from(trimmed);
      const shortTitle=chars.length>24?chars.slice(0,24).join('')+'…':trimmed;
      description=(shortTitle?'「'+shortTitle+'」\n':'')+'将停止任务并清理隔离工作区。删除后，会话记录和工作区内未提交的改动无法恢复。';
    }
    if(!deps.confirm)return;
    confirmingManage.add(confirmKey);
    let answer:Awaited<ReturnType<StoreConfirmFn>>;
    try{
      answer=await deps.confirm({
        title:rename?'重命名会话':'删除会话？',
        description,
        input:rename?{defaultValue:title}:undefined,
        actions:[{id:'cancel',label:'取消',role:'cancel'},{id:'ok',label:rename?'保存':'删除',role:rename?'default':'destructive'}]
      });
    }finally{
      confirmingManage.delete(confirmKey);
    }
    if(isClosed() || answer.action!=='ok')return;
    await runAction({action,root,id},async()=>{
      const prev=snapshots()[root];
      const expectedRev=prev?.requirements.find(r=>r.id===id)?.rev;
      try{
        const {snapshot:next}=await requestCoordinatorSnapshot(root,{
          root,requirement:id,action,text:answer.value,id:newId(),
          ...(expectedRev!==undefined?{expectedRev}:{}),
          ...snapshotCursor(prev,root)
        },prev);
        if(isClosed())return;
        storeSnapshot(root,next);
        if(!rename && root===activeRepo() && requirement()===id)await selectRequirement(root,next.requirements.at(-1)?.id || '');
      }catch(e){
        if(optimisticConflictPattern.test(formatAccessError(e)))void refresh(root);
        throw e;
      }
    });
  }
  function diff(task?:string,options?:DiffOptions){
    const body:{root:string;requirement:string;action:'diff';task?:string;file?:string;indexOnly?:boolean}={
      root:activeRepo(),requirement:requirement(),action:'diff',task
    };
    if(options?.file!==undefined)body.file=options.file;
    if(options?.indexOnly!==undefined)body.indexOnly=options.indexOnly;
    return request<DiffResponse>('/coordinator',body);
  }
  function reveal(worktree?:string){
    const root=workspacesRepo();
    if(mobile || isRemotePeer || !root)return;
    workspacesError.set('');
    return runAction({action:'reveal',root,id:worktree??''},async()=>{
      await request('/reveal',{root,worktree});
    },message=>{if(workspacesRepo()===root)workspacesError.set(message);});
  }
  function removeWorktree(root:string,worktree:string){
    workspacesError.set('');
    return runAction({action:'remove-worktree',root,id:worktree},async()=>{
      try{
        const prev=snapshots()[root];
        const {snapshot:next}=await requestCoordinatorSnapshot(root,{root,action:'remove-worktree',worktree,...snapshotCursor(prev,root)},prev);
        storeSnapshot(root,next);
        notify('已删除工作区','success');
      }catch(e){
        workspacesError.set(formatAccessError(e));
        throw e;
      }
    });
  }
  function pruneWorktrees(root:string){
    workspacesError.set('');
    return runAction({action:'prune-worktrees',root,id:''},async()=>{
      try{
        const prev=snapshots()[root];
        const {snapshot:next}=await requestCoordinatorSnapshot(root,{root,action:'prune-worktrees',...snapshotCursor(prev,root)},prev);
        storeSnapshot(root,next);
        notify('已清理闲置工作区','success');
      }catch(e){
        workspacesError.set(formatAccessError(e));
        void refresh(root);
        throw e;
      }
    });
  }

  function reclaimSession(root=activeRepo(),rid=requirement()){
    if(!root || !rid)return Promise.resolve(false);
    return runUnrestrictedAction({action:'handoff-reclaim',root,id:rid},async()=>{
      const res=await request<RepoSnapshotResponse|{snapshot?:RepoSnapshotResponse}>('/handoff/reclaim',{root,requirement:rid});
      const snapPayload=(res && typeof res==='object' && 'snapshot' in res && res.snapshot)?res.snapshot:res;
      if(snapPayload && typeof snapPayload==='object' && ('seq' in snapPayload || 'delta' in snapPayload || 'unchanged' in snapPayload)){
        const merged=ingestRepoSnapshot(root,snapPayload as RepoSnapshotResponse,snapshots()[root],true);
        if(merged)storeSnapshot(root,merged);
      }else{
        await refresh(root);
      }
      getFederation()?.onSessionTransferred?.();
      notify(isRemotePeer?'会话已迁回当前 PC':'会话已迁回本机','success');
    });
  }

  return {
    submitFindings,
    sendCoordinator,
    sendDiscussion,
    confirmDiscussion,
    planDiscussion,
    promoteQueuedMessage,
    recallQueuedMessage,
    deleteQueuedMessage,
    wakeTask,
    setReviewerEnabled,
    setReviewerConfig,
    setSkipVerification,
    setConflictDeliveryPolicy,
    manage,
    diff,
    reveal,
    removeWorktree,
    pruneWorktrees,
    reclaimSession
  };
}
