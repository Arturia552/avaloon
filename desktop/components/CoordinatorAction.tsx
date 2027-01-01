import {computed,platform,Text,View} from 'nsh';
import {Action,color,hapticImpact,IconButton,layoutSpace,mobileMinimalCardSurface,StatusDot,tabular,typeClass,type ActionVariant,type ControlSize,type SymbolName} from '../../shared/ui';
import {
  canResumeCandidate,canResumeRequirement,canReviewCandidate,canSimplifyCandidate,canWakeSleepingTask,
  isControlAction,isRequirementHandedOff,isTaskActive,isTaskSleeping,shouldDemoteCandidateDelivery,skipFullVerificationOf,visibleCandidateReview,
  type RepoStore,type Requirement,type TaskRow
} from '../store/repoStore';

const waits={
  resume:'正在继续执行',pause:'正在暂停',stop:'正在停止',start:'正在启动开发',
  'stop-task':'正在停止任务',retry:'正在重试任务','new-task-session':'正在新建工作区',verify:'正在验证候选',
  simplify:'正在简化候选',review:'正在启动审查','stop-review':'正在停止审查',
  merge:'正在合并到分支',rebase:'正在重建候选',resolve:'正在重试解决冲突'
};

export function CoordinatorAction(p:{repo:RepoStore;action:keyof typeof waits;task?:string;label:string;hint?:string;variant?:ActionVariant;size?:ControlSize;icon?:SymbolName;leadingIcon?:SymbolName;iconOnly?:boolean;disabled?:boolean;running?:boolean;centered?:boolean;touch?:boolean;compact?:boolean;fullWidth?:boolean}){
  const stopping=()=>p.action==='stop' && !!p.repo.selectedRequirement()?.stopping;
  const control=()=>isControlAction(p.action);
  const chip=()=>p.variant==='chip' || p.variant==='danger-chip';
  const isDisabled=()=>(control()?p.repo.readOnly():p.repo.busy()) || stopping() || p.disabled;
  const isBusy=()=>p.running || stopping() || p.repo.actionBusy(p.action,p.repo.activeRepo(),p.repo.requirement(),p.task);
  const run=()=>{
    if(p.action==='stop' || p.action==='stop-task' || p.action==='stop-review')hapticImpact('medium');
    else if(p.action==='merge' || p.action==='start')hapticImpact('light');
    void p.repo.sendCoordinator(p.action,'',p.task);
  };
  return <If when={p.iconOnly?p.icon:undefined} else={
    <Action size={p.size??(chip()?'sm':'md')} shape={chip()?'default':'card'} label={p.label} hint={p.hint} variant={p.variant} icon={p.icon} leadingIcon={p.leadingIcon}
      centered={p.centered} touch={p.touch??p.repo.mobile} compact={p.compact} fullWidth={p.fullWidth}
      disabled={isDisabled()} busy={isBusy()} busyLabel={waits[p.action]}
      onPress={run}/>
  }>
    {icon=><IconButton icon={icon()} label={p.label} hint={p.hint??p.label}
      size={p.size??'sm'} compact={p.compact} touch={p.touch??p.repo.mobile}
      danger={p.variant==='danger' || p.variant==='danger-chip'}
      disabled={isDisabled()} busy={isBusy()} onPress={run}/>}
  </If>;
}

export const cardActionRow=`flex-row flex-wrap items-center ${layoutSpace.inlineGap} pt-1`;

export function TaskActions(p:{repo:RepoStore;task:TaskRow;touch:boolean;detail?:boolean;inlineCompact?:boolean}){
  const stop=()=>isTaskActive(p.task.state);
  const wake=()=>!p.detail && !p.repo.readOnly() && canWakeSleepingTask(p.task,p.repo.selectedRequirement());
  const retry=()=>['failed','stopped'].includes(p.task.state);
  const recover=()=>p.task.state==='resume_failed';
  const wakeBusy=()=>p.repo.actionBusy('wake-task',p.repo.activeRepo(),p.repo.requirement(),p.task.id);
  const inlineChip=()=>!!p.inlineCompact && !p.detail && !recover();
  const inlineRecover=()=>!!p.inlineCompact && !p.detail && recover();
  return <If when={!!p.task.enabled && (stop() || wake() || retry() || recover())}>
    <If when={inlineChip()} else={
      <If when={inlineRecover()} else={
        <View class={p.detail?cardActionRow:`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{minWidth:0,maxWidth:'100%',width:p.inlineCompact?'100%':undefined}}>
          <If when={wake()}>
            <Action variant="tonal" size={p.touch?'md':'sm'} centered={p.touch || !p.detail} touch={p.touch}
              label="唤醒" busy={wakeBusy()} busyLabel="唤醒中"
              onPress={()=>{hapticImpact('light');void p.repo.wakeTask(p.task.id);}}/>
          </If>
          <If when={stop()}>
            <If when={p.detail} else={
              <CoordinatorAction repo={p.repo} action="stop-task" task={p.task.id} variant="danger"
                iconOnly icon="stop" size="sm" compact={!p.touch} touch={p.touch}
                label="停止此任务"/>
            }>
              <CoordinatorAction repo={p.repo} action="stop-task" task={p.task.id} variant="danger"
                size={p.touch?'lg':'md'} centered={p.touch} touch={p.touch} fullWidth={p.touch}
                label="停止此任务"/>
            </If>
          </If>
          <If when={retry() || recover()}>
            <CoordinatorAction repo={p.repo} action="retry" task={p.task.id} variant={recover() && !p.detail?'tonal':'primary'}
              size={p.detail?(p.touch?'lg':'md'):(p.touch?'md':'sm')} centered={p.touch || !p.detail} touch={p.touch} fullWidth={p.detail && p.touch}
              label={recover()?'恢复任务':p.detail?'重试此任务':'重试'}/>
          </If>
          <If when={recover()}>
            <CoordinatorAction repo={p.repo} action="new-task-session" task={p.task.id} variant="secondary"
              size={p.detail?(p.touch?'lg':'md'):(p.touch?'md':'sm')} centered={p.touch || !p.detail} touch={p.touch} fullWidth={p.detail && p.touch}
              label="新建工作区重做"/>
          </If>
        </View>
      }>
        <View class={cardActionRow} style={{minWidth:0,maxWidth:'100%',width:'100%'}}>
          <View style={{flexGrow:2,flexShrink:1,minWidth:96}}>
            <CoordinatorAction repo={p.repo} action="retry" task={p.task.id} variant="tonal" size="md" centered touch={p.touch} fullWidth label="恢复任务"/>
          </View>
          <View style={{flexGrow:3,flexShrink:1,minWidth:148}}>
            <CoordinatorAction repo={p.repo} action="new-task-session" task={p.task.id} variant="secondary" size="md" centered touch={p.touch} fullWidth label="新建工作区重做"/>
          </View>
        </View>
      </If>
    }>
      <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
        <If when={wake()}>
          <Action variant="tonal" size={p.touch?'md':'sm'} compact={!p.touch} centered touch={p.touch}
            label="唤醒" busy={wakeBusy()} busyLabel="唤醒中"
            onPress={()=>{hapticImpact('light');void p.repo.wakeTask(p.task.id);}}/>
        </If>
        <If when={stop()}>
          <CoordinatorAction repo={p.repo} action="stop-task" task={p.task.id} variant="danger"
            iconOnly icon="stop" size="sm" compact={!p.touch} touch={p.touch}
            label="停止此任务"/>
        </If>
        <If when={retry()}>
          <CoordinatorAction repo={p.repo} action="retry" task={p.task.id} variant={p.touch?'tonal':'chip'} size={p.touch?'md':'sm'} centered touch={p.touch} compact={!p.touch} label="重试"/>
        </If>
      </View>
    </If>
  </If>;
}

type CandidateAction='resume'|'verify'|'merge'|'simplify'|'review';
type CandidateButton={action:CandidateAction;label:string;disabled:boolean};
type CandidateLayout={lead:CandidateAction|null;leadItem:CandidateButton|null;secondary:CandidateButton[];items:CandidateButton[];demoteLead?:boolean};

export function CandidateActions(p:{repo:RepoStore;delivery:'merge'|null;touch:boolean;expanded?:boolean}){
  const req=p.repo.selectedRequirement;
  const running=computed<CandidateAction|null>(()=>{
    const current=req();
    if(!current || (current.executionState??current.state)!=='building')return null;
    let stages:string[];
    if(current.buildView!==undefined){
      stages=(current.buildView?.steps??[]).filter(step=>step.kind==='stage').map(step=>step.text);
      if(current.buildView?.stage)stages.push(current.buildView.stage);
    }else{
      const rows=(p.repo.snapshot()?.timeline??[]).filter(row=>row.requirement===current.id && !row.task && row.attempt?.startsWith('build:'));
      const attempt=current.candidateRun?'build:'+current.candidateRun:rows.at(-1)?.attempt;
      stages=rows.filter(row=>row.attempt===attempt && (row.event.kind==='stage' || row.event.kind==='delivery_reason')).map(row=>row.event.text??'');
    }
    if(stages.includes('正在简化候选'))return 'simplify';
    if(stages.includes('恢复候选') || stages.includes('恢复候选处理'))return 'resume';
    if(stages.includes('手动重验') || stages.includes('重新验证候选'))return 'verify';
    if(stages.includes('等待目标分支交付') || stages.includes('开始交付'))return 'merge';
    return null;
  });
  const layout=computed(():CandidateLayout=>{
    const current=req();
    if(!current)return {lead:null,leadItem:null,secondary:[],items:[]};
    const exec=current.executionState??current.state;
    const active=running();
    const skipMergeLabel=platform.os==='android'?'免验证并合并':'跳过验证并合并';
    const mergeLabel=skipFullVerificationOf(current)?skipMergeLabel:'合并到分支';
    if(exec==='building'){
      if(!active)return {lead:null,leadItem:null,secondary:[],items:[]};
      const label=active==='resume'
        ? (current.candidate?'继续处理候选':'继续生成候选')
        : active==='verify'?'重试验证':active==='simplify'?'简化改动':mergeLabel;
      const item:CandidateButton={action:active,label,disabled:true};
      return {lead:active,leadItem:item,secondary:[],items:[item]};
    }
    if(exec==='stopped' && canResumeCandidate(current,p.repo.enabledSessionTasks())){
      const item:CandidateButton={
        action:'resume',label:current.candidate?'继续处理候选':'继续生成候选',
        disabled:!!current.stopping || p.repo.disconnected() || p.repo.discussing()
      };
      return {lead:'resume',leadItem:item,secondary:[],items:[item]};
    }
    if(current.state==='delivery_interrupted' || exec==='delivery_interrupted'){
      const canRecover=!!current.candidate;
      const disabled=!canRecover || p.repo.disconnected() || p.repo.discussing();
      const resumeItem:CandidateButton={action:'resume',label:'核对并恢复',disabled};
      const verifyItem:CandidateButton={action:'verify',label:'重试验证',disabled};
      const items=[resumeItem,verifyItem];
      const lead:CandidateAction|null=canRecover?'resume':null;
      return {lead,leadItem:lead?resumeItem:null,secondary:lead?[verifyItem]:items,items};
    }
    if(current.state==='failed' && !!current.candidate){
      const item:CandidateButton={action:'verify',label:'重试验证',disabled:false};
      return {lead:'verify',leadItem:item,secondary:[],items:[item]};
    }
    if(current.state!=='artifact_ready' || exec!=='artifact_ready' || !current.candidate){
      return {lead:null,leadItem:null,secondary:[],items:[]};
    }
    const canSimplify=canSimplifyCandidate(current);
    const items:CandidateButton[]=[
      {action:'merge',label:mergeLabel,disabled:p.delivery!=='merge'},
      {action:'simplify',label:'简化改动',disabled:!canSimplify}
    ];
    if(!visibleCandidateReview(current)){
      const canReview=canReviewCandidate(current);
      items.push({action:'review',label:'AI 审查',disabled:!canReview});
    }
    const lead:CandidateAction|null=current.candidateReview?.status==='running'?'merge':p.delivery??(canSimplify?'simplify':null);
    const rank=(item:CandidateButton)=>item.action===lead?0:item.disabled?2:1;
    items.sort((a,b)=>rank(a)-rank(b));
    const leadItem=lead?items.find(item=>item.action===lead)??null:null;
    const secondary=leadItem?items.filter(item=>item.action!==lead):items;
    return {lead,leadItem,secondary,items,demoteLead:shouldDemoteCandidateDelivery(current,!!p.expanded)};
  });
  const isExpanded=()=>!!p.expanded;
  const demoteLead=()=>!!layout().demoteLead;
  const leadItems=computed(()=>{
    const item=layout().leadItem;
    return item?[item]:[];
  });
  const visibleItems=computed(()=>isExpanded()?layout().items:leadItems());
  const secondaryRows=computed(()=>{
    if(!isExpanded())return [] as CandidateButton[][];
    const rest=layout().secondary;
    const rows:CandidateButton[][]=[];
    for(let i=0;i<rest.length;i+=2)rows.push(rest.slice(i,i+2));
    return rows;
  });
  return <If when={visibleItems().length>0}>
    <If when={p.touch} else={
      <View class={cardActionRow} style={{minWidth:0}}>
        <Each of={visibleItems()} key={item=>item.action}>{item=>{
          const isLead=()=>item().action===layout().lead;
          return <CoordinatorAction repo={p.repo} action={item().action} label={item().label}
            disabled={!!running() || item().disabled} running={item().action===running()}
            variant={isLead() && !demoteLead()?'primary':'secondary'} size="md" touch={p.repo.mobile}/>;
        }}</Each>
      </View>
    }>
      <View class="gap-2 pt-1" style={{minWidth:0,width:'100%'}}>
        <Each of={leadItems()} key={item=>item.action}>{item=>
          <CoordinatorAction repo={p.repo} action={item().action} label={item().label}
            disabled={!!running() || item().disabled} running={item().action===running()}
            variant={demoteLead()?'secondary':'primary'} size={demoteLead() || !p.repo.mobile?'md':'lg'} centered touch={p.repo.mobile} fullWidth/>
        }</Each>
        <Each of={secondaryRows()} key={row=>row.map(item=>item.action).join(',')}>{row=>
          <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0,width:'100%'}}>
            <Each of={row()} key={item=>item.action}>{item=>
              <View class="flex-1" style={{minWidth:120}}>
                <CoordinatorAction repo={p.repo} action={item().action} label={item().label}
                  disabled={!!running() || item().disabled} running={item().action===running()}
                  variant="secondary" size="md" centered touch={p.repo.mobile} fullWidth/>
              </View>
            }</Each>
          </View>
        }</Each>
      </View>
    </If>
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
