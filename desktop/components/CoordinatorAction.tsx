import {batch,computed,linkedSignal,platform,Text,View} from 'nsh';
import {Action,color,hapticImpact,IconButton,layoutSpace,mobileMinimalCardSurface,StatusDot,tabular,typeClass,type ActionVariant,type ControlSize,type SymbolName} from '../../shared/ui';
import {
  canResumeCandidate,canResumeRequirement,canWakeSleepingTask,getTaskSpec,
  isControlAction,isRequirementHandedOff,isTaskAction,isTaskActive,isTaskSleeping,reviewBlocksMerge,shouldDemoteCandidateDelivery,skipFullVerificationOf,
  type RepoStore,type Requirement,type TaskRow
} from '../store/repoStore';

const waits={
  resume:'正在继续执行',pause:'正在暂停',stop:'正在停止',start:'正在启动开发',
  'stop-task':'正在停止任务','wake-task':'正在唤醒',retry:'正在重试任务','new-task-session':'正在新建执行会话',verify:'正在验证候选',
  simplify:'正在简化候选',review:'正在启动审查','stop-review':'正在停止审查',
  merge:'正在合并到分支',rebase:'正在重建候选',resolve:'正在重试解决冲突'
};

export function CoordinatorAction(p:{repo:RepoStore;action:keyof typeof waits;task?:TaskRow;label:string;hint?:string;variant?:ActionVariant;size?:ControlSize;icon?:SymbolName;leadingIcon?:SymbolName;iconOnly?:boolean;disabled?:boolean;running?:boolean;centered?:boolean;touch?:boolean;compact?:boolean;fullWidth?:boolean}){
  const stopping=()=>p.action==='stop' && !!p.repo.selectedRequirement()?.stopping;
  const control=()=>isControlAction(p.action);
  const chip=()=>p.variant==='chip' || p.variant==='danger-chip';
  const isDisabled=()=>p.disabled || stopping() || (isTaskAction(p.action)
    ? !p.repo.canRunTaskAction(p.action,p.task)
    : control()?p.repo.readOnly():p.repo.busy());
  const isBusy=()=>p.running || stopping() || p.repo.actionBusy(p.action,p.repo.activeRepo(),p.repo.requirement(),p.task?.id);
  const busyLabel=()=>{
    if(p.action==='retry' && p.task?.state==='resume_failed')return '正在恢复任务';
    if(p.action==='new-task-session' && p.task){
      const mode=getTaskSpec(p.task).workspace;
      if(mode==='worktree')return '正在新建工作区';
      if(mode==='readonly')return '正在以只读方式重做';
    }
    return waits[p.action];
  };
  const run=()=>{
    if(isDisabled() || isBusy())return;
    if(p.action==='stop' || p.action==='stop-task' || p.action==='stop-review')hapticImpact('medium');
    else if(p.action==='merge' || p.action==='start' || p.action==='wake-task')hapticImpact('light');
    void p.repo.sendCoordinator(p.action,'',p.task?.id);
  };
  return <If when={p.iconOnly?p.icon:undefined} else={
    <Action size={p.size??(chip()?'sm':'md')} shape={chip()?'default':'card'} label={p.label} hint={p.hint} variant={p.variant} icon={p.icon} leadingIcon={p.leadingIcon}
      centered={p.centered} touch={p.touch??p.repo.mobile} compact={p.compact} fullWidth={p.fullWidth}
      disabled={isDisabled()} busy={isBusy()} busyLabel={busyLabel()}
      onPress={run}/>
  }>
    {icon=><IconButton icon={icon()} label={p.label} hint={p.hint??p.label}
      size={p.size??'sm'} compact={p.compact} touch={p.touch??p.repo.mobile}
      danger={p.variant==='danger' || p.variant==='danger-chip'}
      disabled={isDisabled()} busy={isBusy()} onPress={run}/>}
  </If>;
}

export const cardActionRow=`flex-row flex-wrap items-center ${layoutSpace.inlineGap} pt-1`;

export function TaskActions(p:{repo:RepoStore;task:TaskRow;touch:boolean;detail?:boolean;compact?:boolean;hideStop?:boolean;inlineCompact?:boolean}){
  const r=p.repo;
  const stop=()=>!p.hideStop && isTaskActive(p.task.state);
  const wake=()=>!p.detail && !r.readOnly() && canWakeSleepingTask(p.task,r.selectedRequirement());
  const retry=()=>['failed','stopped'].includes(p.task.state);
  const recover=()=>p.task.state==='resume_failed';
  const inlineChip=()=>!!p.inlineCompact && !p.detail && !recover();
  const inlineRecover=()=>!!p.inlineCompact && !p.detail && recover();
  const size=()=>p.detail?(p.touch?'lg':'md'):(p.touch?'md':'sm');
  const workspace=computed(()=>getTaskSpec(p.task).workspace);
  const redoLabel=()=>workspace()==='direct'?'新建执行会话重做':workspace()==='readonly'?'在当前目录只读重做':'新建工作区重做';
  const followUp=()=>{
    if(r.taskAccessIssue(p.task))return;
    hapticImpact('light');
    batch(()=>{
      r.selectDraftTask(p.task);
      if(p.compact)r.closeInspector();
    });
    if(!r.mobile)r.focusComposer();
  };
  return <If when={!!p.task.enabled && (p.detail || stop() || wake() || retry() || recover())}>
    <If when={p.detail}>
      <TaskActionFeedback repo={r} task={p.task}/>
    </If>
    <If when={inlineRecover()} else={
      <View class={p.detail?cardActionRow:inlineChip()?'flex-row items-center gap-1':`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`}
        style={{minWidth:0,maxWidth:'100%',flexShrink:inlineChip()?0:undefined}}>
        <If when={wake()}>
          <CoordinatorAction repo={r} action="wake-task" task={p.task} variant="tonal" size={size()} compact={inlineChip() && !p.touch}
            centered touch={p.touch} label="唤醒"/>
        </If>
        <If when={stop()}>
          <CoordinatorAction repo={r} action="stop-task" task={p.task} variant="danger"
            iconOnly={!p.detail} icon={p.detail?undefined:'stop'} size={p.detail?size():'sm'} compact={!p.detail && !p.touch}
            centered={p.touch} touch={p.touch} fullWidth={p.detail && p.touch} label="停止此任务"/>
        </If>
        <If when={retry() || recover()}>
          <CoordinatorAction repo={r} action="retry" task={p.task}
            variant={inlineChip()?(p.touch?'tonal':'chip'):recover() && !p.detail?'tonal':'primary'}
            size={size()} centered={p.touch || !p.detail} touch={p.touch} fullWidth={p.detail && p.touch} compact={inlineChip() && !p.touch}
            label={recover()?'恢复任务':p.detail?'重试此任务':'重试'}/>
        </If>
        <If when={recover()}>
          <CoordinatorAction repo={r} action="new-task-session" task={p.task} variant="secondary" label={redoLabel()}
            size={size()} centered={p.touch || !p.detail} touch={p.touch} fullWidth={p.detail && p.touch}/>
        </If>
        <If when={p.detail && !r.readOnly()}>
          <Action variant="secondary" leadingIcon="chat" size={size()} centered={p.touch} touch={p.touch} fullWidth={p.touch}
            label="追问此任务" hint={'在会话输入区追问'+getTaskSpec(p.task).title} selected={r.draftTask()?.id===p.task.id}
            disabled={!!r.taskAccessIssue(p.task)} onPress={followUp}/>
        </If>
      </View>
    }>
      <View class={cardActionRow} style={{minWidth:0,maxWidth:'100%',width:'100%'}}>
        <View style={{flexGrow:2,flexShrink:1,minWidth:96}}>
          <CoordinatorAction repo={r} action="retry" task={p.task} variant="tonal" size="md" centered touch={p.touch} fullWidth label="恢复任务"/>
        </View>
        <View style={{flexGrow:3,flexShrink:1,minWidth:148}}>
          <CoordinatorAction repo={r} action="new-task-session" task={p.task} variant="secondary" size="md" centered touch={p.touch} fullWidth label={redoLabel()}/>
        </View>
      </View>
    </If>
  </If>;
}

function TaskActionFeedback(p:{repo:RepoStore;task:TaskRow}){
  const r=p.repo;
  const issue=()=>r.taskAccessIssue(p.task);
  const directRedo=()=>!issue() && p.task.state==='resume_failed' && getTaskSpec(p.task).workspace==='direct';
  const message=()=>r.taskActionError()?.message.trim()??'';
  const expanded=linkedSignal(()=>{void r.taskActionError();return false;});
  const refreshing=linkedSignal(()=>{void r.taskActionError();return false;});
  const refresh=async()=>{
    const error=r.taskActionError();
    if(!error || refreshing() || r.disconnected())return;
    refreshing.set(true);
    try{
      await r.refresh(r.activeRepo());
    }finally{
      if(error===r.taskActionError())refreshing.set(false);
    }
  };
  const summary=computed(()=>message().split(/\r?\n/,1)[0].slice(0,120));
  const actionLabel=()=>({
    'wake-task':'唤醒','stop-task':'停止',retry:p.task.state==='resume_failed'?'恢复':'重试','new-task-session':'重做'
  });
  return <>
    <If when={issue()}>{reason=>
      <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-muted-foreground`}>{reason()}</Text>
    }</If>
    <If when={directRedo()}>
      <Text class={`${typeClass.caption} text-warning`}>重做仍会直接修改当前工作区。之后回滚只能恢复到本次重做前的文件状态。</Text>
    </If>
    <If when={r.taskActionError()}>{error=><View class="gap-1">
      <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`} style={{userSelect:'text'}}>
        {actionLabel()[error().action]+'任务失败。'+(expanded()?message():summary())}
      </Text>
      <Text class={`${typeClass.caption} text-muted-foreground`}>请核对任务状态后重试。</Text>
      <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`}>
        <Action variant="secondary" size={r.mobile?'lg':'sm'} touch={r.mobile} label="刷新任务状态"
          disabled={r.disconnected()} busy={refreshing()} busyLabel="正在刷新" onPress={()=>void refresh()}/>
        <If when={summary()!==message()}>
          <Action variant="subtle" size={r.mobile?'lg':'sm'} touch={r.mobile} expanded={expanded()}
            label={expanded()?'收起错误原文':'查看错误原文'} onPress={()=>expanded.set(!expanded())}/>
        </If>
      </View>
    </View>}</If>
  </>;
}

type CandidateButton={
  action:'resume'|'verify'|'merge'|'resolve';
  label:string;
  disabled?:boolean;
};

export function CandidateActions(p:{
  repo:RepoStore;
  delivery:'merge'|null;
  conflict:boolean;
  commitWorkspace:boolean;
  expanded:boolean;
  reviewSelected:boolean;
}){
  const r=p.repo;
  const req=r.selectedRequirement;
  const execution=()=>req()?.executionState??req()?.state;
  const interrupted=()=>req()?.state==='delivery_interrupted' || execution()==='delivery_interrupted';
  const ready=()=>req()?.state==='artifact_ready' && execution()==='artifact_ready' && !!req()?.candidate;
  const lead=computed<CandidateButton|null>(()=>{
    const current=req();
    if(!current)return null;
    if(p.conflict)return {action:'resolve',label:'重试解决冲突'};
    if(interrupted())return {action:'resume',label:'核对并恢复',disabled:!current.candidate || r.disconnected() || r.discussing()};
    if(execution()==='stopped' && canResumeCandidate(current,r.enabledSessionTasks())){
      return {action:'resume',label:current.candidate?'继续处理候选':'继续生成候选',
        disabled:!!current.stopping || r.disconnected() || r.discussing()};
    }
    if(current.state==='failed' && current.candidate)return {action:'verify',label:'重试验证'};
    if(!ready() || (p.delivery!=='merge' && !reviewBlocksMerge(current)))return null;
    return {action:'merge',label:skipFullVerificationOf(current)?'跳过全量测试并合并':'合并到分支',disabled:p.delivery!=='merge'};
  });
  const demoteMerge=()=>shouldDemoteCandidateDelivery(req(),p.expanded && p.reviewSelected);
  return <If when={p.commitWorkspace} else={
    <If when={lead()}>{item=>
      <CoordinatorAction repo={r} action={item().action} label={item().label}
        disabled={item().disabled} size={r.mobile?'lg':'md'} centered
        variant={item().action==='merge' && demoteMerge()?'secondary':'primary'}/>
    }</If>
  }>
    <Action testID={p.expanded?'candidate-commit-workspace':'candidate-collapsed-commit-workspace'}
      variant="primary" size={r.mobile?'lg':'md'} touch={r.mobile} centered
      leadingIcon="check" label="提交本地改动" disabled={r.busy()}
      busy={r.actionBusy('commit-workspace')} busyLabel="正在提交改动"
      onPress={()=>r.openCommitWorkspaceDialog({allowMergeCandidate:true})}/>
  </If>;
}

export type RestartSleepingRecoveryState={
  visible:boolean;
  sleepingCount:number;
  stoppedCount:number;
  canResume:boolean;
  title:string;
  description:string;
  actionLabel:string;
};

const EMPTY_RESTART_SLEEPING_RECOVERY:RestartSleepingRecoveryState={
  visible:false,
  sleepingCount:0,
  stoppedCount:0,
  canResume:false,
  title:'',
  description:'',
  actionLabel:'一键继续执行'
};

export function getRestartSleepingRecoveryState(
  req:Requirement|undefined,
  tasks:readonly TaskRow[],
  options?:{readOnly?:boolean}
):RestartSleepingRecoveryState{
  if(!req || isRequirementHandedOff(req)){
    return EMPTY_RESTART_SLEEPING_RECOVERY;
  }
  const exec=req.executionState??req.state;
  if(
    req.restartSleepingRecovery===false
    || (req.restartSleepingRecovery!==true && (exec!=='stopped' || req.state!=='stopped'))
    || (typeof req.sleepingCount==='number' && req.sleepingCount<=0)
  ){
    return EMPTY_RESTART_SLEEPING_RECOVERY;
  }
  const enabled:TaskRow[]=[];
  let sleepingFromTasks=0;
  let stoppedCount=0;
  for(const t of tasks){
    if(t.requirement!==req.id || !t.enabled)continue;
    enabled.push(t);
    if(isTaskSleeping(t.state))sleepingFromTasks++;
    else if(t.state==='stopped')stoppedCount++;
  }
  const sleepingCount=typeof req.sleepingCount==='number'?req.sleepingCount:sleepingFromTasks;
  if(sleepingCount<=0){
    return EMPTY_RESTART_SLEEPING_RECOVERY;
  }
  const canResume=!options?.readOnly && canResumeRequirement(req,enabled);
  const title=`重启后有 ${sleepingCount} 个任务保持休眠`;
  const description=stoppedCount>0
    ? `重启中断了 ${stoppedCount} 个任务，${sleepingCount} 个休眠任务已保留。点击继续执行将恢复会话并检查唤醒。`
    : `会话已停止，${sleepingCount} 个休眠任务已保留。点击继续执行将恢复会话并检查唤醒。`;
  return {
    visible:true,
    sleepingCount,
    stoppedCount,
    canResume,
    title,
    description,
    actionLabel:'一键继续执行'
  };
}

function restartSleepingCardSurface(mobileGlass?:boolean){
  if(mobileGlass || !platform.desktop){
    return {
      ...mobileMinimalCardSurface({tone:'muted',radius:16}),
      backgroundColor:color.tintWarning,
      borderWidth:1,
      borderColor:color.tintWarningBorder
    };
  }
  return {borderWidth:1,borderColor:color.tintWarningBorder};
}

export function RestartSleepingRecoveryBanner(p:{repo:RepoStore;compact?:boolean;mobileGlass?:boolean}){
  const r=p.repo;
  const recovery=computed(()=>getRestartSleepingRecoveryState(
    r.selectedRequirement(),
    r.enabledSessionTasks(),
    {readOnly:r.readOnly()}
  ));
  const cardClass=()=>`${layoutSpace.rowPad} gap-2 `+(p.mobileGlass || !platform.desktop
    ? ''
    : 'rounded-[10px] bg-warning/10');
  const resumeDisabled=()=>!!r.selectedRequirement()?.stopping || r.disconnected() || r.discussing();

  return <If when={recovery().visible}>
    <View testID="restart-sleeping-recovery-banner" accessibilityLiveRegion="polite" class={cardClass()} style={restartSleepingCardSurface(p.mobileGlass)}>
      <View class="flex-row items-center gap-2" style={{minWidth:0}}>
        <View style={{flexShrink:0}}><StatusDot tone="warning" activity="waiting"/></View>
        <Text class={`flex-1 ${typeClass.caption} font-semibold text-warning`} style={{minWidth:0,...tabular}}>
          {recovery().title}
        </Text>
      </View>
      <Text testID="restart-sleeping-recovery-desc" class={`${typeClass.caption} text-foreground/90`} style={{userSelect:'text',...tabular}}>
        {recovery().description}
      </Text>
      <If when={!recovery().canResume && !r.readOnly()}>
        <Text class={`${typeClass.caption} text-foreground`}>
          请先处理下方需要恢复的任务，再继续执行。
        </Text>
      </If>
      <View class="flex-row flex-wrap items-center gap-2">
        <If when={recovery().canResume}>
          <View testID="restart-sleeping-recovery-resume">
            <CoordinatorAction repo={r} action="resume" variant="primary" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile}
              disabled={resumeDisabled()} label={recovery().actionLabel}/>
          </View>
        </If>
        <Action variant="secondary" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="查看公告板"
          onPress={()=>r.openBoardInspector()}/>
      </View>
    </View>
  </If>;
}
