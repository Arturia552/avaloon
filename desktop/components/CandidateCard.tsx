import {computed,fontScale,linkedSignal,platform,reduceMotion,signal,Text,View,type AnimatedValue,type ViewStyle} from 'nsh';
import {Button} from 'nsh/base';
import {activityTitle,isAgentOperation} from '../../shared/tasks';
import {
  Action,AppInput,AppProgress,AppScroll,Collapsible,EvidenceScanBeam,Glyph,IconButton,Spinner,StatusDot,Toolbar,
  captionClass,chatType,codeFont,color,focusRingClass,formatDuration,hapticImpact,hapticSelection,mobileControlMetrics,
  mobileMinimalCardSurface,pressTransition,softShadow,spring,tabular,tooltip,typeClass,type SemanticTone,type SymbolName
} from '../../shared/ui';
import {
  buildStepTitle,canRebaseCandidate,canResumeCandidate,canReviewCandidate,canSimplifyCandidate,canVerifyCandidate,candidateReviewLabel,
  deliveryGuidance,extractCandidateVisualEvidence,hasCandidateConflict,hasCandidateSynthesisFailure,isAwaitingMergeCommand,
  isRequirementHandedOff,parseDeliveryError,parseWorkspaceChanges,reqStateLabels,reviewBlocksMerge,uncommittedChangesHint,
  type AutoResolvedConflicts,type DiffSide,type RepoStore
} from '../store/repoStore';
import {CandidateActions,CoordinatorAction,SkipVerificationAndMerge} from './CoordinatorAction';
import {createCandidateReviewCard} from './CandidateReview';
import {CandidateVisualEvidence} from './CandidateVisualEvidence';
import {createSessionSettingsState} from './SessionSettingsPopover';
import type {OpenPreviewFn} from './AttachmentPreviewDialog';

const autoResolvedSourceLabels:Record<AutoResolvedConflicts['source'],string>={
  synthesis:'候选整合时',
  delivery:'交付合并时',
  rebase:'重建候选时'
};

function autoResolvedSummary(info:AutoResolvedConflicts){
  const prefix=autoResolvedSourceLabels[info.source]??'候选整合时';
  return `${prefix}已自动解决 ${info.paths.length} 个文件的冲突`;
}

function extractConflictPaths(raw:string,parsedConflicts:string[]):string[]{
  if(parsedConflicts.length)return parsedConflicts;
  const seen=new Set<string>();
  const out:string[]=[];
  for(const line of raw.split(/\r?\n/)){
    const m=line.match(/^CONFLICT\b.*?:\s+Merge conflict in\s+(.+)$/i);
    const path=m?.[1]?.trim().replace(/^['"]|['"]$/g,'');
    if(path && !seen.has(path)){seen.add(path);out.push(path);}
  }
  return out;
}

type CandidateToolId='rebase'|'simplify'|'review'|'verify'|'refresh';

const TOOL_META:Record<CandidateToolId,{label:string;busyLabel:string;icon:SymbolName}>={
  rebase:{label:'重建候选',busyLabel:'重建中',icon:'reuse'},
  simplify:{label:'简化改动',busyLabel:'简化中',icon:'skill'},
  review:{label:'AI 审查',busyLabel:'启动中',icon:'review'},
  verify:{label:'重试验证',busyLabel:'验证中',icon:'refresh'},
  refresh:{label:'刷新工作区',busyLabel:'刷新中',icon:'refresh'}
};

type CardNote={tone:'muted'|'warning'|'danger';text:string;isGuidance?:boolean};
type CardErrorBlock={title:string;hint:string;conflicts:string[];log:string;dismissible:boolean};

export function BranchShaPill(p:{branch?:string|null;sha?:string|null;prefixDot?:boolean}){
  const text=()=>{
    const b=p.branch?.trim()||'';
    const s=p.sha?p.sha.slice(0,7):'';
    return b && s?b+' · '+s:b||s;
  };
  return <If when={!!text()}>
    <If when={p.prefixDot} else={
      <View class="flex-row items-center gap-1" style={{maxWidth:'100%',minWidth:0,flexShrink:1}}>
        <View style={{flexShrink:0}}><Glyph name="branch" size={12} tone="muted" animate={false}/></View>
        <Text class={`${typeClass.micro} text-muted-foreground`}
          style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}
          accessibilityLabel={p.branch?'目标分支 '+text():text()}>{text()}</Text>
      </View>
    }>
      <View class="flex-row items-center gap-1 flex-1" style={{minWidth:0}}>
        <Text accessible={false} class={`${typeClass.micro} text-muted-foreground shrink-0`} style={{opacity:0.45}}>·</Text>
        <Text class={`${typeClass.micro} text-muted-foreground`}
          style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}
          accessibilityLabel={p.branch?'目标分支 '+text():text()}>{text()}</Text>
      </View>
    </If>
  </If>;
}

export type CandidateCardProps={
  repo:RepoStore;
  compact:boolean;
  now:()=>number;
  openDiff:(file?:string,line?:number,side?:DiffSide)=>void;
  onPreview?:OpenPreviewFn;
  milestoneScan?:string;
  deliveredCheckScale?:AnimatedValue;
};

function ConflictFiles(p:{
  paths:string[];
  resolved?:boolean;
  heading?:string;
  mobile:boolean;
  openDiff?:CandidateCardProps['openDiff'];
}){
  const label=()=>p.resolved?'已自动解决冲突的文件':'冲突文件';
  return <View testID={p.resolved?'candidate-auto-resolved-conflicts':undefined} class="gap-1" style={{minWidth:0}}>
    <Text class={p.resolved?`${typeClass.micro} font-medium text-warning`:`${typeClass.micro} font-medium text-muted-foreground`}
      style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
      {p.heading??label()}
    </Text>
    <View class="flex-row flex-wrap gap-1.5" style={{minWidth:0}}>
      <Each of={p.paths} key={path=>path}>{path=>
        <If when={!!p.openDiff} else={
          <View class="flex-row items-center gap-1 px-2 py-0.5 rounded-[6px] bg-card border border-border/70"
            style={{minHeight:p.mobile?mobileControlMetrics.sm.minHeight:26,minWidth:0,maxWidth:'100%'}}>
            <Text class={captionClass}
              style={{...codeFont,userSelect:'text',flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {path()}
            </Text>
          </View>
        }>
          <Button accessibilityLabel={'查看'+label()+' '+path()} tooltip={tooltip(path())} onPress={()=>p.openDiff?.(path())}
            class={`flex-row items-center gap-1 px-2 py-0.5 rounded-[6px] bg-card border border-border/70 hover:bg-hit active:bg-accent ${focusRingClass}`}
            style={{minHeight:p.mobile?mobileControlMetrics.sm.minHeight:26,minWidth:0,maxWidth:'100%',...pressTransition()}}>
            <View class="shrink-0"><Glyph name="fileDiff" size={12} tone="link" animate={false}/></View>
            <Text class={`${typeClass.caption} text-link`}
              style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {path()}
            </Text>
          </Button>
        </If>
      }</Each>
    </View>
  </View>;
}

export function CandidateCard(p:CandidateCardProps){
  const r=p.repo;
  const req=r.selectedRequirement;
  const build=r.selectedBuild;
  const stage=computed(()=>build()?.steps.findLast(s=>s.kind==='stage'));
  const rid=r.requirement;
  const cardKey=computed(()=>{
    const id=rid();
    if(!id)return '';
    const current=req();
    return `${id}\u0000${current?.candidate || current?.candidateRun || current?.candidateReview?.version || ''}`;
  });
  const detailsExpanded=computed(()=>r.candidateCardState(cardKey()).detailsExpanded);
  const setDetailsExpanded=(open:boolean)=>r.setCandidateCardState(cardKey(),{detailsExpanded:open});

  const work=r.enabledSessionTasks;
  const {execution,isDelivered,skipFullVerification}=createSessionSettingsState(r);
  const review=()=>req()?.candidateReview??null;
  const hasCandidate=()=>!!req()?.candidate;
  const isHandedOff=computed(()=>isRequirementHandedOff(req()));
  const isLocked=computed(()=>!isDelivered() && !isHandedOff() && (req()?.state==='planning' || req()?.state==='ready'));
  const isAwaitingMerge=computed(()=>isAwaitingMergeCommand(req()));
  const isStopped=computed(()=>!isDelivered() && !isHandedOff() && !isAwaitingMerge() && execution()==='stopped');
  const isPaused=computed(()=>!isDelivered() && !isHandedOff() && !isAwaitingMerge() && execution()==='paused');
  const isProcessing=computed(()=>!isDelivered() && !isHandedOff() && !isLocked() && (execution()==='building' || execution()==='delivering'));
  const hasConflict=computed(()=>hasCandidateConflict(req(),work()));
  const isSynthesisFailed=computed(()=>hasCandidateSynthesisFailure(req(),work()));
  const isVerifyFailed=computed(()=>!isHandedOff() && !hasConflict() && req()?.state==='failed' && execution()==='failed' && hasCandidate());
  const isDeliveryInterrupted=computed(()=>!isHandedOff() && (execution()==='delivery_interrupted' || req()?.state==='delivery_interrupted'));
  const guidance=computed(()=>deliveryGuidance(req(),r.repo()));
  const blocker=()=>guidance().blocker;
  const ready=computed(()=>!isDelivered() && !isHandedOff() && !isLocked() && req()?.state==='artifact_ready' && execution()==='artifact_ready' && hasCandidate());
  const manualConfirm=computed(()=>ready() && build()?.phase==='manual_confirm');
  const targetBranch=()=>build()?.targetBranch || req()?.branch;
  const progressValue=computed(()=>{
    const view=build();
    if(view?.phase!=='candidate_build')return;
    const {current,total}=view;
    if(current && total && current>0 && current<=total)return (current-1)*100/total;
  });
  const changes=computed(()=>parseWorkspaceChanges(r.repo()));
  const hasWorkspaceConflicts=computed(()=>changes().some(entry=>entry.status==='U'));
  const hasPromotedRefresh=computed(()=>ready() && (blocker()==='workspace_dirty' || blocker()==='branch_mismatch' || blocker()==='workspace_conflict'));
  const isReviewRunning=computed(()=>ready() && blocker()==='review_running');
  const isReviewSubmitting=computed(()=>ready() && blocker()==='review_submitting');

  const activeDeliveryErr=computed(()=>{
    if(isDelivered() || isProcessing() || isHandedOff() || isLocked())return null;
    const err=r.deliveryError();
    if(!err || err.requirement!==rid())return null;
    return parseDeliveryError(err.action,err.raw,err);
  });

  const autoResolved=computed<AutoResolvedConflicts|null>(()=>{
    const current=req();
    if(!current?.candidate || hasConflict())return null;
    const info=current.autoResolvedConflicts;
    if(!info || !Array.isArray(info.paths))return null;
    const seen=new Set<string>();
    const paths:string[]=[];
    for(const raw of info.paths){
      const path=typeof raw==='string'?raw.trim():'';
      if(path && !seen.has(path)){seen.add(path);paths.push(path);}
    }
    return paths.length?{source:info.source,paths}:null;
  });

  const conflictStep=computed(()=>{
    if(isDelivered() || autoResolved() || activeDeliveryErr()?.conflicts.length)return;
    return build()?.steps.findLast(s=>s.paths?.length);
  });

  const {
    review:visibleReview,
    findings:reviewFindings,
    hasSelection,
    submissionFailed:reviewSubmissionFailed,
    submitting:reviewSubmitting,
    canRetrySubmit,
    submit:submitReview,
    ReviewDetails
  }=createCandidateReviewCard(r);
  const evidence=computed(()=>extractCandidateVisualEvidence(req(),r.boardPosts()));

  const settledReqError=computed(()=>{
    if(isDelivered() || isProcessing() || isHandedOff() || isLocked())return '';
    const err=req()?.error?.trim()||'';
    if(!err)return '';
    return hasConflict() || isVerifyFailed() || isSynthesisFailed() || isDeliveryInterrupted() || ready()?err:'';
  });

  const buildStages=computed(()=>{
    const view=build();
    const stages=(view?.steps??[]).filter(step=>step.kind==='stage').map(step=>step.text.trim());
    const curStage=view?.stage?.trim();
    if(curStage && curStage!==stages.at(-1))stages.push(curStage);
    return stages;
  });
  const explicitBuildStage=computed(()=>buildStages().at(-1) || '');
  const stoppingCheck=computed(()=>['正在停止模块检查','正在停止全量测试'].includes(explicitBuildStage()));
  const skippedCheck=computed(()=>['已跳过模块检查','已跳过全量测试'].includes(explicitBuildStage()));
  const showProgress=computed(()=>execution()!=='building' || !skippedCheck());
  const skippedResult=computed(()=>{
    const stages=buildStages();
    const mod=stages.includes('已跳过模块检查');
    const full=stages.includes('已跳过全量测试');
    if(mod && full)return '已跳过模块检查与全量测试';
    return mod?'已跳过模块检查':full?'已跳过全量测试':'';
  });

  const progressReason=computed(()=>{
    if(!isProcessing() && !manualConfirm() && !hasConflict())return '';
    const reason=build()?.reason?.trim() || '';
    const reqErr=settledReqError();
    if(!reason || reason===reqErr)return '';
    const firstErrorLine=reqErr.split(/\r?\n/,1)[0].trim();
    if(firstErrorLine && reason===firstErrorLine)return '';
    return reason.length>120?reason.slice(0,120)+'...':reason;
  });
  const nextAction=computed(()=>{
    if(req()?.stopping || !!blocker() || activeDeliveryErr() || settledReqError())return '';
    if(manualConfirm())return build()?.next || '请核对改动后合并到目标分支。';
    if(!isProcessing() || stoppingCheck() || skippedCheck() || build()?.phase==='merge_rejected')return '';
    return build()?.next || (build()?.phase?'正在自动处理，无需操作。':'');
  });

  const errorBlock=computed<CardErrorBlock|null>(()=>{
    const deliveryErr=activeDeliveryErr();
    const raw=settledReqError();
    if(deliveryErr){
      const log=deliveryErr.detail || (raw && raw!==deliveryErr.title?raw:'');
      return {
        title:deliveryErr.title,
        hint:deliveryErr.hint,
        conflicts:deliveryErr.conflicts,
        log,
        dismissible:true
      };
    }
    if(!hasConflict() && !isVerifyFailed() && !isSynthesisFailed() && !isDeliveryInterrupted() && !raw)return null;
    const parsed=raw?parseDeliveryError(hasConflict()?'resolve':'merge',raw):null;
    const parsedConflicts=raw && hasConflict()?extractConflictPaths(raw,parsed?.conflicts??[]):[];
    const stepConflicts=conflictStep() && conflictStep()!.phase!=='conflict_resolved'?conflictStep()!.paths??[]:[];
    const conflicts=parsedConflicts.length?parsedConflicts:(hasConflict()?stepConflicts:[]);
    const lines=raw?raw.split(/\r?\n/).map(s=>s.trim()).filter(Boolean):[];
    const firstLine=(lines[0]??'').replace(/^Error:\s*/,'');
    let title=firstLine;
    if(!title){
      if(hasConflict())title=conflicts.length?`${conflicts.length} 个文件存在整合冲突`:'候选与目标分支存在整合冲突';
      else if(isVerifyFailed())title='候选验证未通过';
      else if(isSynthesisFailed())title='候选合成失败';
      else if(isDeliveryInterrupted())title='合并未能确认完成，需核对主分支状态';
      else title='候选处理异常';
    }
    const reason=hasConflict()?progressReason():'';
    const defaultHint=hasConflict()?(conflicts.length?'可展开查看冲突文件，或重试自动解决。':'可展开查看日志，或重试自动解决。'):'';
    const hint=reason && reason!==title?reason:defaultHint;
    const log=raw && (lines.length>1 || raw.length>90 || conflicts.length>0)?raw:'';
    return {title,hint,conflicts,log,dismissible:false};
  });

  const extraConflictStep=computed(()=>{
    const step=conflictStep();
    if(!step?.paths?.length)return null;
    if(errorBlock()?.conflicts.length)return null;
    return step;
  });

  const hasReadableReview=computed(()=>{
    const rev=visibleReview();
    if(!rev || rev.status==='running')return false;
    return reviewFindings().length>0 || !!rev.summary?.trim() || !!rev.error?.trim() || !!rev.submission;
  });

  const hasReadable=computed(()=>{
    if(isProcessing())return false;
    const err=errorBlock();
    return hasReadableReview()
      || evidence().items.length>0
      || !!autoResolved()
      || !!extraConflictStep()
      || !!err?.conflicts.length
      || !!err?.log;
  });
  const expanded=computed(()=>detailsExpanded() && hasReadable());

  const disclosureLabel=computed(()=>{
    if(expanded())return '收起';
    const err=errorBlock();
    const extraConflict=extraConflictStep();
    if(err?.conflicts.length)return `冲突文件 (${err.conflicts.length})`;
    if(extraConflict && extraConflict.phase!=='conflict_resolved')return `冲突文件 (${extraConflict.paths!.length})`;
    if(isDelivered())return '查看记录';
    const findingsCount=reviewFindings().length;
    if(findingsCount>0)return `审查建议 (${findingsCount})`;
    if(evidence().items.length>0)return `视觉证据 (${evidence().items.length})`;
    if(autoResolved())return `自动解冲突 (${autoResolved()!.paths.length})`;
    if(extraConflict?.phase==='conflict_resolved')return `自动解冲突 (${extraConflict.paths!.length})`;
    if(err?.log)return '查看日志';
    if(hasReadableReview())return '审查记录';
    return '查看详情';
  });

  // Inline merge verification command state
  const mergeCommandKey=computed(()=>JSON.stringify([rid(),req()?.question?.mergeCandidate,req()?.rev]));
  const mergeCommandDraft=signal({key:'',text:''});
  const testCommand=()=>mergeCommandDraft().key===mergeCommandKey()?mergeCommandDraft().text:'';
  const dirtyMergeHint=computed(()=>isAwaitingMerge()?uncommittedChangesHint(r.repo()):'');
  const mergePromptDisabled=()=>req()?.state==='planning' || reviewBlocksMerge(req()) || !!dirtyMergeHint();

  // Processing state (building / delivering)
  const deliveringStartedAt=linkedSignal(()=>{
    if(execution()!=='delivering')return 0;
    void cardKey();
    return Date.now();
  });
  const processingStartedAt=computed(()=>{
    if(execution()==='delivering')return build()?.startedAt || deliveringStartedAt();
    if(execution()!=='building')return 0;
    return build()?.startedAt??0;
  });
  const processingElapsedText=computed(()=>{
    if(!showProgress())return '';
    const start=processingStartedAt();
    return start>0?formatDuration(Math.max(0,p.now()-start),true):'';
  });
  const settledDurationText=computed(()=>{
    if(isProcessing() || isReviewRunning())return '';
    const duration=build()?.duration;
    return duration!=null?formatDuration(duration):'';
  });
  const processingTitle=computed(()=>{
    const rev=review();
    if(req()?.stopping)return '正在停止处理';
    if(execution()==='delivering')return '正在写入目标分支';
    const step=stage();
    if(step?.phase)return buildStepTitle(step);
    if(execution()==='building')return explicitBuildStage() || (rev?.status==='running'?candidateReviewLabel(rev):'正在整合改动');
    return reqStateLabels.building;
  });
  const processingStageText=computed(()=>{
    if(execution()==='delivering'){
      const curStage=build()?.stage?.trim()||'';
      if(curStage && curStage!==processingTitle())return curStage;
      const branch=targetBranch()?.trim();
      return branch?`正在写入 ${branch}，合并期间不可中断`:'正在写入目标分支，合并期间不可中断';
    }
    if(stoppingCheck() || skippedCheck())return '';
    let stepText='';
    const last=build()?.lastEvent;
    if(last && isAgentOperation(last.kind) && last.exit==null){
      stepText=last.command??last.text??'';
    }else if(last?.text && last.kind!=='stage'){
      const label=activityTitle(last.kind);
      if(label || last.kind==='reasoning')stepText=((label?label+' ':'')+last.text).replace(/\s+/g,' ').trim();
    }
    const rev=review();
    if(!stepText && rev?.status==='running' && rev.step?.trim())stepText=rev.step.trim();
    if(!stepText){
      const reason=progressReason();
      const next=nextAction();
      if(reason && next && reason!==next)stepText=`${reason} · ${next}`;
      else if(reason || next)stepText=reason || next;
    }
    if(!stepText){
      const branch=targetBranch()?.trim();
      stepText=branch?`基于目标分支 ${branch} 整合候选`:'正在整合候选改动';
    }
    return stepText;
  });
  const processingReasonNote=computed(()=>{
    if(!isProcessing())return '';
    const reason=progressReason();
    if(!reason)return '';
    const stageText=processingStageText();
    return stageText && stageText.includes(reason)?'':reason;
  });

  const reviewStartedAt=computed(()=>{
    const rev=review();
    return rev?.status==='running' && rev.startedAt?rev.startedAt:0;
  });
  const reviewBarText=computed(()=>{
    if(isReviewSubmitting()){
      const count=review()?.submission?.findingIds.length??0;
      return count>0?`正在处理 ${count} 个审查问题`:'正在处理审查问题';
    }
    const start=reviewStartedAt();
    const dur=start>0?formatDuration(Math.max(0,p.now()-start),true):'';
    return dur?`AI 审查中 · ${dur}`:'AI 审查中';
  });

  // Header tone & concise single-line title
  const headerTone=computed<SemanticTone>(()=>{
    if(isProcessing())return showProgress()?'primary':'warning';
    if(isDelivered())return 'success';
    if(isHandedOff() || isLocked())return 'muted';
    if(isAwaitingMerge())return 'warning';
    if(hasConflict() || isVerifyFailed() || isSynthesisFailed() || isDeliveryInterrupted())return 'danger';
    if(blocker()==='workspace_conflict')return 'danger';
    if(isPaused())return 'warning';
    if(isStopped())return 'muted';
    if(ready()){
      if(blocker()==='workspace_dirty' || blocker()==='branch_mismatch' || blocker()==='no_branch')return 'warning';
      if(activeDeliveryErr() || settledReqError())return 'warning';
      if(isReviewRunning() || isReviewSubmitting())return 'success';
      if(manualConfirm())return 'warning';
      return 'success';
    }
    return 'muted';
  });

  const title=computed(()=>{
    if(isDelivered())return execution()==='merged' || req()?.state==='merged'?'已合并到分支':'已应用到工作区';
    if(isHandedOff())return req()?.state==='handing_off'?'会话迁移中':'会话已迁移';
    if(isLocked())return '候选已保留';
    if(isProcessing())return processingTitle();
    if(isAwaitingMerge())return '待确认合并验证';
    if(hasConflict())return '候选整合冲突';
    if(isVerifyFailed())return '候选验证失败';
    if(isSynthesisFailed())return '候选合成失败';
    if(isDeliveryInterrupted())return '交付已中断';
    if(isPaused())return hasCandidate()?'候选处理已暂停':'候选生成已暂停';
    if(isStopped())return hasCandidate()?'候选处理已停止':'候选生成已停止';
    if(ready()){
      const b=blocker();
      if(b==='no_branch')return '候选暂不可合并';
      if(b==='branch_mismatch')return '目标分支不匹配';
      if(b==='workspace_conflict')return '工作区存在冲突';
      if(b==='workspace_dirty')return `有 ${changes().length} 项未提交改动`;
      if(activeDeliveryErr() || settledReqError())return '候选已保留';
      if(manualConfirm())return '等待人工确认交付';
      return '候选已就绪';
    }
    return reqStateLabels[execution()??''] || '候选已保留';
  });

  const noteInfo=computed<CardNote|null>(()=>{
    if(isProcessing() || isDelivered() || isAwaitingMerge())return null;
    if(isHandedOff()){
      const peer=r.resolvePeerName(req()?.handoffToPc || '其他 PC');
      return {
        tone:'muted',
        text:req()?.state==='handing_off'?`正在迁移至 ${peer}，当前设备暂不可操作。`:`已迁至 ${peer}，当前设备仅只读。`
      };
    }
    if(isLocked()){
      return {
        tone:'muted',
        text:req()?.state==='ready'?'待确认新执行计划，当前候选暂锁定。':'会话更新中，当前候选暂锁定。'
      };
    }
    if(ready() && guidance().reason){
      return {
        tone:blocker()==='workspace_conflict'?'danger':'warning',
        text:guidance().reason,
        isGuidance:true
      };
    }
    if(manualConfirm() && !isReviewRunning() && !isReviewSubmitting() && !activeDeliveryErr() && !settledReqError()){
      const reason=progressReason();
      const next=nextAction();
      const text=reason && next && reason!==next?`${reason} · ${next}`:(next || reason);
      if(text)return {tone:'warning',text};
    }
    return null;
  });

  const collapsedSummary=computed(()=>{
    if(isProcessing() || isAwaitingMerge())return '';
    const parts:string[]=[];
    const rev=visibleReview();
    if(rev && rev.status!=='running'){
      const count=reviewFindings().length;
      if(count>0)parts.push(isDelivered()?`审查 ${count} 项`:`${count} 项审查建议`);
      else if(rev.submission?.status==='submitted')parts.push(`已提交 ${rev.submission.findingIds.length} 项审查问题`);
      else if(rev.status==='succeeded')parts.push('AI 审查未发现问题');
      else if(rev.status==='failed')parts.push('AI 审查失败');
    }
    const evCount=evidence().items.length;
    if(evCount>0)parts.push(isDelivered()?`视觉证据 ${evCount} 张`:`${evCount} 张视觉证据`);
    const resolved=autoResolved();
    if(resolved)parts.push(isDelivered()?`已解冲突 ${resolved.paths.length} 处`:`已自动解冲突 ${resolved.paths.length} 处`);
    else if(extraConflictStep()?.phase==='conflict_resolved'){
      const count=extraConflictStep()!.paths!.length;
      parts.push(isDelivered()?`已解冲突 ${count} 处`:`已自动解冲突 ${count} 处`);
    }
    if(isDelivered() && skippedResult())parts.push(skippedResult());
    if(isDelivered() && r.mobile && settledDurationText())parts.push(`耗时 ${settledDurationText()}`);
    return parts.join(' · ');
  });

  const hasPrimaryAction=computed(()=>{
    const current=req();
    if(!current || isDelivered() || isHandedOff() || isLocked() || isProcessing() || isAwaitingMerge())return false;
    if(current.state==='deleting' || execution()==='deleting')return false;
    if(hasPromotedRefresh() || hasConflict() || isSynthesisFailed() || isDeliveryInterrupted())return true;
    if(canResumeCandidate(current,work()))return true;
    if(isVerifyFailed())return true;
    if(ready() && (guidance().primary==='merge' || isReviewRunning() || isReviewSubmitting()))return true;
    return false;
  });

  const hasReviewBar=computed(()=>
    !isProcessing() && !isDelivered() && !isHandedOff() && !isLocked() && !isAwaitingMerge()
    && (isReviewRunning() || isReviewSubmitting() || (ready() && reviewSubmissionFailed()))
  );

  // On mobile paused/stopped with candidate & no drawer: promote single 'verify' into main action row
  const mobilePromotedVerify=computed(()=>
    r.mobile
    && (isPaused() || isStopped())
    && canResumeCandidate(req(),work())
    && canVerifyCandidate(req())
    && !errorBlock()
    && !hasReadable()
    && !hasPromotedRefresh()
  );

  const visibleTools=computed<CandidateToolId[]>(()=>{
    if(isDelivered() || isHandedOff() || isLocked() || isProcessing() || hasConflict() || isSynthesisFailed())return [];
    const tools:CandidateToolId[]=[];
    if(canRebaseCandidate(req(),r.repo()))tools.push('rebase');
    if(ready() && !isReviewRunning() && !isReviewSubmitting() && canSimplifyCandidate(req()))tools.push('simplify');
    if(ready() && !visibleReview() && canReviewCandidate(req()))tools.push('review');
    if(canVerifyCandidate(req()) && !isVerifyFailed() && !mobilePromotedVerify())tools.push('verify');
    const allowRefresh=(ready() && !hasPromotedRefresh()) || (isAwaitingMerge() && !dirtyMergeHint());
    if(allowRefresh)tools.push('refresh');
    return tools;
  });

  const showDesktopHandoff=computed(()=>
    !r.mobile && !isDelivered() && !isHandedOff() && !isLocked() && !isProcessing()
    && !hasConflict() && !isSynthesisFailed() && r.canHandoff() && !r.sessionHandedOff()
  );
  const hasFooterTools=computed(()=>visibleTools().length>0 || showDesktopHandoff());

  // Desktop ultra-compact condition: fuse primary action directly into Header row (2 rows total)
  const desktopInlinePrimaryInHeader=computed(()=>
    !r.mobile
    && !p.compact
    && !isDelivered()
    && !isHandedOff()
    && !isLocked()
    && !isProcessing()
    && !isAwaitingMerge()
    && !hasReviewBar()
    && !noteInfo()
    && !errorBlock()
    && !hasReadable()
    && !hasPromotedRefresh()
    && hasPrimaryAction()
  );

  const inlineErrorEmbedsPrimary=computed(()=>
    !r.mobile
    && !p.compact
    && !!errorBlock()
    && !isAwaitingMerge()
    && !hasPromotedRefresh()
    && !hasReviewBar()
  );

  const showStandardRow=computed(()=>
    !isProcessing()
    && !isAwaitingMerge()
    && !hasReviewBar()
    && !desktopInlinePrimaryInHeader()
    && (!errorBlock() || hasPromotedRefresh())
  );

  const showMobileErrorDecisionRow=computed(()=>
    !!errorBlock()
    && !inlineErrorEmbedsPrimary()
    && !isAwaitingMerge()
    && !hasPromotedRefresh()
    && !hasReviewBar()
    && (hasReadable() || hasPrimaryAction())
  );

  const narrowStackDesktop=computed(()=>!r.mobile && p.compact && fontScale()>1.15);
  const canMerge=()=>ready() && guidance().primary==='merge';
  const showInlineSha=()=>hasCandidate() && (isDelivered() || !r.mobile || hasReadable());

  const noteToneClass=(tone:CardNote['tone'])=>
    tone==='danger'?`${typeClass.caption} text-destructive`
      :tone==='warning'?`${typeClass.caption} text-warning`
        :captionClass;

  const cardSurfaceStyle=():ViewStyle=>r.mobile
    ? mobileMinimalCardSurface({tone:isDelivered()?'muted':'default',radius:20})
    : {
      borderRadius:10,
      backgroundColor:isDelivered()?color.surfaceSubtle:color.paper,
      borderWidth:1,
      borderColor:color.line,
      ...(isDelivered()?{}:{boxShadow:softShadow()})
    };

  function runTool(toolId:CandidateToolId){
    if(toolId==='refresh'){
      hapticSelection();
      void r.refreshWorkspace();
      return;
    }
    hapticSelection();
    void r.sendCoordinator(toolId,'');
  }

  function isToolBusy(toolId:CandidateToolId){
    return toolId==='refresh'?r.actionBusy('refresh-workspace'):r.actionBusy(toolId);
  }

  function isToolDisabled(toolId:CandidateToolId){
    if(r.busy() || r.disconnected())return true;
    if(toolId==='verify')return !hasCandidate() || r.discussing();
    return false;
  }

  function renderDisclosureButton(compactStyle=false){
    return <If when={hasReadable()}>
      <Action
        variant={compactStyle?'ghost':r.mobile?'secondary':'ghost'}
        shape={!compactStyle && r.mobile?'card':'default'}
        size={compactStyle?'sm':'md'}
        compact={compactStyle && !r.mobile}
        centered
        touch={r.mobile}
        expanded={expanded()}
        trailingIcon={expanded()?'chevronUp':'chevronDown'}
        label={disclosureLabel()}
        hint={expanded()?'收起候选详情':'展开候选详情'}
        onPress={()=>setDetailsExpanded(!expanded())}/>
    </If>;
  }

  function renderPrimaryActions(fullWidth=false){
    return <CandidateActions
      repo={r}
      delivery={guidance().primary}
      blocker={blocker()}
      conflict={hasConflict()}
      expanded={expanded()}
      reviewSelected={hasSelection()}
      fullWidth={fullWidth}/>;
  }

  function renderDesktopTool(toolId:CandidateToolId){
    const meta=TOOL_META[toolId];
    if(toolId==='refresh'){
      return <Action variant="ghost" size="sm" compact centered leadingIcon={meta.icon}
        label={meta.label} busyLabel={meta.busyLabel}
        disabled={r.busy() || r.disconnected()} busy={r.actionBusy('refresh-workspace')}
        onPress={()=>void r.refreshWorkspace()}/>;
    }
    return <CoordinatorAction repo={r} action={toolId} variant="ghost" size="sm" compact centered
      leadingIcon={meta.icon} label={meta.label} busyLabel={meta.busyLabel}
      disabled={toolId==='verify'?(!hasCandidate() || r.disconnected() || r.discussing()):undefined}/>;
  }

  return <View testID="repo-delivery-card" style={{minWidth:0}}>
    <View class={r.mobile?'px-3.5 py-2.5':'px-3 py-2.5'}
      style={{minWidth:0,position:'relative',overflow:'hidden',...cardSurfaceStyle()}}>
      <If when={p.milestoneScan!==undefined}>
        <EvidenceScanBeam triggerKey={p.milestoneScan??''} tone="success"/>
      </If>

      <View class="gap-2" style={{minWidth:0}}>
        {/* ROW 1: Strict single-line status header */}
        <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
          <View class="flex-row items-center gap-1.5 flex-1" style={{minWidth:0}}>
            <If when={isDelivered()} else={
              <StatusDot tone={headerTone()} pulse={isProcessing() && showProgress()}/>
            }>
              <View style={{flexShrink:0,...(reduceMotion() || !p.deliveredCheckScale?{}:{transform:[{scale:p.deliveredCheckScale}]})}}>
                <Glyph name="check" size={14} tone="success"/>
              </View>
            </If>
            <Text class="text-foreground" accessibilityLiveRegion={isProcessing()?undefined:'polite'}
              style={{...chatType.role,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {title()}
            </Text>
            <BranchShaPill branch={targetBranch()} sha={showInlineSha()?req()?.candidate:null} prefixDot/>
          </View>
          <View class={`flex-row items-center ${r.mobile?'gap-1':'gap-1.5'} shrink-0`}>
            <If when={!r.mobile && !!settledDurationText()}>
              <Text class={`shrink-0 ${typeClass.micro} text-muted-foreground`} style={{...tabular,numberOfLines:1}}>
                {settledDurationText()}
              </Text>
            </If>
            <If when={!!build()?.steps.length}>
              <Action variant={r.mobile?'ghost':'chip'} size="sm" compact={!r.mobile} centered touch={r.mobile}
                label="详细日志" hint="在检查器中查看本次处理记录"
                onPress={()=>r.openInspector({kind:'tasks',buildLog:true},{replace:true})}/>
            </If>
            <If when={hasCandidate()}>
              <Action variant={r.mobile?'ghost':'chip'} size="sm" compact={!r.mobile} centered touch={r.mobile}
                leadingIcon="fileDiff" label="查看改动" hint={p.compact?undefined:'宽屏查看改动'}
                onPress={()=>p.openDiff()}/>
            </If>
            <If when={desktopInlinePrimaryInHeader()}>
              {renderPrimaryActions(false)}
            </If>
          </View>
        </View>

        {/* PROCESSING (building / delivering): 4px AppProgress + single-line stage & single timer */}
        <If when={isProcessing()}>
          <View class="gap-1.5" style={{minWidth:0}}>
            <If when={!!processingReasonNote()}>
              <Text class={captionClass} style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis',userSelect:'text'}}>
                {processingReasonNote()}
              </Text>
            </If>
            <If when={showProgress()}>
              <AppProgress value={progressValue()} indeterminate={progressValue()==null} tone="primary"
                accessibilityLabel={progressValue()==null?title():'已合成的任务比例'} class="w-full"/>
            </If>
            <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
              <View class="flex-row items-center gap-1.5 flex-1" style={{minWidth:0}}>
                <If when={!!processingStageText()}>
                  <Text class={captionClass} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {processingStageText()}
                  </Text>
                </If>
                <If when={!!processingElapsedText()}>
                  <Text class={`shrink-0 ${captionClass}`} style={{...tabular,opacity:0.85,numberOfLines:1}}>
                    {(processingStageText()?'· ':'')+processingElapsedText()}
                  </Text>
                </If>
              </View>
              <If when={execution()==='building'}>
                <View class="shrink-0">
                  <CoordinatorAction repo={r} action="stop" variant="danger-text" size="sm" compact={!r.mobile} centered
                    leadingIcon="stop" label="停止处理" busyLabel="正在停止" disabled={r.disconnected()}/>
                </View>
              </If>
            </View>
          </View>
        </If>

        {/* UNIFIED COMPACT ERROR BLOCK */}
        <If when={errorBlock()}>{err=>
          <View testID="repo-delivery-error"
            class={inlineErrorEmbedsPrimary()
              ?'px-2.5 py-2 flex-row items-center justify-between gap-2.5 rounded-[12px] bg-destructive/10'
              :'px-3 py-2 gap-1 rounded-[12px] bg-destructive/10'}
            style={{minWidth:0,borderWidth:1,borderColor:color.tintDangerBorder}}>
            <If when={inlineErrorEmbedsPrimary()} else={
              <View class="flex-row items-start justify-between gap-2" style={{minWidth:0}}>
                <View class="flex-1 gap-0.5" style={{minWidth:0}}>
                  <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}
                    style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
                    {err().title}
                  </Text>
                  <If when={!!err().hint}>
                    <Text class={captionClass} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {err().hint}
                    </Text>
                  </If>
                </View>
                <If when={err().dismissible}>
                  <View class="shrink-0">
                    <IconButton size="sm" compact={!r.mobile} touch={r.mobile} icon="close"
                      label="关闭交付错误提示" onPress={r.clearDeliveryError}/>
                  </View>
                </If>
              </View>
            }>
              <>
                <View class="flex-1 gap-0.5" style={{minWidth:0}}>
                  <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}
                    style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
                    {err().title}
                  </Text>
                  <If when={!!err().hint}>
                    <Text class={captionClass} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {err().hint}
                    </Text>
                  </If>
                </View>
                <View class="flex-row items-center gap-1.5 shrink-0">
                  {renderDisclosureButton(true)}
                  {renderPrimaryActions(false)}
                  <If when={err().dismissible}>
                    <IconButton size="sm" compact icon="close" label="关闭交付错误提示" onPress={r.clearDeliveryError}/>
                  </If>
                </View>
              </>
            </If>
          </View>
        }</If>

        {/* INLINE MERGE VERIFICATION PROMPT (isAwaitingMergeCommand) */}
        <If when={isAwaitingMerge()}>
          <View testID="candidate-merge-command-prompt" class="gap-2" style={{minWidth:0}}>
            <If when={dirtyMergeHint()}>{hint=>
              <View
                class={r.mobile || p.compact
                  ?'gap-1.5 px-2.5 py-2 rounded-[10px]'
                  :'flex-row items-center justify-between gap-2 px-2.5 py-2 rounded-[10px]'}
                style={{minWidth:0,backgroundColor:color.tintWarning,borderWidth:1,borderColor:color.tintWarningBorder}}>
                <Text testID="candidate-merge-dirty-hint" class={`flex-1 ${typeClass.caption} font-medium text-warning`}
                  style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
                  {hint()}
                </Text>
                <View class={r.mobile || p.compact?'flex-row items-center gap-1.5 w-full':'flex-row items-center gap-1.5 shrink-0'}
                  style={{minWidth:0}}>
                  <If when={!r.readOnly() && !r.disconnected() && !!r.repo()?.branch}>
                    <If when={!hasWorkspaceConflicts()} else={
                      <View classList={{'flex-1':r.mobile || p.compact}} style={{minWidth:0}}>
                        <Action variant="tonal" size="sm" compact={!r.mobile} centered touch={r.mobile}
                          fullWidth={r.mobile || p.compact} leadingIcon="fileDiff" label="去处理冲突"
                          disabled={r.busy()} onPress={()=>{hapticImpact('light');r.openGitInspector({section:'changes'});}}/>
                      </View>
                    }>
                      <View testID="merge-question-commit-workspace" classList={{'flex-1':r.mobile || p.compact}} style={{minWidth:0}}>
                        <Action variant="tonal" size="sm" compact={!r.mobile} centered touch={r.mobile}
                          fullWidth={r.mobile || p.compact} leadingIcon="check" label="提交本地改动"
                          disabled={r.busy()} busy={r.actionBusy('commit-workspace')} busyLabel="提交中"
                          onPress={()=>r.openCommitWorkspaceDialog({allowMergeCandidate:false})}/>
                      </View>
                    </If>
                  </If>
                  <View classList={{'flex-1':r.mobile || p.compact}} style={{minWidth:0}}>
                    <Action variant="secondary" size="sm" compact={!r.mobile} centered touch={r.mobile}
                      fullWidth={r.mobile || p.compact} leadingIcon="refresh" label="刷新工作区"
                      disabled={r.busy() || r.disconnected()} busy={r.actionBusy('refresh-workspace')} busyLabel="刷新中"
                      onPress={()=>void r.refreshWorkspace()}/>
                  </View>
                </View>
              </View>
            }</If>

            <If when={!skipFullVerification()} else={
              <If when={r.mobile && hasReadable()} else={
                <View class={r.mobile?'w-full':'flex-row items-center justify-end gap-2'} style={{minWidth:0}}>
                  <If when={!r.mobile && hasReadable()}>{renderDisclosureButton(true)}</If>
                  <CoordinatorAction repo={r} action="merge" variant="primary" size="md"
                    fullWidth={r.mobile} centered touch={r.mobile}
                    label={platform.os==='android'?'免验证并合并':'跳过验证并合并'}
                    disabled={mergePromptDisabled()}/>
                </View>
              }>
                <View class="flex-row items-center gap-2 w-full" style={{minWidth:0}}>
                  <View class="shrink-0" style={{minWidth:0,maxWidth:'48%'}}>
                    {renderDisclosureButton(false)}
                  </View>
                  <View class="flex-1" style={{minWidth:0}}>
                    <CoordinatorAction repo={r} action="merge" variant="primary" size="md"
                      fullWidth centered touch
                      label={platform.os==='android'?'免验证并合并':'跳过验证并合并'}
                      disabled={mergePromptDisabled()}/>
                  </View>
                </View>
              </If>
            }>
              <View class="gap-1" style={{minWidth:0}}>
                <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                  <Text class={`${typeClass.caption} font-medium text-foreground`}
                    style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                    候选验证命令
                  </Text>
                  <If when={hasReadable()}>{renderDisclosureButton(true)}</If>
                </View>
                <If when={r.mobile || p.compact} else={
                  <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                    <AppInput keyboardType="ascii-capable" autoCorrect={false} spellCheck={false}
                      accessibilityLabel="候选验证命令" placeholder="例如：cargo test --workspace"
                      value={testCommand()} class="flex-1 py-1" style={{...codeFont,minWidth:0,minHeight:32}}
                      onChange={e=>mergeCommandDraft.set({key:mergeCommandKey(),text:e.value})}/>
                    <SkipVerificationAndMerge repo={r} candidate={req()?.question?.mergeCandidate??req()?.candidate}
                      variant="secondary" size="md" touch={false}
                      label="跳过验证并合并" disabled={mergePromptDisabled()}/>
                    <Action shape="card" variant="primary" size="md" centered touch={false}
                      label="验证通过后合并" busyLabel="正在验证并合并"
                      busy={r.actionBusy('test-and-merge')}
                      disabled={r.busy() || mergePromptDisabled() || !testCommand().trim()}
                      onPress={()=>{
                        hapticImpact('light');
                        void r.sendCoordinator('test-and-merge',testCommand());
                      }}/>
                  </View>
                }>
                  <View class="gap-2" style={{minWidth:0}}>
                    <AppInput keyboardType="ascii-capable" autoCorrect={false} spellCheck={false}
                      accessibilityLabel="候选验证命令" placeholder="例如：cargo test --workspace"
                      value={testCommand()} class="w-full" style={{...codeFont,minWidth:0}}
                      onChange={e=>mergeCommandDraft.set({key:mergeCommandKey(),text:e.value})}/>
                    <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                      <View class="flex-1" style={{minWidth:0}}>
                        <SkipVerificationAndMerge repo={r} candidate={req()?.question?.mergeCandidate??req()?.candidate}
                          variant="secondary" size="md" fullWidth touch={r.mobile}
                          label={platform.os==='android'?'免验证并合并':'跳过验证并合并'}
                          disabled={mergePromptDisabled()}/>
                      </View>
                      <View class="flex-1" style={{minWidth:0}}>
                        <Action shape="card" variant="primary" size="md" fullWidth centered touch={r.mobile}
                          label="验证通过后合并" busyLabel="正在验证并合并"
                          busy={r.actionBusy('test-and-merge')}
                          disabled={r.busy() || mergePromptDisabled() || !testCommand().trim()}
                          onPress={()=>{
                            hapticImpact('light');
                            void r.sendCoordinator('test-and-merge',testCommand());
                          }}/>
                      </View>
                    </View>
                  </View>
                </If>
              </View>
            </If>
          </View>
        </If>

        {/* AI REVIEW RUNNING / SUBMITTING / SUBMISSION-FAILED BAR */}
        <If when={hasReviewBar()}>
          <View class={r.mobile || p.compact?'gap-2':'flex-row items-center justify-between gap-2'} style={{minWidth:0}}>
            <If when={reviewSubmissionFailed()} else={
              <View class="flex-row items-center justify-between gap-2 px-2.5 py-1.5 rounded-[9px]"
                classList={{'flex-1':!r.mobile && !p.compact}}
                style={{minWidth:0,backgroundColor:color.tintInfo,borderWidth:1,borderColor:color.tintAccentBorder}}>
                <View class="flex-row items-center gap-1.5 flex-1" style={{minWidth:0}}>
                  <Spinner size={13} tone="link"/>
                  <Text class={`${typeClass.caption} font-medium text-link`}
                    style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {reviewBarText()}
                  </Text>
                </View>
                <If when={isReviewRunning()}>
                  <View class="shrink-0">
                    <CoordinatorAction repo={r} action="stop-review" label="停止审查" busyLabel="停止中"
                      variant="danger-text" size="sm" compact={!r.mobile} centered leadingIcon="stop"/>
                  </View>
                </If>
              </View>
            }>
              <View class="flex-row items-center justify-between gap-2 px-2.5 py-1.5 rounded-[9px] bg-destructive/10"
                classList={{'flex-1':!r.mobile && !p.compact}}
                style={{minWidth:0,borderWidth:1,borderColor:color.tintDangerBorder}}>
                <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.caption} font-medium text-destructive`}
                  style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                  审查问题提交失败
                </Text>
                <View class="shrink-0">
                  <Action size="sm" variant="tonal" compact={!r.mobile} centered touch={r.mobile}
                    label="重新提交" accessibilityLabel="重新提交审查问题"
                    disabled={!canRetrySubmit()} busy={reviewSubmitting()} busyLabel="提交中"
                    onPress={()=>void submitReview()}/>
                </View>
              </View>
            </If>
            <If when={r.mobile || p.compact} else={
              <View class="flex-row items-center gap-1.5 shrink-0">
                {renderDisclosureButton(true)}
                {renderPrimaryActions(false)}
              </View>
            }>
              <If when={hasReadable()} else={renderPrimaryActions(r.mobile)}>
                <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                  <View class="shrink-0" style={{minWidth:0,maxWidth:'48%'}}>
                    {renderDisclosureButton(false)}
                  </View>
                  <View class="flex-1" style={{minWidth:0}}>
                    {renderPrimaryActions(true)}
                  </View>
                </View>
              </If>
            </If>
          </View>
        </If>

        {/* STANDARD CONTEXT + DECISION ROW */}
        <If when={showStandardRow()}>
          <If when={!r.mobile} else={
            <>
              {/* Mobile Case A: Read-only / delivered / locked (summary + toggle on ONE row) */}
              <If when={!hasPrimaryAction() && !hasPromotedRefresh() && (!!noteInfo() || !!collapsedSummary() || hasReadable())}>
                <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                  <If when={noteInfo()} else={
                    <Text class={`flex-1 ${captionClass}`}
                      style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {expanded()?(isDelivered()?'已展开只读记录':'已展开详情'):collapsedSummary()}
                    </Text>
                  }>{note=>
                    <Text testID={note().isGuidance?'candidate-conversation-summary':undefined}
                      class={`flex-1 ${noteToneClass(note().tone)}`}
                      accessibilityLiveRegion="polite"
                      style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
                      {note().text}
                    </Text>
                  }</If>
                  <View class="shrink-0">{renderDisclosureButton(true)}</View>
                </View>
              </If>

              {/* Mobile Case B: Actionable states with full-bleed decision row */}
              <If when={hasPrimaryAction() || hasPromotedRefresh()}>
                <View class="gap-2" style={{minWidth:0}}>
                  <If when={!!noteInfo() || (!!collapsedSummary() && !expanded())}>
                    <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                      <If when={noteInfo()} else={
                        <Text class={`flex-1 ${captionClass}`}
                          style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {collapsedSummary()}
                        </Text>
                      }>{note=>
                        <Text testID={note().isGuidance?'candidate-conversation-summary':undefined}
                          class={`flex-1 ${noteToneClass(note().tone)}`}
                          accessibilityLiveRegion="polite"
                          style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
                          {note().text}
                        </Text>
                      }</If>
                      <If when={hasPromotedRefresh() && hasReadable()}>
                        <View class="shrink-0">{renderDisclosureButton(true)}</View>
                      </If>
                    </View>
                  </If>

                  <If when={hasPromotedRefresh()} else={
                    <If when={mobilePromotedVerify()} else={
                      <If when={hasReadable()} else={renderPrimaryActions(true)}>
                        <View class="flex-row items-center gap-2 w-full" style={{minWidth:0}}>
                          <View class="shrink-0" style={{minWidth:0,maxWidth:'48%'}}>
                            {renderDisclosureButton(false)}
                          </View>
                          <View class="flex-1" style={{minWidth:0}}>
                            {renderPrimaryActions(true)}
                          </View>
                        </View>
                      </If>
                    }>
                      <View class="flex-row items-center gap-2 w-full" style={{minWidth:0}}>
                        <View class="shrink-0" style={{minWidth:0,maxWidth:'48%'}}>
                          <CoordinatorAction repo={r} action="verify" variant="secondary" size="md" centered touch
                            leadingIcon="refresh" label="重试验证" busyLabel="验证中"
                            disabled={!hasCandidate() || r.disconnected() || r.discussing()}/>
                        </View>
                        <View class="flex-1" style={{minWidth:0}}>
                          {renderPrimaryActions(true)}
                        </View>
                      </View>
                    </If>
                  }>
                    {renderPrimaryActions(true)}
                  </If>
                </View>
              </If>
            </>
          }>
            {/* Desktop: Unified single-row Context (left) + Decision (right) */}
            <If when={!!noteInfo() || !!collapsedSummary() || hasReadable() || hasPromotedRefresh() || hasPrimaryAction()}>
              <View class={narrowStackDesktop()?'gap-2':'flex-row items-center justify-between gap-2.5'} style={{minWidth:0}}>
                <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
                  <If when={hasReadable() && !isDelivered() && !noteInfo()}>
                    <View class="shrink-0">{renderDisclosureButton(false)}</View>
                  </If>
                  <If when={noteInfo()} else={
                    <If when={!!collapsedSummary() && !expanded()}>
                      <Text class={captionClass}
                        style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {collapsedSummary()}
                      </Text>
                    </If>
                  }>{note=>
                    <Text testID={note().isGuidance?'candidate-conversation-summary':undefined}
                      class={noteToneClass(note().tone)}
                      accessibilityLiveRegion="polite"
                      style={{minWidth:0,flexShrink:1,numberOfLines:2,textOverflow:'ellipsis'}}>
                      {note().text}
                    </Text>
                  }</If>
                </View>
                <View class={narrowStackDesktop()?'flex-row items-center justify-end gap-1.5':'flex-row items-center gap-1.5 shrink-0'}>
                  <If when={hasReadable() && (isDelivered() || !!noteInfo())}>
                    {renderDisclosureButton(true)}
                  </If>
                  {renderPrimaryActions(false)}
                </View>
              </View>
            </If>
          </If>
        </If>

        {/* MOBILE / NARROW-DESKTOP ERROR DECISION ROW */}
        <If when={showMobileErrorDecisionRow()}>
          <If when={hasReadable() && hasPrimaryAction()} else={
            <If when={hasPrimaryAction()} else={
              <View class="flex-row items-center justify-end" style={{minWidth:0}}>
                {renderDisclosureButton(false)}
              </View>
            }>
              <View class={r.mobile?'w-full':'flex-row items-center justify-end'} style={{minWidth:0}}>
                {renderPrimaryActions(r.mobile)}
              </View>
            </If>
          }>
            <View class="flex-row items-center gap-2 w-full" style={{minWidth:0}}>
              <View class="shrink-0" style={{minWidth:0,maxWidth:'48%'}}>
                {renderDisclosureButton(false)}
              </View>
              <View class="flex-1" style={{minWidth:0}}>
                {renderPrimaryActions(true)}
              </View>
            </View>
          </If>
        </If>
      </View>

      {/* COLLAPSIBLE READABLE DRAWER (never unmounts content early while closing) */}
      <If when={hasReadable()}>
        <Each of={[cardKey()]} key={k=>k}>{()=>
          <Collapsible
            open={expanded()}
            reveal={!reduceMotion()}
            revealSpring={spring.fluid}
            content={
              <View class="pt-2" style={{minWidth:0}}>
                <View
                  class={r.mobile?'gap-2.5 p-2.5':'gap-2.5 px-3 py-2 rounded-[8px] bg-sidebar/65 border border-border/80'}
                  style={r.mobile
                    ? {...mobileMinimalCardSurface({level:'inset',radius:14}),minWidth:0}
                    : {minWidth:0}}>
                  <If when={errorBlock()}>{err=><>
                    <If when={err().conflicts.length>0}>
                      <ConflictFiles paths={err().conflicts} mobile={r.mobile} openDiff={hasCandidate()?p.openDiff:undefined}/>
                    </If>
                    <If when={!!err().log}>
                      <View class="gap-1" style={{minWidth:0}}>
                        <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>错误日志</Text>
                        <AppScroll class="rounded-[7px] bg-card border border-border/70" style={{maxHeight:136,minWidth:0}}>
                          <View class="p-2" style={{minWidth:0}}>
                            <Text class={`${typeClass.caption} text-foreground`} style={{...codeFont,userSelect:'text'}}>
                              {err().log}
                            </Text>
                          </View>
                        </AppScroll>
                      </View>
                    </If>
                  </>}</If>
                  <If when={extraConflictStep()}>{step=>
                    <ConflictFiles paths={step().paths!} resolved={step().phase==='conflict_resolved'} mobile={r.mobile} openDiff={hasCandidate()?p.openDiff:undefined}/>
                  }</If>
                  <If when={autoResolved()}>{info=>
                    <ConflictFiles paths={info().paths} resolved heading={autoResolvedSummary(info())} mobile={r.mobile} openDiff={p.openDiff}/>
                  }</If>
                  <ReviewDetails now={p.now} canMerge={canMerge() && !r.busy()} openDiff={p.openDiff}/>
                  <CandidateVisualEvidence repo={r} compact={p.compact} evidence={evidence()} onPreview={p.onPreview}
                    allowRework={!isProcessing() && !isDelivered() && !isLocked()}/>
                </View>
              </View>
            }/>
        }</Each>
      </If>

      {/* SECONDARY MAINTENANCE TOOLBAR */}
      <If when={hasFooterTools()}>
        <View class="pt-2" style={{minWidth:0}}>
          <If when={r.mobile} else={
            <Toolbar axis="horizontal" accessibilityLabel="候选维护工具"
              class="flex-row flex-wrap items-center justify-between gap-x-2 gap-y-1 pt-2 border-t border-border/70"
              style={{minWidth:0}}>
              <View class="flex-row flex-wrap items-center gap-1 flex-1" style={{minWidth:0}}>
                <Each of={visibleTools()} key={tool=>tool}>{tool=>renderDesktopTool(tool())}</Each>
              </View>
              <If when={showDesktopHandoff()}>
                <View class="flex-row items-center gap-1 shrink-0">
                  <Action variant="ghost" size="sm" compact centered leadingIcon="remote"
                    label="迁移会话" accessibilityLabel="迁移会话到其他 PC"
                    disabled={r.busy()} onPress={()=>r.requestHandoff('transfer')}/>
                  <If when={hasCandidate()}>
                    <Action variant="ghost" size="sm" compact centered leadingIcon="send"
                      label="投递补丁" accessibilityLabel="仅投递补丁到其他 PC"
                      disabled={r.busy()} onPress={()=>r.requestHandoff('patch')}/>
                  </If>
                </View>
              </If>
            </Toolbar>
          }>
            <Toolbar axis="horizontal" accessibilityLabel="候选维护工具"
              class="flex-row items-center p-0.5"
              style={{minWidth:0,gap:2,...mobileMinimalCardSurface({level:'inset',radius:10})}}>
              <Each of={visibleTools()} key={tool=>tool}>{tool=>{
                const meta=()=>TOOL_META[tool()];
                const busy=()=>isToolBusy(tool());
                const disabled=()=>isToolDisabled(tool()) || busy();
                return <Button
                  accessibilityLabel={busy()?meta().busyLabel:meta().label}
                  busy={busy()}
                  disabled={disabled()}
                  onPress={()=>{if(!disabled())runTool(tool());}}
                  class={`flex-row items-center justify-center rounded-[8px] active:bg-accent disabled:opacity-45 ${focusRingClass}`}
                  style={{
                    flexGrow:1,
                    flexShrink:1,
                    minWidth:0,
                    minHeight:30,
                    paddingHorizontal:5,
                    paddingVertical:4,
                    gap:3,
                    ...pressTransition()
                  }}>
                  <View class="shrink-0">
                    <If when={busy()} else={<Glyph name={meta().icon} size={12} tone="muted" animate={false}/>}>
                      <Spinner size={12} tone="muted"/>
                    </If>
                  </View>
                  <Text class={`${typeClass.caption} font-medium text-muted-foreground`}
                    style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {busy()?meta().busyLabel:meta().label}
                  </Text>
                </Button>;
              }}</Each>
            </Toolbar>
          </If>
        </View>
      </If>
    </View>
  </View>;
}
