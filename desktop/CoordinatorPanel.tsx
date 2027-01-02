import {cardActionRow,CoordinatorAction,TaskActions} from './components/CoordinatorAction';
import {CoordinatorThinking} from './components/CoordinatorThinking';
import {sameAnalysisGroups} from './components/coordinatorThinkingModel';
import {TaskStatusHint,TaskWorkspaceBadge,createImageListPrefetcher,diffTaskId,formatTaskSleepSummary,requirementActivity,stageToneClass,stripShellWrapper,taskStage} from './components/inspectorShared';
import {CandidateCard,SkipVerificationBadge} from './components/CandidateCard';
import {createSessionSettingsState} from './components/SessionSettingsPopover';
import {Animated,batch,cleanup,computed,createAnimatedValue,effect,keyboardFrame,linkedSignal,List,localeSettings,platform,reduceMotion,safeArea,signal,Text,untracked,View,windowSize,type AnimatedValue,type CompositeAnimation,type ListRef,type Signal,type ViewRef} from 'nsh';
import {activityTitle,hasNonWorktreeWorkspace,isAgentOperation,taskWorkspace,type TaskSpec} from '../shared/tasks';
import {Button,type TextViewCodeBlock} from 'nsh/base';
import {mentionedSkillNames,selectSkills,skillCatalogTtlMs} from '../shared/skills';
import {
  Action,AgentStatus,AgentWelcome,AppInput,AppProgress,AppScroll,Collapsible,Glyph,IconButton,InlineAction,isMotionActive,isMotionLifecycleActive,PillButton,
  StatusDot,Toolbar,type AgentState,type ControlSize,
  captionClass,chatType,codeFont,color,controlMetrics,easeOutCurve,floatingBottomBackdropSurface,floatingBottomFadeTail,focusRingClass,formatDuration,formatMessageTime,hapticImpact,hapticNotify,headingClass,layoutSpace,mobileFloatingHeaderOffset,mobileMinimalCardSurface,motion,pressTransition,
  radius,scaledLineHeight,softShadow,space,spring,syncLayoutHeight,tabular,textScale,tooltip,typeClass,typeScale,type SemanticTone
} from '../shared/ui';
import {Message,promoteCodeBlockToCanvas} from './WorkbenchUI';
import {DiscussionModal,type DiscussionDetail} from './components/DiscussionModal';
import {isMessageImageAttachment,MEDIA_GRID_MAX_VISIBLE,MessageAttachments} from './components/MessageAttachments';
import {DiscussionSummary,discussionLabels,QuestionOptions} from './components/QuestionOptions';
import {RepoComposer,type ComposerDragOver} from './components/RepoComposer';
import type {OpenPreviewFn} from './components/AttachmentPreviewDialog';
import {fileUriToPath} from './store/pasteImage';
import {isLightweightSnapshot} from './store/repo/snapshotSync';
import {sameAnalysisSteps,sameTaskDelivery} from './store/repoSnapshot';
import {createThreadListSource,type ThreadListSource} from './store/threadListSource';
import {
  getMessageAttachments,getPlanTasks,getTaskSpec,hasCandidateConflict,hasDiscussionPlan,
  isRequirementActive,isTaskActive,isTaskComplete,isTaskSleeping,requirementStateLabel,reviewBlocksMerge,shouldShowCandidate,uncommittedChangesHint,
  type AnalysisGroup,type AnalysisStep,type CanvasSummary,type DiffSide,type DiscussionRound,type RepoMessage,type RepoMessageAttachment,type RepoSnapshot,type RepoStore,type Requirement,type TaskRow
} from './store/repoStore';

export {reqStateLabels as labels} from './store/repoStore';

const EMPTY_CANVASES:CanvasSummary[]=[];

export function resolveMessageCanvases(
  messages:readonly RepoMessage[],
  canvases:readonly CanvasSummary[]
):ReadonlyMap<number,CanvasSummary[]>{
  const map=new Map<number,CanvasSummary[]>();
  if(!messages.length || !canvases.length)return map;
  const active=canvases.filter(c=>!c.archived);
  if(!active.length)return map;

  const validMsgIds=new Set<number>();
  const assistantEntries:Array<{id:number;createdAt:number|null;prevUserAt:number|null}>=[];
  let lastUserAt:number|null=null;
  for(const msg of messages){
    const ts=typeof msg.createdAt==='number' && Number.isFinite(msg.createdAt) && msg.createdAt>0
      ? msg.createdAt
      : null;
    if(msg.role==='user'){
      if(ts!==null)lastUserAt=ts;
    }
    if(msg.id==null)continue;
    validMsgIds.add(msg.id);
    if(msg.role!=='user'){
      assistantEntries.push({id:msg.id,createdAt:ts,prevUserAt:lastUserAt});
    }
  }

  const push=(msgId:number,canvas:CanvasSummary)=>{
    const list=map.get(msgId);
    if(list){
      if(!list.some(item=>item.id===canvas.id))list.push(canvas);
    }else{
      map.set(msgId,[canvas]);
    }
  };

  const latestAssistantId=assistantEntries.at(-1)?.id;
  for(const canvas of active){
    if(canvas.sourceMessageId!=null){
      if(validMsgIds.has(canvas.sourceMessageId)){
        push(canvas.sourceMessageId,canvas);
      }
      continue;
    }
    if(latestAssistantId==null)continue;
    const anchorAt=typeof canvas.createdAt==='number' && Number.isFinite(canvas.createdAt) && canvas.createdAt>0
      ? canvas.createdAt
      : (typeof canvas.updatedAt==='number' && Number.isFinite(canvas.updatedAt) && canvas.updatedAt>0
        ? canvas.updatedAt
        : null);
    let matchedId:number|undefined;
    if(anchorAt!==null){
      for(const entry of assistantEntries){
        if(entry.createdAt===null)continue;
        if(entry.createdAt>=anchorAt-1500
          && (entry.prevUserAt===null || entry.prevUserAt<=anchorAt+1500)){
          matchedId=entry.id;
          break;
        }
      }
      if(matchedId===undefined){
        for(let i=assistantEntries.length-1;i>=0;i--){
          const entry=assistantEntries[i];
          if(entry.createdAt!==null && entry.createdAt<=anchorAt){
            matchedId=entry.id;
            break;
          }
        }
      }
    }
    push(matchedId??latestAssistantId,canvas);
  }
  return map;
}

type MessagePart='message'|'confirm';
export type ThreadRow=
  | {kind:MessagePart;key:string;message:RepoMessage;current:boolean;latestAssistant:boolean}
  | {kind:'planItem'|'planDetail';key:string;plan:TaskSpec;index:number;open:boolean}
  | {kind:'empty'|'live'|'stream'|'question'|'plan'|'planActions'|'error'|'candidate';key:string};
type MessageRow=Extract<ThreadRow,{message:RepoMessage}>;
type PlanRow=Extract<ThreadRow,{plan:TaskSpec}>;

function sameAttachments(a:RepoMessageAttachment[]|undefined,b:RepoMessageAttachment[]|undefined):boolean{
  if(a===b)return true;
  if(!a || !b || a.length!==b.length)return false;
  for(let i=0;i<a.length;i++){
    const x=a[i],y=b[i];
    if(x!==y && (x.name!==y.name || x.path!==y.path || x.mime!==y.mime || x.bytes!==y.bytes))return false;
  }
  return true;
}

function sameDiscussion(a:DiscussionRound|null|undefined,b:DiscussionRound|null|undefined):boolean{
  if(a===b)return true;
  if(!a || !b)return false;
  if(a.status!==b.status || a.summary!==b.summary || a.question!==b.question || Boolean(a.started)!==Boolean(b.started))return false;
  const x=a.confirmedItems,y=b.confirmedItems;
  if(x===y)return true;
  if(!x || !y || x.length!==y.length)return false;
  for(let i=0;i<x.length;i++){
    if(x[i]!==y[i])return false;
  }
  return true;
}

function sameTaskRow(a:TaskRow,b:TaskRow):boolean{
  if(a===b)return true;
  if(a.id!==b.id || a.requirement!==b.requirement || a.plan_key!==b.plan_key || a.definition!==b.definition
    || a.enabled!==b.enabled || a.ordinal!==b.ordinal || a.state!==b.state || a.stage!==b.stage
    || a.current_attempt!==b.current_attempt || a.artifact!==b.artifact || a.dir!==b.dir || a.error!==b.error)return false;
  const sx=a.spec,sy=b.spec;
  if(sx!==sy && (!sx || !sy || sx.key!==sy.key || sx.title!==sy.title || sx.delivery!==sy.delivery || sx.workspace!==sy.workspace))return false;
  const vx=a.view,vy=b.view;
  if(vx!==vy && (
    !vx || !vy || vx.summary!==vy.summary || vx.durationSum!==vy.durationSum
    || vx.startedAt!==vy.startedAt || vx.endedAt!==vy.endedAt
    || vx.unreadMentions!==vy.unreadMentions
    || (vx.sleep?.reason??'')!==(vy.sleep?.reason??'')
    || (vx.sleep?.sincePostId??0)!==(vy.sleep?.sincePostId??0)
    || (vx.sleep?.waitFor.join('\0')??'')!==(vy.sleep?.waitFor.join('\0')??'')
  ))return false;
  return true;
}

export function sameThreadRow(a:ThreadRow,b:ThreadRow):boolean{
  if(a===b)return true;
  if(!a || !b || a.key!==b.key || a.kind!==b.kind)return false;
  if('message' in a && 'message' in b){
    if(a.latestAssistant!==b.latestAssistant || a.current!==b.current)return false;
    const x=a.message,y=b.message;
    return x===y || (x.id===y.id && x.content===y.content && x.role===y.role && x.authorName===y.authorName && x.attachments===y.attachments &&
      x.createdAt===y.createdAt && x.analysisState===y.analysisState && x.analysisDurationMs===y.analysisDurationMs &&
      Boolean(x.interrupted)===Boolean(y.interrupted) &&
      sameAnalysisSteps(x.analysisSteps,y.analysisSteps) &&
      sameAnalysisGroups(x.analysisGroups,y.analysisGroups) &&
      sameTaskDelivery(x,y) &&
      sameAttachments(x.parsedAttachments,y.parsedAttachments) && sameDiscussion(x.discussion,y.discussion));
  }
  if('plan' in a && 'plan' in b)return a.index===b.index && a.open===b.open && a.plan.title===b.plan.title && a.plan.delivery===b.plan.delivery && a.plan.workspace===b.plan.workspace;
  return true;
}

const isMessageSending=(msg:RepoMessage)=>msg.role==='user' && (msg.id==null || msg.analysisState==='queued');

function analysisExcerpt(text:string){
  const clean=text.replace(/\s+/g,' ').trim();
  const end=clean.search(/[。！？!?]|\.(?= )/);
  const line=end<0?clean:clean.slice(0,end+1);
  if(line.length<=80)return line;
  const chars=Array.from(line);
  return chars.length>80?chars.slice(0,77).join('').trimEnd()+'...':line;
}

const deliveryLabels={
  coordinatorReceived:'协调员已收到',
  agentReceived:'执行中的 agent 已收到',
  queuedForNextRun:'待下轮执行时使用'
};

function correctionLabel(message:RepoMessage,task:TaskRow|undefined){
  const {result,retryCount,missedAttempts}=message.correction!;
  const prefix='修正 #'+message.id+' ';
  if(result)return prefix+(result.status==='applied'?'已处理':'已回报 ('+result.status+')');
  const received=message.deliveryStatus==='agentReceived';
  if(missedAttempts.length>retryCount){
    if(received)return prefix+'已重新送达，待回报';
    const resumed=task?.state==='running' || task?.state==='waiting';
    return prefix+'自动续跑后仍漏报处理结果'+(resumed?'，待重新送达':'，任务已暂停');
  }
  const retry=retryCount?'首次漏报，自动续跑 '+retryCount+' 次，':'';
  return prefix+retry+(received?'已送达，待回报':'待送达');
}

const discussionPlanBlockedStates=new Set([
  'running','building','delivering','delivery_interrupted','integration_conflict',
  'deleting','handing_off','handed_off'
]);

function isDiscussionPlanBlocked(state:string|undefined):boolean{
  return !!state && discussionPlanBlockedStates.has(state);
}

function canPlanConfirmedDiscussion(
  message:RepoMessage,
  round:DiscussionRound,
  current:boolean,
  req:Requirement|undefined,
  execution:string|undefined
):boolean{
  return current
    && round.status==='confirmed'
    && !req?.plan
    && req?.state!=='planning'
    && !isDiscussionPlanBlocked(execution)
    && !round.started
    && !(message.role==='user' && message.content==='确认摘要并按计划开始开发');
}

function DiscussionActions(p:{repo:RepoStore;message:RepoMessage;start:boolean;compact:boolean}){
  const r=p.repo;
  const disabled=()=>r.busy() || r.selectedRequirement()?.state==='planning';
  const status=()=>p.message.discussion?.status;
  const planBlocked=()=>isDiscussionPlanBlocked(r.selectedRequirement()?.executionState??r.selectedRequirement()?.state);
  return <Each of={p.message.id!=null?[p.message.id]:[]}>{item=>{
    const messageId=item();
    return <Toolbar axis="horizontal" accessibilityLabel="讨论摘要操作" class={cardActionRow}>
      <If when={p.start} else={
        <If when={status()==='confirmed'} else={
          <>
            <Action size={r.mobile?'md':'sm'} variant="primary" centered touch={r.mobile}
              label="确认摘要"
              disabled={disabled()} busy={r.actionBusy('confirm-discussion')}
              busyLabel="正在确认摘要" onPress={()=>void r.confirmDiscussion(messageId,false)}/>
            <If when={!planBlocked()}>
              <Action size={r.mobile?'md':'sm'} variant="secondary" centered touch={r.mobile}
                label="确认并生成计划"
                disabled={disabled()} busy={r.actionBusy('plan-discussion')}
                busyLabel="正在生成计划" onPress={()=>void r.planDiscussion(messageId)}/>
            </If>
            <Action size={r.mobile?'md':'sm'} variant="ghost" centered touch={r.mobile} label="提出修改"
              hint="填写修改意见" disabled={disabled()} onPress={r.focusComposer}/>
          </>
        }>
          <Action size="md" shape="card" variant="primary" centered touch={r.mobile} fullWidth={p.compact}
            label="生成执行计划"
            disabled={disabled()} busy={r.actionBusy('plan-discussion')}
            busyLabel="正在生成计划" onPress={()=>void r.planDiscussion(messageId)}/>
          <Action size="md" variant="ghost" centered touch={r.mobile} fullWidth={p.compact} label="继续讨论"
            hint="补充说明" disabled={disabled()} onPress={r.focusComposer}/>
        </If>
      }>
        <Action size="md" shape="card" variant="primary" centered touch={r.mobile} fullWidth={p.compact}
          label={status()==='confirmed'?'按计划开始开发':'确认摘要并开始开发'}
          disabled={disabled()} busy={r.actionBusy('start')}
          busyLabel="正在启动开发" onPress={()=>void r.confirmDiscussion(messageId,true)}/>
        <Action size="md" variant="ghost" centered touch={r.mobile} fullWidth={p.compact} label="提出修改"
          hint="填写修改意见" disabled={disabled()} onPress={r.focusComposer}/>
      </If>
    </Toolbar>;
  }}</Each>;
}

function SkipVerificationAndMerge(p:{repo:RepoStore;candidate?:string|null;label:string;size?:ControlSize;fullWidth?:boolean;disabled?:boolean;touch?:boolean}){
  // Key the button by SHA so an old press handler keeps its displayed candidate.
  return <Each of={p.candidate?[p.candidate]:[]}>{item=>{
    const candidate=item();
    return <Action shape="card" variant="secondary" size={p.size??'md'} fullWidth={p.fullWidth} centered touch={p.touch} label={p.label} busy={p.repo.actionBusy('skip-test-and-merge')} busyLabel="正在合并到分支" disabled={p.repo.busy() || p.disabled}
      onPress={()=>void p.repo.sendCoordinator('skip-test-and-merge','',undefined,undefined,candidate)}/>;
  }}</Each>;
}

export function requirementStateTone(state:string|undefined):SemanticTone{
  if(!state)return 'muted';
  if(state==='artifact_ready' || state==='completed')return 'success';
  if(['failed','inspect','integration_conflict','delivery_interrupted'].includes(state))return 'danger';
  if(['ready','paused'].includes(state))return 'warning';
  if(isRequirementActive(state) || ['delivering','deleting','queued','waiting','handing_off'].includes(state))return 'primary';
  return 'muted';
}

export function requirementStatusLabel(req:Requirement|null|undefined,currentDiscussion:DiscussionRound|null|undefined):string{
  if(req?.state==='draft' && currentDiscussion)return discussionLabels[currentDiscussion.status];
  if(req?.state==='waiting' || req?.state==='queued')return '排队中';
  return requirementStateLabel(req);
}

export function taskRowButtonClass(mobile:boolean,compact:boolean):string{
  const layout=compact?'flex-col justify-center':'flex-row items-center gap-3';
  const hover=mobile?'':' hover:bg-muted/50';
  return `flex-1 ${layout} rounded-lg active:bg-accent/60 ${focusRingClass}${hover}`;
}

function summarizeCoordinatorError(raw:string):{title:string;detail:string}{
  const clean=raw.trim();
  if(/already has an active writer|thread-store conflict/i.test(clean)){
    return {title:'协调员正忙，请稍后重发',detail:clean};
  }
  const lines=clean.split(/\r?\n/).map(s=>s.trim()).filter(Boolean);
  if(/^候选合并(?:失败|冲突)/.test(clean)){
    const first=lines[0]??clean;
    return {title:first.length>110?first.slice(0,108)+'…':first,detail:lines.length>1?clean:''};
  }
  const last=lines.at(-1)??clean;
  if(lines.length===1 && last.length<=110)return {title:last.replace(/^Error:\s*/,''),detail:''};
  const brief=last.replace(/^Error:\s*/,'');
  return {title:brief.length>110?brief.slice(0,108)+'…':brief,detail:clean};
}

type FileDragModifiers={shift?:boolean;alt?:boolean};

function wantsPathInsert(modifiers?:FileDragModifiers):boolean{
  return Boolean(modifiers?.shift || modifiers?.alt);
}

function formatDroppedPath(path:string):string{
  return path.includes('`')?`\`\` ${path} \`\``:`\`${path}\``;
}

function insertDroppedPaths(r:RepoStore,paths:readonly string[]){
  const unique=[...new Set(paths.map(p=>p.trim()).filter(Boolean))];
  if(!unique.length)return;
  const formatted=unique.map(formatDroppedPath).join(unique.length>1?'\n':' ');
  const prev=r.draftValue();
  const sep=!prev?'':/\s$/.test(prev)?'':unique.length>1?'\n':' ';
  r.setDraftValue(prev+sep+formatted,true);
  r.focusComposer();
}

export function createComposerDrop(r:RepoStore){
  const dragOver=signal<ComposerDragOver>(null);
  const leave=()=>dragOver.set(null);
  return {
    dragOver,
    files:{
      onFileDragEnter:()=>dragOver.set('file'),
      onFileDragOver:(e:{modifiers?:FileDragModifiers})=>{
        const next:ComposerDragOver=wantsPathInsert(e?.modifiers)?'file-path':'file';
        if(untracked(dragOver)!==next)dragOver.set(next);
      },
      onFileDragLeave:leave,
      onFileDrop:(e:{uris:string[];modifiers?:FileDragModifiers})=>{
        leave();
        const paths=e.uris.map(fileUriToPath).filter(Boolean);
        if(!paths.length)return;
        if(wantsPathInsert(e?.modifiers)){
          insertDroppedPaths(r,paths);
          return;
        }
        r.attachPaths(paths);
      }
    },
    refs:{
      canDrop:(value:unknown)=>!!r.codeRefDrop(value),
      onDragEnter:()=>dragOver.set('code'),
      onDragLeave:leave,
      onDrop:(e:{value:unknown})=>{
        leave();
        r.codeRefDrop(e.value)?.();
      }
    }
  };
}

export function CoordinatorPanel(p:{repo:RepoStore;compact:()=>boolean;gutter:()=>number;topOverlayOffset?:()=>number;
  autoFocusBlocked?:()=>boolean;scrollValue?:AnimatedValue;
  mobileAgentSheetOpen?:Signal<boolean>;
  mobileOptionsSheetOpen?:Signal<boolean>;
  onPreview:OpenPreviewFn}){
  const r=p.repo;
  const drop=createComposerDrop(r);
  const showErrorDetail=linkedSignal(()=>{void r.draftKey();return false;});
  const expandedSkills=linkedSignal<Record<string,string>>(()=>{void r.draftKey();return {};});
  const expandedThinking=linkedSignal<Map<string,Set<string>>>(()=>{void r.draftKey();return new Map();});
  const viewedDiscussion=linkedSignal<DiscussionDetail|null>(()=>{void r.draftKey();return null;});
  const enteringMessages=new Set<RepoMessage>();
  const atEnd=linkedSignal(()=>{void r.draftKey();return true;});
  const bottomThreshold=32;
  let jumpToEnd:(()=>void)|undefined;
  let lastReqKey='',lastMessageCount=0;
  let lastMessageId:number|undefined;
  let lastUnread=0;

  const snap=()=>r.snapshot();
  const rid=()=>r.requirement();
  const req=()=>r.selectedRequirement();
  const emptyTitle=()=>'有什么可以帮你';
  const boardTitle='执行任务';
  const messages=r.messages;
  const canvasesByMessage=computed<ReadonlyMap<number,CanvasSummary[]>>(()=>resolveMessageCanvases(messages(),r.canvases()));
  const activeCanvasId=computed(()=>{
    const item=r.activeInspector();
    return item?.kind==='canvas'?(item.canvasId??''):'';
  });
  const canPreviewCodeBlock=computed(()=>!!rid() && !r.readOnly() && !r.disconnected());
  const corrections=computed(()=>messages().filter(m=>m.correction && m.targetTaskId));
  let awaitingHydration=true;
  const lastMessage=computed(()=>messages().at(-1));
  const currentDiscussion=computed(()=>lastMessage()?.discussion);
  const discussionPlan=computed(()=>hasDiscussionPlan(req()));
  const work=r.enabledSessionTasks;
  const unread=linkedSignal<number>(()=>{
    const key=r.draftKey(),list=messages(),count=list.length;
    if(key!==lastReqKey){
      lastReqKey=key;
      enteringMessages.clear();
      awaitingHydration=count===0;
      lastMessageCount=count;
      lastMessageId=list.at(-1)?.id;
      lastUnread=0;
      return 0;
    }
    if(count>lastMessageCount){
      let start=lastMessageCount;
      if(lastMessageId!==undefined && list[start-1]?.id!==lastMessageId){
        const previous=list.findLastIndex(message=>message.id===lastMessageId);
        if(previous>=0)start=previous+1;
      }
      if(!awaitingHydration && start<count){
        if(untracked(atEnd)){
          enteringMessages.clear();
          for(const message of list.slice(start)){
            if(!r.wasStreamedMessage(message))enteringMessages.add(message);
          }
        }else{
          lastUnread+=count-start;
        }
      }
      awaitingHydration=false;
    }
    lastMessageCount=count;
    lastMessageId=list.at(-1)?.id;
    return lastUnread;
  });
  const picked=signal({key:'',options:[] as number[]});
  const {activeQuestion,questionKey}=r;
  effect(()=>{
    if(!activeQuestion() && untracked(picked).options.length){
      picked.set({key:'',options:[]});
    }
  });
  const selected=()=>activeQuestion() && picked().key===questionKey()?picked().options:[];
  const selectedOptions=()=>{
    const opts=activeQuestion()?.options;
    if(!opts)return [] as {index:number;label:string}[];
    return selected().filter(i=>i>=0 && i<opts.length).map(index=>({index,label:opts[index]}));
  };
  const removeOption=(index:number)=>{
    const next=selected().filter(v=>v!==index);
    picked.set(next.length?{key:questionKey(),options:next}:{key:'',options:[]});
  };
  const commandKey=()=>JSON.stringify([rid(),req()?.question?.mergeCandidate,req()?.rev]);
  const commandDraft=signal({key:'',text:''});
  const testCommand=()=>commandDraft().key===commandKey()?commandDraft().text:'';
  const {execution,isDelivered,skipModuleVerification,skipFullVerification}=createSessionSettingsState(r);
  let milestoneSeq=0,lastMountedMilestone='';
  const deliveredCheckScale=createAnimatedValue(1);
  const readyCandidates=new Set<string>();
  type MilestoneEvent={session:string;candidate:string;ready:boolean;delivered:boolean;reduced:boolean;scan:string};
  const milestoneEvent=computed<MilestoneEvent|null>((prev:MilestoneEvent|null|undefined)=>{
    const current=req(),snapshot=snap();
    if(!current || !snapshot || snapshot.cached || isLightweightSnapshot(snapshot))return null;
    const session=r.draftKey(),candidate=current.candidate??'';
    const ready=!!candidate && execution()==='artifact_ready';
    const delivered=isDelivered(),reduced=reduceMotion();
    const sameSession=prev?.session===session;
    if(sameSession && prev.candidate===candidate && prev.ready===ready
      && prev.delivered===delivered && prev.reduced===reduced)return prev;

    // A recheck keeps the SHA but starts a new candidate run.
    const key=session+'\0'+candidate;
    const becameReady=ready && !readyCandidates.has(key) && !current.error && !hasCandidateConflict(current);
    if(ready || delivered)readyCandidates.add(key);
    const becameDelivered=delivered && !prev?.delivered;
    const scan=sameSession && (becameReady || becameDelivered)?'ms-'+(++milestoneSeq):'';
    return {session,candidate,ready,delivered,reduced,scan};
  });
  const milestoneScan=()=>milestoneEvent()?.scan??'';
  let animDisposed=false;
  cleanup(()=>{animDisposed=true;});
  let deliveredScaleDirty=false;
  effect(()=>{
    const ev=milestoneEvent();
    if(ev?.scan)hapticNotify('success');
    if(!ev?.scan || !ev.delivered || ev.reduced){
      if(deliveredScaleDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || animDisposed)return;
          deliveredScaleDirty=false;
          deliveredCheckScale.set(1);
        });
        return ()=>{active=false;};
      }
      return;
    }
    let active=true;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || animDisposed)return;
      deliveredScaleDirty=true;
      deliveredCheckScale.set(0.7);
      anim=Animated.spring(deliveredCheckScale,{toValue:1,...spring.tactile});
      void anim.start();
    });
    return ()=>{active=false;anim?.stop();};
  });
  const showScrollPill=()=>!atEnd();
  const pillOpacity=createAnimatedValue(0);
  const pillLift=createAnimatedValue(12);
  const pillScale=createAnimatedValue(1);
  let lastPillKey=untracked(()=>r.draftKey());
  effect(()=>{
    const key=r.draftKey();
    const visible=showScrollPill();
    if(key!==lastPillKey){
      lastPillKey=key;
      if(visible){
        let active=true;
        queueMicrotask(()=>{
          if(active && !animDisposed){pillOpacity.set(1);pillLift.set(0);pillScale.set(1);}
        });
        return ()=>{active=false;};
      }
      return;
    }
    if(!visible)return;
    if(reduceMotion()){
      let active=true;
      queueMicrotask(()=>{
        if(active && !animDisposed){pillOpacity.set(1);pillLift.set(0);pillScale.set(1);}
      });
      return ()=>{active=false;};
    }
    let active=true;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || animDisposed)return;
      pillOpacity.set(0);pillLift.set(12);pillScale.set(0.92);
      anim=Animated.parallel([
        Animated.timing(pillOpacity,{toValue:1,duration:150,easing:'easeOut'}),
        Animated.spring(pillLift,{toValue:0,...spring.snappy}),
        Animated.spring(pillScale,{toValue:1,...spring.snappy})
      ]);
      void anim.start();
    });
    return ()=>{active=false;anim?.stop();};
  });
  const questionOpacity=createAnimatedValue(1);
  const questionLift=createAnimatedValue(0);
  const questionScale=createAnimatedValue(1);
  let lastQuestionSession=untracked(()=>r.draftKey());
  let lastAnimatedQuestion=untracked(()=>activeQuestion()?questionKey():'');
  let questionAnimDirty=false;
  effect(()=>{
    const session=r.draftKey();
    const q=activeQuestion();
    const key=q?questionKey():'';
    if(session!==lastQuestionSession){
      lastQuestionSession=session;
      lastAnimatedQuestion=key;
      if(questionAnimDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || animDisposed)return;
          questionAnimDirty=false;
          questionOpacity.set(1);questionLift.set(0);questionScale.set(1);
        });
        return ()=>{active=false;};
      }
      return;
    }
    if(!key){lastAnimatedQuestion='';return;}
    if(key===lastAnimatedQuestion)return;
    lastAnimatedQuestion=key;
    if(reduceMotion()){
      if(questionAnimDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || animDisposed)return;
          questionAnimDirty=false;
          questionOpacity.set(1);questionLift.set(0);questionScale.set(1);
        });
        return ()=>{active=false;};
      }
      return;
    }
    let active=true;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || animDisposed)return;
      questionAnimDirty=true;
      questionOpacity.set(0);questionLift.set(10);questionScale.set(0.98);
      anim=Animated.parallel([
        Animated.timing(questionOpacity,{toValue:1,duration:160,easing:'easeOut'}),
        Animated.spring(questionLift,{toValue:0,...spring.fluid}),
        Animated.spring(questionScale,{toValue:1,...spring.fluid})
      ]);
      void anim.start();
    });
    return ()=>{active=false;anim?.stop();};
  });
  const showLiveStatus=computed(()=>(req()?.state==='planning' || !!req()?.interrupting || r.interrupting()) && !r.discussing());
  const activeLiveStream=r.liveStream;
  const showLiveStream=computed(()=>{
    const entry=activeLiveStream();
    return !!entry && entry.text.trim().length>0 && !r.discussing();
  });
  let lastUnreadCount=untracked(unread);
  effect(()=>{
    const count=unread();
    const grew=count>lastUnreadCount && count>0;
    lastUnreadCount=count;
    if(!grew || reduceMotion())return;
    let active=true;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || animDisposed)return;
      anim=Animated.sequence([
        Animated.timing(pillScale,{toValue:1.06,duration:90,easing:'easeOut'}),
        Animated.spring(pillScale,{toValue:1,...spring.tactile})
      ]);
      void anim.start();
    });
    return ()=>{active=false;anim?.stop();};
  });
  const planned=computed(()=>getPlanTasks(req()));
  const planHasMixedWorkspace=computed(()=>hasNonWorktreeWorkspace(planned()));
  const tasksHaveMixedWorkspace=computed(()=>work().some(t=>taskWorkspace(getTaskSpec(t).workspace)!=='worktree'));
  const doneCount=computed(()=>work().filter(t=>isTaskComplete(t.state)).length);
  const runningCount=computed(()=>work().filter(t=>t.state==='running').length);
  const waitingCount=computed(()=>work().filter(t=>t.state==='waiting').length);
  const sleepingCount=computed(()=>work().filter(t=>isTaskSleeping(t.state)).length);
  const stoppedCount=computed(()=>work().filter(t=>t.state==='stopped').length);
  const boardComplete=computed(()=>work().length>0 && doneCount()===work().length);
  const boardState=computed<AgentState|undefined>(()=>{
    if(execution()==='building' || execution()==='delivering')return 'merge';
    if(runningCount()>1)return 'parallel';
    if(runningCount())return 'dispatch';
    if(waitingCount() || sleepingCount())return 'waiting';
    if(boardComplete())return 'complete';
    if(work().some(t=>['failed','inspect','resume_failed'].includes(t.state)))return 'error';
  });
  const boardCount=()=>doneCount()+'/'+work().length;
  const boardSummary=()=>{
    if(boardComplete())return boardCount()+' 全部完成';
    const count=boardCount()+(narrowTaskRow()?'':' 已完成');
    if(runningCount() || sleepingCount())return count
      +(runningCount()?' · '+runningCount()+' 项执行中':'')
      +(sleepingCount()?' · '+sleepingCount()+' 项休眠':'');
    if(waitingCount())return count+' · '+waitingCount()+' 项等待中';
    if(stoppedCount())return count+' · '+stoppedCount()+' 项已停止';
    return count;
  };
  const boardProgress=()=>Math.round(doneCount()*100/Math.max(1,work().length));
  const boardPhase=computed(()=>!work().length?'empty':boardComplete()?'complete':
    execution()==='running' || runningCount()>0?'running':'idle');
  const boardChoices=new Map<string,{phase:string;open:boolean}>();
  const boardOpen=linkedSignal(()=>{
    const key=r.draftKey(),phase=boardPhase(),choice=boardChoices.get(key);
    if(choice && (choice.phase===phase || (choice.phase==='running' && phase==='idle'))){
      choice.phase=phase;
      return choice.open;
    }
    boardChoices.delete(key);
    return phase!=='complete' && phase!=='empty';
  });
  const viewedTask=computed(()=>{
    const item=r.activeInspector();
    return item?.kind==='diff'?diffTaskId(r):item?.task;
  });
  const isEmpty=()=>!req() && !messages().length;
  const isDesktopEmpty=()=>!r.mobile && !p.compact() && isEmpty();
  const isMobileEmpty=()=>r.mobile && isEmpty();
  const newRequirementEntry=computed(()=>{
    const current=r.repo();
    if(!current || r.requirement())return '';
    return current.root+'\0'+r.newRequirementSeq();
  });
  let lastNewRequirementEntry='';
  let nextAutoFocusId=0;
  let activeAutoFocusId=0;
  const autoFocusRequest=linkedSignal<number>(()=>{
    const entry=newRequirementEntry();
    const blocked=!!p.autoFocusBlocked?.();
    if(!entry){
      lastNewRequirementEntry='';
      activeAutoFocusId=0;
      return 0;
    }
    if(entry!==lastNewRequirementEntry){
      lastNewRequirementEntry=entry;
      activeAutoFocusId=blocked?0:++nextAutoFocusId;
      return activeAutoFocusId;
    }
    if(blocked)activeAutoFocusId=0;
    return activeAutoFocusId;
  });
  const handleAutoFocusHandled=(id:number)=>{
    if(activeAutoFocusId===id){
      activeAutoFocusId=0;
      autoFocusRequest.set(0);
    }
  };
  const mergeQuestionHint=computed(()=>uncommittedChangesHint(r.repo()));
  const mergeQuestionDisabled=()=>req()?.state==='planning' || reviewBlocksMerge(req()) || !!mergeQuestionHint();
  const openCandidateDiff=(file?:string,line?:number,side?:DiffSide)=>p.compact()
    ? r.openInspector({kind:'diff',...(file?{file}:{}),...(line!==undefined?{line}:{}),...(side!==undefined?{side}:{})})
    : r.openWideDiff(file,undefined,line!==undefined || side!==undefined?{line,side}:undefined);
  const showCandidate=computed(()=>shouldShowCandidate(req(),work()));

  function setAtEnd(value:boolean){
    if(untracked(atEnd)===value)return;
    atEnd.set(value);
    if(value){lastUnread=0;unread.set(0);}
    else enteringMessages.clear();
  }
  function scrollToBottom(){
    if(untracked(atEnd))return;
    setAtEnd(true);
    jumpToEnd?.();
  }
  function handleSending(){
    r.messageSearch.set([]);
    awaitingHydration=false;
    scrollToBottom();
  }
  const planText=computed(()=>req()?.plan);
  const expandedPlan=linkedSignal<Set<string>>(()=>{
    void r.draftKey();
    void planText();
    return new Set();
  });
  function togglePlanTask(key:string){
    const next=new Set(expandedPlan());
    if(!next.delete(key))next.add(key);
    expandedPlan.set(next);
  }

  const timeZone=computed(()=>localeSettings().timeZone);
  const analysisStartedAt=computed(()=>{
    const started=req()?.analysisStartedAt;
    return typeof started==='number' && Number.isFinite(started) && started>0?started:null;
  });
  const hasLiveTimer=computed(()=>
    (showLiveStatus() && analysisStartedAt()!=null)
    || execution()==='building'
    || execution()==='delivering'
    || req()?.candidateReview?.status==='running'
    || r.enabledSessionTasks().some(t=>t.state==='running')
  );
  const liveTimerActive=computed(()=>hasLiveTimer() && isMotionLifecycleActive() && isMotionActive());
  const now=linkedSignal(()=>{
    void liveTimerActive();
    return Date.now();
  });
  effect(()=>{
    if(!liveTimerActive())return;
    const id=setInterval(()=>now.set(Date.now()),1000);
    return ()=>clearInterval(id);
  });

  const taskTimings=computed(()=>{
    const needFallback=work().filter(t=>t.view===undefined);
    const out=new Map<string,{sum:number;start:number;end:number}>();
    if(!needFallback.length)return out;
    const timeline=snap()?.timeline??[];
    const byTask=new Map<string,typeof timeline>();
    for(const row of timeline){
      if(!row.task || row.requirement!==rid())continue;
      const list=byTask.get(row.task);
      if(list)list.push(row);else byTask.set(row.task,[row]);
    }
    for(const task of needFallback){
      const all=byTask.get(task.id);
      if(!all?.length)continue;
      const filtered=task.current_attempt?all.filter(e=>e.attempt===task.current_attempt):all;
      const list=filtered.length?filtered:all;
      let sum=0;
      for(const row of list)sum+=row.event.duration??0;
      out.set(task.id,{sum,start:list[0].at,end:list[list.length-1].at});
    }
    return out;
  });

  const taskDuration=(task:TaskRow)=>{
    const view=task.view;
    if(view!==undefined){
      if(task.state==='running')return view.startedAt>0?Math.max(view.durationSum,now()-view.startedAt):view.durationSum;
      return view.endedAt>view.startedAt?Math.max(view.durationSum,view.endedAt-view.startedAt):view.durationSum;
    }
    const info=taskTimings().get(task.id);
    if(!info)return 0;
    if(task.state==='running')return info.start>0?Math.max(info.sum,now()-info.start):info.sum;
    return info.end>info.start?Math.max(info.sum,info.end-info.start):info.sum;
  };
  const analysisAttempt=computed(()=>req()?.analysis);
  const liveAttempts=computed(()=>showLiveStatus()?[analysisAttempt()??String(analysisStartedAt())]:[]);
  effect(()=>{
    void liveAttempts();
    if(untracked(expandedThinking).has('live')){
      queueMicrotask(()=>{
        const current=untracked(expandedThinking);
        if(current.has('live')){
          const next=new Map(current);
          next.delete('live');
          expandedThinking.set(next);
        }
      });
    }
  });
  const timeline=computed(()=>snap()?.timeline);
  const analysisEvents=computed<RepoSnapshot['timeline']>(()=>{
    const aid=analysisAttempt(),id=rid();
    if(!aid)return [];
    return timeline()?.filter(row=>{
      if(row.requirement!==id || row.task || row.attempt!==aid)return false;
      const kind=row.event.kind;
      return kind!=='final_answer' && (isAgentOperation(kind) || !!activityTitle(kind) || kind==='reasoning' || kind==='stage');
    })??[];
  },{equals:(a,b)=>a===b || (!!a && a.length===b.length && a.every((row,i)=>row===b[i]))});
  const fallbackSteps=computed(()=>{
    const out:AnalysisStep[]=[];
    const byOp=new Map<string,number>();
    for(const row of analysisEvents()){
      const ev=row.event;
      const index=ev.op?byOp.get(ev.op):undefined;
      const previous=index===undefined?undefined:out[index];
      const command=ev.kind==='command'?ev.command || previous?.command:undefined;
      const label=analysisExcerpt(command?stripShellWrapper(command):ev.text??'') || previous?.label;
      if(!label)continue;
      const item={kind:ev.kind,label,command,running:isAgentOperation(ev.kind) && ev.exit==null,error:ev.error && analysisExcerpt(ev.error)};
      if(index!==undefined){
        out[index]=item;
      }else{
        if(ev.op)byOp.set(ev.op,out.length);
        out.push(item);
      }
    }
    return out;
  });
  const analysisGroups=computed<AnalysisGroup[]|undefined>(()=>req()?.analysisGroups,{equals:sameAnalysisGroups});
  const analysisSteps=computed<AnalysisStep[]>(()=>analysisGroups()!==undefined?[]:(req()?.analysisSteps??fallbackSteps()),{equals:sameAnalysisSteps});

  const gutter=p.gutter;
  const topOffset=()=>p.topOverlayOffset?.()??(r.mobile?mobileFloatingHeaderOffset(safeArea().top):0);
  const hasHandedOffBanner=computed(()=>r.sessionHandedOff() && !!req());
  const keyboardOpen=computed(()=>r.mobile && keyboardFrame().height>0);
  const composerBottomInset=computed(()=>r.mobile && !keyboardOpen()?safeArea().bottom:0);
  const measuredComposerHeight=signal(0);
  const fixedComposerHeight=signal(0);
  let rawComposerHeight=0;
  let taskDrawerBodyHeight=0;
  let taskDrawerBodyOpen:(()=>boolean)|undefined;
  let taskDrawerDragging:(()=>boolean)|undefined;
  let taskDrawerSettling=false;
  const updateFixedComposerHeight=()=>{
    if(rawComposerHeight<=0 || taskDrawerSettling || (taskDrawerDragging && untracked(taskDrawerDragging)))return;
    const open=!!taskDrawerBodyOpen && untracked(taskDrawerBodyOpen);
    if(open && taskDrawerBodyHeight<=0)return;
    const next=open?Math.max(0,rawComposerHeight-taskDrawerBodyHeight):rawComposerHeight;
    const prev=untracked(fixedComposerHeight);
    if(prev<=0 || Math.abs(next-prev)>1)fixedComposerHeight.set(next);
  };
  const onComposerDockLayout=(e:{bounds:{size:{height:number}}})=>{
    const h=e.bounds.size.height;
    if(h<=0)return;
    rawComposerHeight=h;
    if(Math.abs(h-untracked(measuredComposerHeight))>0.5)measuredComposerHeight.set(h);
    updateFixedComposerHeight();
  };
  const panelWidth=signal(0);
  const boardWidth=signal(0);
  const narrowTaskRow=computed(()=>r.mobile || boardWidth()<=540*textScale());
  const taskRowHeight=()=>Math.ceil((r.mobile?48:narrowTaskRow()?56:48)*textScale());
  const threadHeight=signal(0);
  const composerDockHeight=computed(()=>measuredComposerHeight() || ((r.mobile?104:124)+composerBottomInset()));
  const fixedDockHeight=computed(()=>fixedComposerHeight() || ((r.mobile?104:124)+composerBottomInset()));
  const composerBreathingGap=space.md;
  const threadPaddingTop=computed(()=>(hasHandedOffBanner()?0:topOffset())+space.sm);
  const threadPaddingBottom=computed(()=>composerDockHeight()+composerBreathingGap);
  const estimatedPanelWidth=()=>{
    const vw=windowSize().width;
    if(r.mobile || p.compact())return vw;
    const sidebar=Math.min(304,Math.max(224,Math.round(vw*0.22)));
    return Math.max(360,vw-sidebar);
  };
  const attachmentMaxWidth=(outgoing:boolean)=>{
    const base=panelWidth()>0?panelWidth():estimatedPanelWidth();
    const contentW=base-gutter()*2;
    if(!outgoing)return Math.max(180,contentW);
    return Math.max(1,Math.floor(contentW*0.76)-(r.mobile?space.gutter:space.xxl));
  };
  function renderMessageAttachments(msg:()=>RepoMessage,outgoing:()=>boolean,onLongPress?:()=>void){
    return <MessageAttachments
      repo={r}
      message={msg}
      outgoing={outgoing}
      compact={p.compact}
      availableWidth={()=>attachmentMaxWidth(outgoing())}
      onPreview={p.onPreview}
      onLongPress={onLongPress}
    />;
  }

  const canConfirmDiscussion=computed(()=>!req()?.plan && req()?.state!=='planning');
  const optimisticAliases=new Map<string,string>();
  let pendingOptimistic:{root:string;requirement:string;index:number;clientId:string;content:string;targetTaskId:string|null}|null=null;
  const messageRows=computed(()=>{
    const list=messages(),result=new Map<string,ThreadRow>();
    const root=r.activeRepo(),currentReq=rid();
    if(pendingOptimistic){
      const stillPending=list.some(msg=>msg.id==null && msg.clientId===pendingOptimistic!.clientId);
      if(!stillPending){
        const sameScope=pendingOptimistic.root===root
          && (pendingOptimistic.requirement===currentReq || (pendingOptimistic.requirement==='' && !!currentReq));
        if(sameScope){
          const start=Math.min(pendingOptimistic.index,list.length);
          for(let i=start;i<list.length;i++){
            const candidate=list[i];
            if(candidate.id==null || candidate.role!=='user')continue;
            const aliasKey=root+'\0'+candidate.requirement+'\0'+candidate.id;
            if(optimisticAliases.has(aliasKey))continue;
            if(candidate.content===pendingOptimistic.content && (candidate.targetTaskId??null)===pendingOptimistic.targetTaskId){
              optimisticAliases.set(aliasKey,pendingOptimistic.clientId);
              break;
            }
          }
        }
        pendingOptimistic=null;
      }
    }
    const lastAssistant=list.findLastIndex(msg=>msg.role!=='user');
    const legacyCounts=new Map<string,number>();
    for(const [index,message] of list.entries()){
      if(message.id==null && message.clientId && message.role==='user'){
        pendingOptimistic={
          root,requirement:currentReq,index,clientId:message.clientId,
          content:message.content,targetTaskId:message.targetTaskId??null
        };
      }
      let id=message.id!=null
        ?(optimisticAliases.get(root+'\0'+message.requirement+'\0'+message.id)??String(message.id))
        :message.clientId;
      if(id==null){
        const fingerprint=JSON.stringify([message.role,message.content,message.attachments]);
        const occurrence=legacyCounts.get(fingerprint)??0;
        legacyCounts.set(fingerprint,occurrence+1);
        id=fingerprint+':'+occurrence;
      }
      const current=index===list.length-1;
      const latestAssistant=index===lastAssistant;
      const key='message:'+id;
      result.set(key,{kind:'message',key,message,current,latestAssistant});
      const round=message.discussion;
      if(!round)continue;
      if(
        (current && round.status==='awaitingConfirmation' && canConfirmDiscussion())
        || canPlanConfirmedDiscussion(message,round,current,req(),execution())
      ){
        const confirmKey='confirm:'+id;
        result.set(confirmKey,{kind:'confirm',key:confirmKey,message,current,latestAssistant});
      }
    }
    return result;
  });
  const candidateRowKey=computed(()=>'candidate:'+(req()?.candidate || req()?.candidateRun || rid()));
  const workflowRows=computed(()=>{
    const result:ThreadRow[]=[];
    if(isEmpty())result.push({kind:'empty',key:'empty'});
    if(showLiveStatus())result.push({kind:'live',key:'live'});
    if(showLiveStream())result.push({kind:'stream',key:'stream'});
    if(activeQuestion())result.push({kind:'question',key:'question'});
    if(req()?.plan && (!discussionPlan() || currentDiscussion())){
      result.push({kind:'plan',key:'plan'});
      for(const [index,plan] of planned().entries()){
        const open=expandedPlan().has(plan.key);
        result.push({kind:'planItem',key:'plan:'+plan.key,plan,index,open});
        if(open)result.push({kind:'planDetail',key:'delivery:'+plan.key,plan,index,open});
      }
      result.push({kind:'planActions',key:'plan-actions'});
    }
    if(req()?.error)result.push({kind:'error',key:'error'});
    if(showCandidate())result.push({kind:'candidate',key:candidateRowKey()});
    return new Map(result.map(row=>[row.key,row]));
  });
  const keyOrder={equals:(a:string[],b:string[])=>!!a && a.length===b.length && a.every((key,i)=>key===b[i])};
  const messageKeys=computed(()=>Array.from(messageRows().keys()),keyOrder);
  const searchKeys=computed(()=>{
    const tokens=r.messageSearch();
    if(!tokens.length)return [];
    const full:string[]=[],partial:string[]=[];
    for(const row of messageRows().values()){
      if(row.kind!=='message')continue;
      const text=row.message.content.toLowerCase();
      if(tokens.every(token=>text.includes(token)))full.push(row.key);
      else if(tokens.some(token=>text.includes(token)))partial.push(row.key);
    }
    return full.length?full:partial;
  },keyOrder);
  const selectedMatch=linkedSignal(()=>{void r.messageSearch();return '';});
  const matchKey=computed(()=>searchKeys().includes(selectedMatch())?selectedMatch():searchKeys().at(-1));
  const matchIndex=()=>searchKeys().indexOf(matchKey()??'');
  function moveMatch(delta:number){
    const keys=searchKeys();
    selectedMatch.set(keys[(matchIndex()+delta+keys.length)%keys.length]);
  }
  const workflowKeys=computed(()=>Array.from(workflowRows().keys()),keyOrder);
  const rowSource=computed<ThreadListSource>((previous:ThreadListSource|undefined)=>createThreadListSource(messageKeys(),workflowKeys(),previous));

  function renderMessageCell(key:()=>string,item:()=>ThreadRow|undefined){
    const row=computed<MessageRow>((previous:MessageRow|undefined)=>{
      const cur=item();
      return cur && cur.kind==='message'?cur:previous!;
    });
    const m=computed(()=>row().message);
    const userText=computed(()=>m().role==='user'?m().content:'');
    const names=computed(()=>mentionedSkillNames(userText()));
    effect(()=>{
      if(!names().size)return;
      let cancelled=false;
      queueMicrotask(()=>{
        if(cancelled)return;
        untracked(()=>{if(r.skillsStale(skillCatalogTtlMs))r.loadSkills(false);});
      });
      return ()=>{cancelled=true;};
    });
    const skills=computed(()=>names().size?selectSkills(names(),r.skills()??[]):undefined);
    const targetTask=computed(()=>{
      const msg=m();
      const id=msg.targetTaskId;
      if(!id)return undefined;
      const task=r.sessionTasksById().get(id);
      return task && task.requirement===msg.requirement?task:undefined;
    });
    const taskTitle=computed(()=>{
      const task=targetTask();
      return task?getTaskSpec(task).title:m().targetTaskId??'';
    });
    const deliveryLabel=computed(()=>{
      const message=m(),status=message.deliveryStatus;
      if(message.correction){
        const task=targetTask();
        const detail=message.correction.result?.summary ||
          (status==='queuedForNextRun' && !message.correction.retryCount?task?.stage:'');
        return correctionLabel(message,task)+(detail?'，'+detail:'');
      }
      return status?deliveryLabels[status]:'';
    });
    const outgoing=()=>m().role==='user';
    const sending=()=>isMessageSending(m());
    const messageTime=computed(()=>{
      const createdAt=m().createdAt;
      return typeof createdAt==='number' && Number.isFinite(createdAt) && createdAt>0
        ? formatMessageTime(createdAt,undefined,timeZone())
        : undefined;
    });
    const replyDuration=computed(()=>{
      if(outgoing())return undefined;
      const ms=m().analysisDurationMs;
      return typeof ms==='number' && Number.isFinite(ms) && ms>=0
        ? formatDuration(ms,false)
        : undefined;
    });
    const hasDiscussion=computed(()=>!!m().discussion);
    const renderDiscussion=()=><If when={m().discussion}>
      {round=><DiscussionSummary id={key()} round={round()} current={row().current} showQuestion={!row().current || !activeQuestion()}
        compact={p.compact()} onOpenDetail={detail=>viewedDiscussion.set(detail)}/>}
    </If>;
    const historyGroups=computed(()=>!outgoing() && m().analysisGroups?.length?m().analysisGroups:undefined,{equals:sameAnalysisGroups});
    const historySteps=computed(()=>!outgoing() && m().analysisGroups===undefined && m().analysisSteps?.length?m().analysisSteps:undefined,{equals:sameAnalysisSteps});
    const hasHistory=()=>!!(historyGroups() || historySteps());
    const interrupted=()=>!outgoing() && !!m().interrupted;
    const messageCanvases=computed<CanvasSummary[]>(()=>{
      const id=m().id;
      return id!=null?(canvasesByMessage().get(id)??EMPTY_CANVASES):EMPTY_CANVASES;
    });
    const hasBody=()=>!!m().content.trim() || getMessageAttachments(m()).length>0 || !!m().discussion || messageCanvases().length>0;
    const showThinking=()=>hasHistory() || interrupted();
    return <>
      <If when={showThinking()}>
        <CoordinatorThinking id={'repo-coordinator-history-'+key()} expansion={expandedThinking}
          groups={historyGroups()} steps={historySteps()} duration={replyDuration()} interrupted={interrupted()}/>
      </If>
      <If when={!interrupted() || hasBody()}>
        <Message rowKey={key()} searchTokens={matchKey()===key()?r.messageSearch():undefined}
          wide={!p.compact()} mobile={r.mobile} hoverActions={!p.compact() && !row().latestAssistant} role="协调员"
          badge={interrupted()?'已中断':undefined}
          outgoing={outgoing()} sending={sending()} time={messageTime()} duration={showThinking()?undefined:replyDuration()}
          body={m().content} repo={r} onPreview={p.onPreview}
          canvases={messageCanvases()}
          activeCanvasId={activeCanvasId()}
          onOpenCanvas={canvasId=>{r.openCanvasInspector(canvasId);}}
          onPreviewCodeBlock={canPreviewCodeBlock()?(code:TextViewCodeBlock)=>{void promoteCodeBlockToCanvas(r,code,m().id);}:undefined}
          enter={(void unread(),enteringMessages.has(m()))} onEntered={()=>{enteringMessages.delete(m());}}
          meta={m().authorName || undefined}
          expandedSkill={expandedSkills()[key()]??''}
          onSkillChange={name=>{
            const k=key();
            expandedSkills.update(prev=>{
              const next={...prev};
              if(name)next[k]=name;else delete next[k];
              return next;
            });
          }}
          skills={skills()}
          attachments={onLongPress=><>
            {renderMessageAttachments(m,outgoing,onLongPress)}
            <If when={taskTitle() || deliveryLabel()}>
              <View class="flex-row flex-wrap items-center justify-end gap-2 pt-1">
                <If when={taskTitle()}>{title=><View testID={'message-task-tag-'+key()} accessibilityLabel={'消息目标任务 '+title()} class="px-2 py-1 rounded-md bg-muted/75 border border-border/60" style={{maxWidth:'100%',minWidth:0}}>
                  <Text class={`${typeClass.caption} font-medium text-muted-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{title()}</Text>
                </View>}</If>
                <If when={deliveryLabel()}>{label=><Text accessibilityLiveRegion="polite" class={captionClass} style={{maxWidth:'100%'}}>{label()}</Text>}</If>
              </View>
            </If>
          </>}
          footerEnd={hasDiscussion()?renderDiscussion:undefined}
          reuseDisabled={r.readOnly()}
          onReuse={m().role==='user'?()=>{if(!r.readOnly())void r.fillDraft(m().content,getMessageAttachments(m()));}:undefined}/>
      </If>
    </>;
  }

  function renderConfirmCell(item:()=>ThreadRow|undefined){
    const row=computed<MessageRow>((previous:MessageRow|undefined)=>{
      const cur=item();
      return cur && cur.kind==='confirm'?cur:previous!;
    });
    return <DiscussionActions repo={r} message={row().message} start={false} compact={p.compact()}/>;
  }

  function renderPlanDetailCell(item:()=>ThreadRow|undefined){
    const row=computed<PlanRow>((previous:PlanRow|undefined)=>{
      const cur=item();
      return cur && cur.kind==='planDetail'?cur:previous!;
    });
    const t=computed(()=>row().plan);
    const delivery=()=>t().delivery??'';
    return <View class={r.mobile?layoutSpace.rowPad:`${layoutSpace.rowPad} rounded-lg bg-sidebar/55 border border-border/60`}
      style={r.mobile?mobileMinimalCardSurface({level:'inset'}):undefined}>
      <Text testID={'plan-task-delivery-'+t().key} class={captionClass}>{delivery()}</Text>
    </View>;
  }

  function renderPlanItemCell(item:()=>ThreadRow|undefined){
    const row=computed<PlanRow>((previous:PlanRow|undefined)=>{
      const cur=item();
      return cur && cur.kind==='planItem'?cur:previous!;
    });
    const t=computed(()=>row().plan);
    const idx=()=>row().index;
    const open=()=>row().open;
    const preview=computed(()=>(t().delivery??'').trimStart().split(/[\r\n]/,1)[0]?.trimEnd());
    return <View class={r.mobile?'':'rounded-[10px] bg-card border border-border'}
      style={{minWidth:0,...(r.mobile?mobileMinimalCardSurface({level:'row'}):{})}}>
      <If when={!!preview()} else={
        <View class={`flex-row items-start ${layoutSpace.inlineGap} ${r.mobile?'':'rounded-[9px] '}${layoutSpace.rowPad}`} style={{minWidth:0}}>
          <Text class="shrink-0 text-muted-foreground font-medium" style={{...chatType.meta,lineHeight:typeScale.label.lineHeight,...tabular,minWidth:16}}>
            {(idx()+1)+'.'}
          </Text>
          <View class="flex-1 flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
            <Text class={`${typeClass.label} text-foreground`} style={{minWidth:0,flexShrink:1}}>
              {t().title}
            </Text>
            <TaskWorkspaceBadge workspace={t().workspace} mixed={planHasMixedWorkspace()} testID={'plan-task-workspace-'+t().key}/>
          </View>
        </View>
      }>
        <Button
          testID={'plan-task-'+t().key}
          accessibilityLabel={(open()?'收起':'展开')+'计划项 '+t().title}
          accessibilityHint={(open()?'收起':'展开')+'交付说明'}
          expanded={open()}
          onPress={()=>togglePlanTask(t().key)}
          class={`flex-row items-start ${layoutSpace.inlineGap} ${r.mobile?'rounded-[16px]':'rounded-[9px]'} ${layoutSpace.rowPad} ${focusRingClass}`}
          classList={r.mobile
            ? {'bg-transparent active:bg-muted/60':true}
            : {
              'bg-muted/50 hover:bg-muted/75 active:bg-muted':open(),
              'bg-transparent hover:bg-muted/50 active:bg-muted/75':!open()
            }}
          style={{minWidth:0,...pressTransition()}}>
          <Text class="shrink-0 text-muted-foreground font-medium" style={{...chatType.meta,lineHeight:typeScale.label.lineHeight,...tabular,minWidth:16}}>
            {(idx()+1)+'.'}
          </Text>
          <View class="flex-1 gap-1" style={{minWidth:0}}>
            <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
              <Text class={`${typeClass.label} text-foreground`} style={{minWidth:0,flexShrink:1}}>
                {t().title}
              </Text>
              <TaskWorkspaceBadge workspace={t().workspace} mixed={planHasMixedWorkspace()} testID={'plan-task-workspace-'+t().key}/>
            </View>
            <If when={!open()}>
              <Text testID={'plan-task-delivery-'+t().key} class={captionClass}
                style={{numberOfLines:2}}>{preview()}</Text>
            </If>
          </View>
          <View class="shrink-0 justify-center" style={{
            height:scaledLineHeight(typeScale.label),opacity:open()?0.85:0.55,
            transform:[{rotate:open()?'90deg':'0deg'}],
            transitionProperty:'transform',
            transitionDuration:reduceMotion()?0:open()?motion.reveal:motion.dismiss,
            transitionTimingFunction:easeOutCurve
          }}>
            <Glyph name="chevronRight" size={13} tone="muted"/>
          </View>
        </Button>
      </If>
    </View>;
  }

  function renderCandidateCell(key:()=>string){
    const scan=computed(()=>{
      if(key()!==candidateRowKey())return '';
      const trigger=milestoneScan();
      if(!trigger || trigger===lastMountedMilestone)return '';
      lastMountedMilestone=trigger;
      return trigger;
    });
    return <If when={showCandidate()}>
      <CandidateCard
        repo={r}
        compact={p.compact()}
        now={now}
        openDiff={openCandidateDiff}
        onPreview={p.onPreview}
        milestoneScan={scan()}
        deliveredCheckScale={deliveredCheckScale}/>
    </If>;
  }

  function renderRow(key:()=>string){
    const item=computed<ThreadRow|undefined>((previous:ThreadRow|undefined)=>{
      const k=key();
      return messageRows().get(k)??workflowRows().get(k)??(previous?.key===k?previous:undefined);
    },{equals:(a,b)=>a===b || (!!a && !!b && sameThreadRow(a,b))});
    const kind=computed(()=>item()?.kind);
    return <>
      <If when={kind()==='message'}>{renderMessageCell(key,item)}</If>
      <If when={kind()==='confirm'}>{renderConfirmCell(item)}</If>
      <If when={kind()==='planItem'}>{renderPlanItemCell(item)}</If>
      <If when={kind()==='planDetail'}>{renderPlanDetailCell(item)}</If>
      <If when={kind()==='empty'}>
        <View class="py-10 items-center">
          <AgentWelcome size={72}/>
          <Text role="header" accessibilityLevel={2} class={`${typeClass.display} text-foreground text-center`}>
            {emptyTitle()}
          </Text>
        </View>
      </If>
      <If when={kind()==='live'}>
        <Each of={liveAttempts()} key={attempt=>attempt}>{()=>
          <CoordinatorThinking id="repo-coordinator-live" expansion={expandedThinking} live
            groups={analysisGroups()} steps={analysisSteps()}
            stopping={r.actionBusy('stop-analysis')}
            interrupting={r.interrupting()}
            focused={!viewedTask()}
            duration={analysisStartedAt()==null?undefined:formatDuration(Math.max(0,now()-analysisStartedAt()!),true)}/>
        }</Each>
      </If>
      <If when={kind()==='stream'}>
        <If when={activeLiveStream()}>{entry=>
          <Message rowKey="stream"
            wide={!p.compact()} mobile={r.mobile} role="协调员"
            streaming finishing={entry().finishing}
            body={entry().text} repo={r} onPreview={p.onPreview}/>
        }</If>
      </If>
      <If when={kind()==='question'}>
        <If when={activeQuestion()}>{q=><View testID="repo-question-card" style={{minWidth:0,...(reduceMotion()?{}:{opacity:questionOpacity,transform:[{translateY:questionLift},{scale:questionScale}]})}}>
          <View class={r.mobile?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:`${layoutSpace.cardPad} ${layoutSpace.cardGap} rounded-[10px] bg-card border border-border`}
            style={{minWidth:0,...(r.mobile?mobileMinimalCardSurface({radius:20}):{boxShadow:softShadow()})}}>
            <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
              <AgentStatus state="waiting" size={16}/>
              <Text class={headingClass} style={{minWidth:0,maxWidth:'100%',flexShrink:1,userSelect:'text'}}>{q().prompt}</Text>
              <If when={!q().mergeCandidate}><Text class={`shrink-0 px-2 rounded-md bg-muted/80 ${typeClass.caption} font-medium text-muted-foreground`}>
                {q().mode==='multiple'?'多选':'单选'}
              </Text></If>
              <If when={!!q().mergeCandidate && skipFullVerification()}>
                <SkipVerificationBadge module={skipModuleVerification()} full={skipFullVerification()}/>
              </If>
            </View>
            <If when={q().mergeCandidate} else={
              <QuestionOptions compact={p.compact()} question={q} disabled={r.busy} selected={selected}
                toggle={index=>{
                  const old=selected();
                  const options=q().mode==='single'?[index]:old.includes(index)?old.filter(v=>v!==index):[...old,index].sort((a,b)=>a-b);
                  picked.set({key:questionKey(),options});
                }}/>
            }>
              <If when={mergeQuestionHint()}>
                <View class="flex-row flex-wrap items-center gap-2">
                  <Text class={`${typeClass.caption} text-warning`} style={{flexGrow:1,flexShrink:1,flexBasis:180,minWidth:0}}>{mergeQuestionHint()}</Text>
                  <View class={cardActionRow} style={{maxWidth:'100%'}}>
                    <If when={!r.readOnly() && !r.disconnected() && !!r.repo()?.branch}>
                      <View testID="merge-question-commit-workspace" style={{maxWidth:'100%'}}>
                        <Action variant="tonal" size={r.mobile?'md':'sm'} compact={!r.mobile} centered touch={r.mobile}
                          leadingIcon="check" label="提交本地改动"
                          disabled={r.busy()} busy={r.actionBusy('commit-workspace')} busyLabel="正在提交改动"
                          onPress={()=>r.openCommitWorkspaceDialog({allowMergeCandidate:false})}/>
                      </View>
                    </If>
                    <Action variant="secondary" size={r.mobile?'md':'sm'} compact={!r.mobile} centered touch={r.mobile} leadingIcon="refresh" label="刷新工作区"
                      disabled={r.busy()} busy={r.actionBusy('refresh-workspace')} busyLabel="正在刷新工作区"
                      onPress={()=>void r.refreshWorkspace()}/>
                  </View>
                </View>
              </If>
              <If when={!skipFullVerification()} else={
                <View class={cardActionRow}>
                  <CoordinatorAction repo={r} action="merge" variant="primary" size="md" fullWidth={p.compact()} centered touch={r.mobile}
                    label={platform.os==='android'?'免验证并合并':'跳过验证并合并'} disabled={mergeQuestionDisabled()}/>
                </View>
              }>
                <AppInput keyboardType="ascii-capable" autoCorrect={false} spellCheck={false} accessibilityLabel="候选验证命令" placeholder="验证命令" value={testCommand()}
                  style={codeFont}
                  onChange={e=>commandDraft.set({key:commandKey(),text:e.value})}/>
                <View class={cardActionRow}>
                  <Action shape="card" variant="primary" size="md" fullWidth={p.compact()} centered touch={r.mobile} label="验证通过后合并"
                    busy={r.actionBusy('test-and-merge')} busyLabel="正在验证并合并" disabled={r.busy() || mergeQuestionDisabled() || !testCommand().trim()}
                    onPress={()=>void r.sendCoordinator('test-and-merge',testCommand())}/>
                  <SkipVerificationAndMerge repo={r} candidate={q().mergeCandidate} size="md" fullWidth={p.compact()} touch={r.mobile}
                    label={platform.os==='android'?'免验证并合并':'跳过验证并合并'} disabled={mergeQuestionDisabled()}/>
                </View>
              </If>
            </If>
          </View>
        </View>}</If>
      </If>
      <If when={kind()==='plan'}>
        <View testID="repo-plan-card" class={r.mobile?layoutSpace.rowPad:`rounded-[10px] bg-sidebar/55 border border-border/70 ${layoutSpace.rowPad}`}
          style={r.mobile?mobileMinimalCardSurface({level:'inset',radius:16}):undefined}>
          <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
            <Text class="text-foreground" style={{...chatType.role,minWidth:0}}>执行计划</Text>
            <Text class={`shrink-0 ${captionClass}`} style={tabular}>{planned().length+' 项任务'}</Text>
          </View>
        </View>
      </If>
      <If when={kind()==='planActions'}>
        <If when={discussionPlan()} else={
          <View class={cardActionRow}>
            <CoordinatorAction repo={r} action="start" size="md" centered={p.compact()} fullWidth={p.compact()} touch={r.mobile} label="按计划开始开发" variant="primary" disabled={req()?.state==='planning'}/>
          </View>
        }>
          <If when={lastMessage()}>{msg=><DiscussionActions repo={r} message={msg()} start compact={p.compact()}/>}</If>
        </If>
      </If>
      <If when={kind()==='error'}>
        <If when={req()?.error}>
          {err=>{
            const parsed=()=>summarizeCoordinatorError(err());
            return <View style={{minWidth:0}}>
              <View accessibilityLiveRegion="polite" class={r.mobile?layoutSpace.cardPadMobile:`${layoutSpace.cardPad} rounded-[10px] bg-destructive/10`}
                style={r.mobile?mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
                <View class="flex-row items-start gap-2" style={{minWidth:0}}>
                  <View class="shrink-0 mt-0.5"><AgentStatus state="error" size={16}/></View>
                  <Text class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>
                    {parsed().title}
                    <If when={!!parsed().detail}>
                      {' '}
                      <InlineAction id="coord-err-detail" size={typeScale.caption.fontSize} tone="link" expanded={showErrorDetail()}
                        label={showErrorDetail()?'收起详情':'查看详情'}
                        onPress={()=>showErrorDetail.set(!showErrorDetail())}/>
                    </If>
                  </Text>
                </View>
                <If when={!!parsed().detail}>
                  <Collapsible open={showErrorDetail()} reveal revealSpring={spring.fluid} content={
                    <View class="pt-2">
                      <View class="p-3 rounded-lg bg-card/90">
                        <Text class="text-foreground" style={{...codeFont,...typeScale.caption}}>{parsed().detail}</Text>
                      </View>
                    </View>
                  }/>
                </If>
              </View>
            </View>;
          }}
        </If>
      </If>
      <If when={kind()==='candidate'}>{renderCandidateCell(key)}</If>
    </>;
  }

  function TaskDrawer(){
    const tiny=()=>boardWidth()<=340*textScale();
    const rowsHeight=signal(0);
    const maxHeight=computed(()=>{
      const height=threadHeight() || windowSize().height;
      const spare=height-threadPaddingTop()-fixedDockHeight()-76;
      const row=taskRowHeight();
      return Math.floor(Math.min((r.mobile?5:4)*row,height*0.42,Math.max(row,spare)));
    });
    const limit=computed(()=>Math.min(rowsHeight() || taskRowHeight()*work().length,maxHeight()));
    const expanded=computed(()=>boardOpen() && !keyboardOpen());
    const drag=linkedSignal<number|null>(()=>{void expanded();void keyboardOpen();void boardPhase();return null;});
    const bodyOpen=()=>expanded() || drag()!==null;
    const dragging=()=>drag()!==null;
    taskDrawerBodyOpen=bodyOpen;
    taskDrawerDragging=dragging;
    taskDrawerBodyHeight=0;
    taskDrawerSettling=false;
    cleanup(()=>{
      if(taskDrawerBodyOpen===bodyOpen){
        taskDrawerBodyOpen=undefined;
        taskDrawerDragging=undefined;
        taskDrawerBodyHeight=0;
        taskDrawerSettling=false;
      }
    });
    let start=0;
    let clip:ViewRef|undefined;
    const preview=(y:number)=>Math.max(0,Math.min(limit(),start-y));
    function choose(open:boolean){
      boardChoices.set(r.draftKey(),{phase:boardPhase(),open});
      boardOpen.set(open);
    }
    function settle(open?:boolean){
      if(drag()===null)return;
      const nextOpen=open??expanded();
      if(nextOpen){
        if(untracked(rowsHeight)>0 && Math.abs(taskDrawerBodyHeight-untracked(limit))>0.5)taskDrawerSettling=true;
        if(!reduceMotion())clip?.animateLayout({type:'spring',...spring.fluid});
      }
      batch(()=>{
        drag.set(null);
        if(open!==undefined && open!==expanded())choose(open);
      });
    }
    return <View onLayout={e=>{
      const w=e.bounds.size.width;
      if(w>0 && Math.abs(w-untracked(boardWidth))>0.5)boardWidth.set(w);
    }}>
      <View testID="repo-task-board" class="bg-card border border-border overflow-hidden"
        style={{
          marginHorizontal:narrowTaskRow()?2:5,marginBottom:-(space.xl+1),paddingBottom:space.xl,
          borderRadius:radius.composer,boxShadow:softShadow()
        }}>
        <View
          onMoveShouldSetResponderCapture={(e,g)=>{
            if(keyboardOpen() || g.numberActiveTouches>1 || Math.abs(g.dy)<4 || Math.abs(g.dy)<=Math.abs(g.dx))return false;
            start=e.pageY-g.dy+(expanded()?limit():0);
            return true;
          }}
          onResponderGrant={e=>{drag.set(preview(e.pageY));return true;}}
          onResponderMove={e=>{
            if(e.touches.length>1)settle();
            else if(drag()!==null)drag.set(preview(e.pageY));
          }}
          onResponderRelease={e=>settle(preview(e.pageY)>limit()/2)}
          onResponderTerminate={()=>settle()}
          onTouchCancel={()=>settle()}>
          <Button testID="repo-task-grip" expanded={expanded()}
            accessibilityLabel={(expanded()?'收起':'展开')+boardTitle+'，'+boardSummary()}
            tooltip={tooltip('点击或上下拖动以展开或收起')}
            onPress={()=>{
              choose(!expanded());
              if(keyboardOpen())r.blurComposer();
            }}
            class={'items-center bg-background/40 hover:bg-muted/50 active:bg-accent/60 '+focusRingClass}
            style={{paddingTop:7,paddingHorizontal:narrowTaskRow()?space.md:space.lg,cursor:'ns-resize'}}>
            <View class={drag()===null?'rounded-full bg-muted-foreground/30':'rounded-full bg-primary'}
              style={{width:34,height:4}}/>
            <View class="w-full flex-row items-center gap-2" style={{minWidth:0,minHeight:Math.max(42,scaledLineHeight(typeScale.label)+space.md)}}>
              <If when={!tiny()}>
                <If when={boardState()} else={<Glyph name="tree" size={18} tone="lead"/>}>
                  {state=><AgentStatus state={state()} size={18} active={!showLiveStatus()}/>}
                </If>
              </If>
              <Text class="shrink-0 text-foreground" style={chatType.role}>{boardTitle}</Text>
              <Text class={'flex-1 '+captionClass} style={{...tabular,minWidth:0,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
                {boardSummary()}
              </Text>
              <If when={!tiny()}>
                <AppProgress value={boardProgress()} tone={boardComplete()?'success':'default'}
                  accessibilityLabel="执行任务进度" class={narrowTaskRow()?'w-12 shrink-0':'w-20 shrink-0'}/>
              </If>
              <View class="shrink-0" style={{transform:[{rotate:expanded()?'180deg':'0deg'}],transitionProperty:'transform',
                transitionDuration:reduceMotion()?0:motion.move,transitionTimingFunction:easeOutCurve}}>
                <Glyph name="chevronUp" size={16} tone="muted"/>
              </View>
            </View>
          </Button>
        </View>
        <Collapsible open={bodyOpen()} reveal revealSpring={spring.fluid}
          onLayout={e=>{
            taskDrawerBodyHeight=e.bounds.size.height;
            taskDrawerSettling=false;
            updateFixedComposerHeight();
          }} content={
            <View ref={v=>{clip=v;}} class="overflow-hidden" style={{height:drag()??undefined,flexShrink:0}}>
              <AppScroll testID="repo-task-list" keyboardShouldPersistTaps="handled" bounces={false}
                scrollbar={r.mobile?rowsHeight()>maxHeight()+0.5:undefined} style={{maxHeight:maxHeight(),flexShrink:0}}>
                <View onLayout={syncLayoutHeight(rowsHeight)} style={{paddingHorizontal:narrowTaskRow()?space.xs:space.sm}}>
                  <Each of={work()} key={task=>task.id}>
                    {task=><View style={{minWidth:0,minHeight:taskRowHeight()}}>
                      {renderTask(computed<TaskRow>(task,{equals:sameTaskRow}))}
                    </View>}
                  </Each>
                </View>
              </AppScroll>
            </View>
          }/>
      </View>
    </View>;
  }

  function renderTask(t:()=>TaskRow){
    const def=computed(()=>getTaskSpec(t()));
    const progress=computed(()=>{
      const rows=corrections().filter(m=>m.targetTaskId===t().id);
      const pending=rows.filter(m=>!m.correction?.result);
      return (pending.length?pending:rows.slice(-1)).map(m=>correctionLabel(m,t())).join('\n');
    });
    function CorrectionProgress(){
      return <If when={progress()}>{label=>
        <Text accessibilityLiveRegion="polite" class={`w-full ${typeClass.caption} ${stageToneClass(state())}`}>{label()}</Text>
      }</If>;
    }
    const openDetail=()=>r.openInspector({kind:'tasks',task:t().id});
    const targeted=()=>r.draftTask()?.id===t().id;
    const targetTask=()=>{
      if(r.readOnly() || !t().enabled || targeted())return;
      hapticImpact('light');
      r.selectDraftTask(t());
    };
    const followUpTask=()=>{
      if(r.readOnly() || !t().enabled)return;
      targetTask();
      if(!r.mobile)r.focusComposer();
    };
    const detailOpen=()=>{
      const cur=r.activeInspector();
      return cur?.kind==='tasks' && cur.task===t().id;
    };
    const state=computed(()=>t().state);
    const isLive=()=>state()==='running';
    const active=()=>isTaskActive(state());
    const sleepSummary=computed(()=>formatTaskSleepSummary(t()));
    const failed=()=>['failed','inspect','resume_failed'].includes(state());
    const dur=()=>taskDuration(t());
    const stageOpacity=createAnimatedValue(1);
    const stageLift=createAnimatedValue(0);
    let previousTaskId=untracked(()=>t().id);
    let previousState=untracked(state);
    let stageDirty=false;
    let stageDisposed=false;
    cleanup(()=>{stageDisposed=true;});
    effect(()=>{
      const taskId=t().id,current=state(),immediate=reduceMotion();
      if(taskId!==previousTaskId){
        previousTaskId=taskId;
        previousState=current;
        if(stageDirty){
          let active=true;
          queueMicrotask(()=>{
            if(!active || stageDisposed)return;
            stageDirty=false;
            stageOpacity.set(1);
            stageLift.set(0);
          });
          return ()=>{active=false;};
        }
        return;
      }
      if(current===previousState)return;
      previousState=current;
      if(immediate)return;
      let active=true;
      let started=false;
      let anim:CompositeAnimation|null=null;
      queueMicrotask(()=>{
        if(!active || stageDisposed)return;
        started=true;
        stageDirty=true;
        stageOpacity.set(0.5);
        stageLift.set(4);
        anim=Animated.parallel([
          Animated.timing(stageOpacity,{toValue:1,duration:160,easing:'easeOut'}),
          Animated.timing(stageLift,{toValue:0,duration:160,easing:'easeOut'})
        ]);
        void anim.start();
      });
      return ()=>{
        active=false;
        anim?.stop();
        if(started){
          stageDirty=false;
          queueMicrotask(()=>{
            if(!stageDisposed){stageOpacity.set(1);stageLift.set(0);}
          });
        }
      };
    });
    const infoBasis=()=>narrowTaskRow()?(tasksHaveMixedWorkspace()?192:160):288;
    return <View testID={'repo-task-row-'+t().id}
      class="flex-row flex-wrap items-center justify-end gap-x-1 pl-2 pr-1 border-t border-border/70"
      style={{flexGrow:1,minWidth:0,alignContent:'center',rowGap:r.mobile?space.sm:space.xs,paddingVertical:3}}>
      <View class={r.mobile?'flex-row items-center gap-1':'flex-row items-center gap-2'}
        style={{flexGrow:1,flexShrink:1,flexBasis:infoBasis()*textScale(),minWidth:0}}>
        <TaskStatusHint task={t()} title={def().title} current={viewedTask()===t().id} execution/>
        <View role="button" focusable accessibilityLabel={'查看任务 '+def().title} accessibilityHint={sleepSummary() || taskStage(t())}
          accessibilityState={{selected:detailOpen()}} onPress={openDetail} onLongPress={targetTask}
          class={taskRowButtonClass(r.mobile,narrowTaskRow())}
          style={{minWidth:0,minHeight:narrowTaskRow()?40:38,...pressTransition()}}>
          <View class="flex-row items-center gap-2" classList={{'flex-1':!narrowTaskRow()}} style={{minWidth:0}}>
            <Text class={targeted()?'text-action-soft-foreground':'text-foreground'}
              style={{...typeScale.label,fontWeight:active() || failed() || targeted() || detailOpen()?600:500,minWidth:0,flexShrink:1,numberOfLines:r.mobile?2:1,textOverflow:'ellipsis'}}>{def().title}</Text>
            <TaskWorkspaceBadge workspace={def().workspace} mixed={tasksHaveMixedWorkspace()} testID={'task-workspace-'+t().id}/>
          </View>
          <View class={narrowTaskRow()?'flex-row items-center gap-2':'flex-row items-center gap-3'}
            style={{minWidth:0,maxWidth:narrowTaskRow()?'100%':'44%'}}>
            <Text class={`${typeClass.caption} ${isTaskComplete(state())?'text-success':stageToneClass(state())}`}
              style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis',...(reduceMotion()?{}:{opacity:stageOpacity,transform:[{translateY:stageLift}]})}}>
              {sleepSummary() || taskStage(t())}
            </Text>
            <If when={dur()>0 || isLive()}>
              <Text class={`shrink-0 ${captionClass}`} style={{...tabular,minWidth:narrowTaskRow()?0:48*textScale(),textAlign:'right',numberOfLines:1}}>
                {formatDuration(dur(),isLive())}
              </Text>
            </If>
          </View>
        </View>
      </View>
      <If when={!r.readOnly() && !!t().enabled}>
        <IconButton size={!r.mobile && narrowTaskRow()?'lg':'md'} touch={r.mobile} round={r.mobile} icon="chat"
          label={'追问任务 '+def().title}
          selected={targeted()}
          onPress={followUpTask}/>
      </If>
      <View class="items-center" style={{
        minWidth:r.mobile || r.readOnly()?0:controlMetrics[narrowTaskRow()?'lg':'md'].iconSize,
        maxWidth:'100%',
        width:narrowTaskRow() && state()==='resume_failed'?'100%':undefined
      }}>
        <TaskActions repo={r} task={t()} touch={r.mobile} inlineCompact={narrowTaskRow()}/>
      </View>
      <CorrectionProgress/>
    </View>;
  }

  function renderThread(session:string){
    const scrollY=p.scrollValue??createAnimatedValue(0);
    let listRef:ListRef|undefined;
    let offset:number|undefined;
    let viewport=0,content=0,revision=0;
    let jumping=false;
    let userDragging=false;
    const jump=()=>{
      revision++;
      jumping=!reduceMotion();
      listRef?.scrollToEnd({animated:jumping});
    };
    jumpToEnd=jump;
    const active=()=>jumpToEnd===jump && r.draftKey()===session;
    cleanup(()=>{if(jumpToEnd===jump)jumpToEnd=undefined;});
    const prefetchRange=createImageListPrefetcher({
      canRun:()=>active() && !untracked(r.disconnected),
      collectPaths:(start,last,visit)=>{
        const source=untracked(rowSource);
        const end=Math.min(source.length-1,last);
        if(start>end)return;
        const rows=untracked(messageRows);
        const msgPreviews=untracked(r.messagePreviews);
        const draftPreviews=untracked(r.imagePreviews);
        for(let i=start;i<=end;i++){
          const key=source.at(i);
          if(!key || !key.startsWith('message:'))continue;
          const row=rows.get(key);
          if(!row || row.kind!=='message')continue;
          const attachments=r.messageAttachments(row.message);
          if(!attachments.length)continue;
          let imageCount=0;
          for(const att of attachments){
            if(!isMessageImageAttachment(att))continue;
            if(++imageCount>MEDIA_GRID_MAX_VISIBLE)break;
            const path=att.path;
            if(path)visit(path,msgPreviews[path]??draftPreviews[path]);
          }
        }
      },
      loadPreview:path=>r.loadMessagePreview(path)
    });
    function revealSearchMatch(view:ListRef|undefined,target:string|undefined){
      if(!target || !view || !active())return;
      const index=untracked(messageKeys).indexOf(target);
      if(index<0)return;
      revision++;
      jumping=false;
      queueMicrotask(()=>{if(active())setAtEnd(false);});
      view.scrollToIndex({index,animated:false,viewOffset:topOffset()+space.md});
    }
    effect(()=>{
      const target=matchKey();
      void r.messageSearch();
      revealSearchMatch(listRef,target);
    });

    function followEnd(){
      const previous=offset??0;
      const streaming=untracked(showLiveStream);
      const gap=streaming?1:bottomThreshold;
      if(!viewport || jumping || userDragging || untracked(matchKey) || !untracked(atEnd) || content-previous-viewport<=gap)return;
      // Let native anchoring settle before correcting a gap left by a remeasured row.
      const current=revision;
      void scrollY.getValue().then(y=>{
        if(!active() || revision!==current || userDragging || untracked(matchKey) || !untracked(atEnd) || y<previous)return;
        if(content-y-viewport>gap)listRef?.scrollToEnd({animated:false});
      });
    }
    function onSize(height:number){
      if(!active() || height<=0 || height===content)return;
      const grew=content>0 && height>content;
      content=height;
      revision++;
      if(height<=viewport)setAtEnd(true);
      else if(grew)followEnd();
    }
    function onScroll(y:number,height:number,view:number){
      if(!active() || view<=0)return;
      const nearEnd=height-y-view<=bottomThreshold;
      const movedUp=offset!==undefined && y<offset-1;
      const movedDown=offset!==undefined && y>offset;
      const moved=y!==offset;
      if(nearEnd || movedUp)jumping=false;
      offset=y;
      viewport=view;
      if(!moved && !nearEnd)return;
      revision++;
      if(movedUp && !nearEnd){
        setAtEnd(false);
        return;
      }
      if(!jumping){
        if(nearEnd)setAtEnd(true);
        else if(!untracked(showLiveStream) || userDragging || !movedDown)setAtEnd(false);
      }
    }
    function onJumpEnd(y:number){
      if(!active() || !jumping)return;
      jumping=false;
      offset=y;
      followEnd();
    }
    return <List testID="repo-thread-scroll" each={rowSource()} keyExtractor={key=>key} class="flex-1"
      ref={value=>{
        listRef=value;
        if(untracked(matchKey)){
          queueMicrotask(()=>{
            if(listRef===value)revealSearchMatch(value,untracked(matchKey));
          });
        }
      }} keyboardShouldPersistTaps="handled" scrollbar={platform.desktop}
      scrollValue={scrollY} scrollEventThrottle={64} alignment="top" initialScrollAtEnd={!matchKey()} estimatedItemSize={Math.round(88*textScale())}
      maintainVisibleContentPosition={matchKey() || !atEnd()?undefined:{autoscrollToBottomThreshold:bottomThreshold,animated:!reduceMotion()}}
      contentStyle={{paddingTop:threadPaddingTop(),paddingBottom:threadPaddingBottom(),paddingHorizontal:gutter()}}
      onLayout={e=>{viewport=e.bounds.size.height;threadHeight.set(viewport);}}
      onScrollDragStart={e=>{userDragging=true;jumping=false;offset=e.offset.y;revision++;}}
      onScrollDragEnd={e=>{
        userDragging=false;
        offset=e.offset.y;
        if(viewport>0 && content-e.offset.y-viewport>bottomThreshold)setAtEnd(false);
      }}
      onScrollEnd={e=>{userDragging=false;onJumpEnd(e.offset.y);}}
      onContentSizeChange={e=>onSize(e.size.height)}
      onScroll={e=>onScroll(e.offset.y,e.contentSize.height,e.size.height)}
      onPrefetch={prefetchRange}>
      {key=><View testID={'thread-row-'+key()} style={{minWidth:0,paddingBottom:key().startsWith('message:') || key()==='stream'?(r.mobile?space.sm:space.lg):space.xs}}>
        {renderRow(key)}
      </View>}
    </List>;
  }

  return <View class="flex-1 flex-col relative bg-background" style={{minHeight:0}}
    onLayout={e=>{
      const w=e.bounds.size.width;
      if(w>0 && Math.abs(w-panelWidth())>0.5)panelWidth.set(w);
    }}
    {...drop.files}>

    <If when={hasHandedOffBanner()}>
      <View testID="handed-off-banner"
        class={r.mobile?'flex-row flex-wrap items-center justify-between gap-2 px-4 py-3':'flex-row flex-wrap items-center justify-between gap-2 bg-card border-b border-border px-4 py-2'}
        style={r.mobile
          ? {marginHorizontal:gutter(),marginTop:topOffset()+space.sm,...mobileMinimalCardSurface({radius:16})}
          : {paddingHorizontal:gutter(),marginTop:topOffset()}}>
        <View class="flex-row items-center gap-2 flex-1" style={{minWidth:200}}>
          <View class="shrink-0"><StatusDot tone="warning"/></View>
          <Text class={`flex-1 ${typeClass.label} text-foreground`} style={{minWidth:0}}>
            {'会话已迁移至 '+r.resolvePeerName(req()?.handoffToPc || '其他 PC')+'。当前 PC 只读。'}
          </Text>
        </View>
        <View class="shrink-0 flex-row flex-wrap items-center gap-2" style={{maxWidth:'100%'}}>
          <If when={req()?.handoffToPc}>
            {targetId=><Action variant="secondary" size={r.mobile?'md':'sm'} centered touch={r.mobile} label="前往目标 PC"
              onPress={()=>r.jumpToPeer(targetId())}/>}
          </If>
          <Action variant="primary" size={r.mobile?'md':'sm'} centered touch={r.mobile}
            busy={r.actionBusy('handoff-reclaim')} busyLabel="正在迁回"
            label={r.isRemotePeer?'迁回当前 PC':'迁回本机'}
            onPress={()=>void r.reclaimSession()}/>
        </View>
      </View>
    </If>

    <If when={isDesktopEmpty()} else={
      <>
        <If when={isMobileEmpty()} else={
        <View class="flex-1 flex-col relative" style={{minHeight:0}}>
          <Each of={[r.draftKey()]} key={session=>session}>{session=>renderThread(session())}</Each>
        </View>
        }>
          <View class="flex-1 items-center justify-center px-6 overflow-hidden"
            style={{minHeight:0,paddingTop:topOffset(),paddingBottom:composerDockHeight()}}>
            <If when={windowSize().height-topOffset()-composerDockHeight()>156}><AgentWelcome size={76}/></If>
            <Text role="header" accessibilityLevel={2} class={`${typeClass.display} text-foreground text-center`}>
              {emptyTitle()}
            </Text>
          </View>
        </If>
        <View testID="floating-composer-dock" class="absolute" {...drop.refs}
          onLayout={onComposerDockLayout}
          style={{left:0,right:0,bottom:0,zIndex:16,pointerEvents:'box-none'}}>
          <View accessible={false} class="absolute" style={{
            top:-floatingBottomFadeTail,
            left:0,
            right:0,
            bottom:0,
            pointerEvents:'none',
            ...floatingBottomBackdropSurface({mobile:r.mobile})
          }}/>
          <If when={!!matchKey()}>
            <View testID="thread-search"
              class={r.mobile
                ? 'flex-row items-center gap-2 pl-3 pr-1 py-1'
                : 'flex-row items-center gap-2 rounded-xl bg-card border border-border pl-3 pr-1 py-1'}
              style={{
                marginHorizontal:gutter(),
                ...(r.mobile?mobileMinimalCardSurface({radius:14}):{})
              }}>
              <View class="shrink-0"><Glyph name="search" size={14} tone="muted"/></View>
              <Text class={`flex-1 ${captionClass}`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{r.messageSearch().join(' ')}</Text>
              <Text class={`shrink-0 ${captionClass}`} style={tabular}>{(matchIndex()+1)+' / '+searchKeys().length}</Text>
              <If when={searchKeys().length>1}>
                <IconButton size="sm" touch={r.mobile} icon="chevronUp" label="上一条匹配消息" onPress={()=>moveMatch(-1)}/>
                <IconButton size="sm" touch={r.mobile} icon="chevronDown" label="下一条匹配消息" onPress={()=>moveMatch(1)}/>
              </If>
              <IconButton size="sm" touch={r.mobile} icon="close" label="关闭消息定位" onPress={()=>r.messageSearch.set([])}/>
            </View>
          </If>
          <RepoComposer repo={r} compact={p.compact} gutter={gutter} dragOver={drop.dragOver}
            floating
            taskDrawer={<Each of={work().length?[r.draftKey()]:[]} key={session=>session}>{()=><TaskDrawer/>}</Each>}
            bottomInset={composerBottomInset}
            agentSheetOpen={p.mobileAgentSheetOpen}
            optionsSheetOpen={p.mobileOptionsSheetOpen}
            autoFocusRequest={autoFocusRequest}
            onPreview={p.onPreview} autoFocusBlocked={p.autoFocusBlocked}
            onAutoFocusHandled={handleAutoFocusHandled}
            selectedOptions={selectedOptions}
            onRestoreOptions={selection=>picked.set(selection)}
            onRemoveOption={removeOption}
            onClearOptions={()=>picked.set({key:'',options:[]})}
            onSending={handleSending}/>
        </View>
        <If when={!isMobileEmpty() && showScrollPill()}>
          <View testID="thread-scroll-pill" class="absolute items-center justify-center" style={{left:0,right:0,bottom:composerDockHeight()+space.md,zIndex:18,pointerEvents:'box-none'}}>
            <View style={reduceMotion()?undefined:{opacity:pillOpacity,transform:[{translateY:pillLift},{scale:pillScale}]}}>
              <If when={unread()>0} else={
                <IconButton round elevated size={r.mobile?'lg':'md'} touch={r.mobile} icon="down" tone="default"
                  label="回到底部" onPress={()=>{hapticImpact('light');scrollToBottom();}}/>
              }>
                <PillButton elevated touch={r.mobile} icon="down"
                  label={'查看最新回复 ('+unread()+')'}
                  onPress={()=>{hapticImpact('light');scrollToBottom();}}/>
              </If>
            </View>
          </View>
        </If>
      </>
    }>
      <View class="flex-1 justify-end items-center pb-5" style={{paddingHorizontal:gutter(),paddingTop:topOffset()}}>
        <If when={windowSize().height>520}><AgentWelcome size={windowSize().height>720?108:76}/></If>
        <Text role="header" accessibilityLevel={2} class={`${typeClass.display} text-foreground`} style={{textAlign:'center'}}>
          {emptyTitle()}
        </Text>
      </View>
      <View {...drop.refs}>
        <RepoComposer repo={r} compact={p.compact} gutter={gutter} centered={()=>true} dragOver={drop.dragOver}
          agentSheetOpen={p.mobileAgentSheetOpen}
          optionsSheetOpen={p.mobileOptionsSheetOpen}
          autoFocusRequest={autoFocusRequest}
          onPreview={p.onPreview} autoFocusBlocked={p.autoFocusBlocked}
          onAutoFocusHandled={handleAutoFocusHandled}/>
      </View>
      <View testID="repo-empty-spacer" class="flex-1"/>
    </If>

    <DiscussionModal detail={viewedDiscussion} compact={()=>p.compact() || !!r.mobile} repo={r} onPreview={p.onPreview} onClose={()=>viewedDiscussion.set(null)}/>
  </View>;
}
