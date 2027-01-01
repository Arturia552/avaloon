import {computed,reduceMotion,Text,View,type AnimatedValue,type ViewStyle} from 'nsh';
import {Button} from 'nsh/base';
import {activityTitle,isAgentOperation} from '../../shared/tasks';
import {
  Action,AppProgress,Collapsible,EvidenceScanBeam,Glyph,IconButton,StatusDot,
  captionClass,chatType,codeFont,controlMetrics,focusRingClass,formatDuration,layoutSpace,mobileMinimalCardSurface,mobileTouchSize,pressScale,pressTransition,softShadow,
  spring,tabular,typeClass,type SemanticTone
} from '../../shared/ui';
import {
  candidateReviewLabel,canReviewCandidate,canSimplifyCandidate,deliveryGuidance,extractCandidateVisualEvidence,
  hasCandidateConflict,parseDeliveryError,parseWorkspaceChanges,reqStateLabels,
  type AutoResolvedConflicts,type DiffSide,type RepoStore
} from '../store/repoStore';
import {CandidateActions,cardActionRow,CoordinatorAction} from './CoordinatorAction';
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
  return `${prefix}已自动解决 ${info.paths.length} 个文件的冲突，请核对改动。`;
}

function skipSettingLabel(mod?:boolean,full?:boolean){
  if(mod && full)return '已开启跳过模块检查与全量测试';
  if(mod)return '已开启跳过模块检查';
  if(full)return '已开启跳过全量测试';
  return '';
}

export function SkipVerificationBadge(p:{module?:boolean;full?:boolean;label?:string}={}){
  return <View class="flex-row items-center gap-1 px-2 py-1 rounded-[7px] bg-warning/12" style={{maxWidth:'100%',minWidth:0,flexShrink:1}}>
    <View class="shrink-0"><StatusDot tone="warning"/></View>
    <Text class={`${typeClass.micro} font-semibold text-warning`} style={{minWidth:0,flexShrink:1}}>{p.label??skipSettingLabel(p.module,p.full)}</Text>
  </View>;
}

export function BranchShaPill(p:{branch?:string|null;sha?:string|null}){
  const text=()=>{
    const b=p.branch?.trim()||'';
    const s=p.sha?p.sha.slice(0,12):'';
    return b && s?b+' · '+s:b||s;
  };
  return <If when={!!text()}>
    <View class="flex-row items-center gap-1" style={{maxWidth:'100%',minWidth:0,flexShrink:1}}>
      <View style={{flexShrink:0}}><Glyph name="branch" size={13} tone="muted"/></View>
      <Text class={captionClass} style={{...codeFont,flexShrink:1,minWidth:0,userSelect:'text'}}
        accessibilityLabel={p.branch?'目标分支 '+text():text()}>{text()}</Text>
    </View>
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

function ConflictFiles(p:{paths:string[];resolved?:boolean;openDiff:CandidateCardProps['openDiff']}){
  const label=()=>p.resolved?'已自动解决冲突的文件':'冲突文件';
  return <View testID={p.resolved?'candidate-auto-resolved-conflicts':undefined} class="gap-1" style={{minWidth:0}}>
    <Text class={captionClass}>{label()}</Text>
    <View class="flex-row flex-wrap gap-2" style={{minWidth:0}}>
      <Each of={p.paths} key={path=>path}>{path=>
        <Button accessibilityLabel={'查看'+label()+' '+path()} onPress={()=>p.openDiff(path())}
          class={`flex-row items-center gap-1 px-2 py-1 rounded-md hover:bg-muted active:bg-accent ${focusRingClass}`}
          activeStyle={pressScale()}
          style={{minHeight:mobileTouchSize()??controlMetrics.sm.minHeight,minWidth:mobileTouchSize()??0,maxWidth:'100%',...pressTransition()}}>
          <Glyph name="fileDiff" size={12} tone="link"/>
          <Text class={`${typeClass.caption} text-link`} style={{...codeFont,flexShrink:1,minWidth:0}}>{path()}</Text>
        </Button>
      }</Each>
    </View>
  </View>;
}

export function CandidateCard(p:CandidateCardProps){
  const r=p.repo;
  const req=r.selectedRequirement;
  const snap=r.snapshot;
  const rid=r.requirement;
  const cardKey=computed(()=>{
    const id=rid();
    if(!id)return '';
    const current=req();
    return `${id}\u0000${current?.candidate || current?.candidateRun || current?.candidateReview?.version || ''}`;
  });
  const detailsExpanded=computed(()=>r.candidateCardState(cardKey()).detailsExpanded);
  const setDetailsExpanded=(open:boolean)=>r.setCandidateCardState(cardKey(),{detailsExpanded:open});
  const showDeliveryDetail=computed(()=>{
    const err=r.deliveryError();
    return !!err && r.candidateCardState(cardKey()).deliveryDetailError===err;
  });
  const setShowDeliveryDetail=(open:boolean)=>r.setCandidateCardState(cardKey(),{deliveryDetailError:open?r.deliveryError():null});

  const work=r.enabledSessionTasks;
  const {execution,isDelivered,skipBusy,skipFullVerification}=createSessionSettingsState(r);
  const review=()=>req()?.candidateReview??null;
  const isStopped=computed(()=>execution()==='stopped');
  const isProcessing=computed(()=>!isDelivered() && !isStopped() && (execution()==='building' || execution()==='delivering'));
  const hasConflict=computed(()=>hasCandidateConflict(req(),work()));
  const verifyFailed=computed(()=>req()?.state==='failed' && !!req()?.candidate);
  const isDeliveryInterrupted=computed(()=>execution()==='delivery_interrupted' || req()?.state==='delivery_interrupted');
  const guidance=computed(()=>deliveryGuidance(req(),r.repo()));
  const canRefreshWorkspace=computed(()=>req()?.state==='artifact_ready' && !!req()?.candidate);
  const ready=computed(()=>canRefreshWorkspace() && execution()==='artifact_ready');
  const changes=computed(()=>parseWorkspaceChanges(r.repo()));
  const canCommitWorkspace=computed(()=>
    ready() && !!req()?.branch && r.repo()?.branch===req()?.branch
    && changes().length>0 && !changes().some(entry=>entry.status==='U')
    && !r.readOnly() && !r.disconnected()
  );
  const activeDeliveryErr=computed(()=>{
    const err=r.deliveryError();
    if(!err || err.requirement!==rid())return null;
    return parseDeliveryError(err.action,err.raw,err);
  });
  const autoResolved=computed<AutoResolvedConflicts|null>(()=>{
    const current=req();
    if(current?.state!=='artifact_ready' || hasConflict())return null;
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

  const {review:visibleReview,hasSelection,ReviewSummary,ReviewDetails}=createCandidateReviewCard(r);
  const evidence=computed(()=>extractCandidateVisualEvidence(req(),r.boardPosts()));

  const reviewStartedAt=computed(()=>{
    const rev=review();
    return rev?.status==='running' && rev.startedAt?rev.startedAt:0;
  });
  const settledReqError=computed(()=>{
    const err=req()?.error?.trim()||'';
    if(!err)return '';
    return hasConflict() || verifyFailed() || isDeliveryInterrupted() || req()?.state==='artifact_ready'?err:'';
  });
  const errorSummary=computed(()=>{
    const error=settledReqError();
    const first=error.split(/\r?\n/,1)[0].trim();
    return first.length>120?first.slice(0,120)+'...':first;
  });
  const hasHandoffActions=computed(()=>!hasConflict() && !r.mobile && r.canHandoff() && !r.sessionHandedOff());
  const canExpand=computed(()=>{
    if(isDelivered())return false;
    if(visibleReview() || evidence().items.length)return true;
    if(isProcessing())return false;
    const error=activeDeliveryErr();
    return settledReqError()!==errorSummary() || !!error?.detail || !!error?.conflicts.length || !!autoResolved()
      || canRefreshWorkspace() || isDeliveryInterrupted() || hasHandoffActions();
  });
  const expanded=computed(()=>detailsExpanded() && canExpand());
  const expandLabel=computed(()=>{
    const rev=visibleReview();
    if(rev?.status==='succeeded' && rev.findings.length && !rev.submission)return `${expanded()?'收起':'查看'}审查建议 (${rev.findings.length})`;
    if(rev?.submission || rev?.status==='running')return expanded()?'收起记录':'审查记录';
    if(isProcessing() || guidance().reason || settledReqError() || activeDeliveryErr() || hasConflict())return expanded()?'收起详情':'处理详情';
    return expanded()?'收起':'详情';
  });

  const buildEvents=computed(()=>{
    const current=req();
    if(current?.buildView!==undefined || (!current?.candidateRun && execution()!=='building'))return [];
    const all=(snap()?.timeline??[]).filter(e=>e.requirement===rid() && !e.task && !!e.attempt?.startsWith('build:'));
    const latestAttempt=current?.candidateRun?'build:'+current.candidateRun:all.at(-1)?.attempt;
    return latestAttempt?all.filter(e=>e.attempt===latestAttempt):[];
  });
  const buildStages=computed(()=>{
    const view=req()?.buildView;
    if(view===undefined)return buildEvents().filter(e=>['stage','delivery_reason'].includes(e.event.kind))
      .map(e=>e.event.text?.trim() || '').filter(Boolean);
    const stages=(view?.steps??[]).filter(step=>step.kind==='stage').map(step=>step.text.trim());
    const stage=view?.stage?.trim();
    if(stage && stage!==stages.at(-1))stages.push(stage);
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
  const skipBadge=computed(()=>{
    if(isDelivered())return skippedResult();
    if(skipBusy())return '正在更新验证设置';
    if(execution()==='building' && (stoppingCheck() || skippedCheck()))return '';
    if(ready() && skipFullVerification() && !buildStages().includes('已跳过全量测试')){
      return (skippedResult()?skippedResult()+'，':'')+'合并时将跳过全量测试';
    }
    return skippedResult();
  });
  const buildStartedAt=computed(()=>{
    if(execution()!=='building')return 0;
    const view=req()?.buildView;
    if(view!==undefined)return view?.startedAt??0;
    return buildEvents()[0]?.at??0;
  });
  const primaryElapsedText=computed(()=>{
    if(showProgress() && buildStartedAt()>0){
      return formatDuration(Math.max(0,p.now()-buildStartedAt()),true);
    }
    return '';
  });
  const processingTitle=computed(()=>{
    const rev=review();
    if(req()?.stopping)return '正在停止整合';
    if(execution()==='delivering')return reqStateLabels.delivering;
    if(execution()==='building')return explicitBuildStage() || (rev?.status==='running'?candidateReviewLabel(rev):'正在整合改动');
    return reqStateLabels.building;
  });
  const processingHint=computed(()=>{
    if(stoppingCheck() || skippedCheck())return '';
    const mainDur=primaryElapsedText();
    const rev=review();
    const revRunning=rev?.status==='running';
    const revStep=rev?.status==='running'?(rev.step?.trim()||''):'';
    if(execution()==='delivering'){
      const stage=req()?.buildView?.stage?.trim()||'';
      return stage && stage!==processingTitle()?stage:'';
    }
    if(execution()==='building'){
      let stepText='';
      let stageAt=0;
      const view=req()?.buildView;
      const row=view===undefined?buildEvents().at(-1):undefined;
      const last=view?.lastEvent??row?.event;
      if(req()?.candidate && last?.kind==='stage')stageAt=view?.lastEvent?.at??row?.at??0;
      else if(last && isAgentOperation(last.kind) && last.exit==null)stepText=last.command??last.text??'';
      else if(last?.text){
        const title=activityTitle(last.kind);
        if(title || last.kind==='reasoning')stepText=((title?title+' ':'')+last.text).replace(/\s+/g,' ').trim();
      }
      if(!stepText && revStep)stepText=revStep;
      let subDur='';
      if(revRunning && reviewStartedAt()>0){
        const rd=formatDuration(Math.max(0,p.now()-reviewStartedAt()),true);
        if(rd && rd!==mainDur)subDur='审查用时 '+rd;
      }else if(stageAt>0){
        const sd=formatDuration(Math.max(0,p.now()-stageAt),true);
        if(sd && sd!==mainDur)subDur='本阶段 '+sd;
      }
      if(stepText && subDur)return stepText+' · '+subDur;
      return stepText || subDur;
    }
    return '';
  });

  const hasCandidate=()=>!!req()?.candidate;
  const blocked=computed(()=>!guidance().primary && !!guidance().reason);
  const settledTone=computed<SemanticTone>(()=>{
    if(hasConflict() || verifyFailed() || isDeliveryInterrupted())return 'danger';
    if(isStopped() || !ready())return 'muted';
    if(blocked() || activeDeliveryErr() || req()?.error)return 'warning';
    return 'success';
  });
  const settledTitle=computed(()=>{
    if(hasConflict())return '候选整合冲突';
    if(verifyFailed())return '候选验证失败';
    if(isDeliveryInterrupted())return reqStateLabels.delivery_interrupted;
    if(isStopped())return hasCandidate()?'候选处理已停止':'候选生成已停止';
    if(!ready())return reqStateLabels[execution()??''] || '候选已保留';
    if(blocked()){
      if(!req()?.branch)return '候选暂不可合并';
      if(req()?.branch!==r.repo()?.branch)return '当前分支与目标分支不匹配';
      return `工作区有 ${changes().length} 项未提交改动`;
    }
    if(req()?.error || activeDeliveryErr())return '候选已保留';
    return '候选已就绪';
  });
  const workspaceHint=computed(()=>{
    if(!blocked() || !req()?.branch || req()?.branch!==r.repo()?.branch)return guidance().reason;
    if(changes().some(entry=>entry.status==='U'))return '请先解决工作区冲突，再刷新工作区。';
    return canCommitWorkspace()?'请先提交本地改动，或处理后刷新工作区。':'请处理本地改动后刷新工作区。';
  });
  const title=()=>isDelivered()?(execution()==='merged'?'已合并到分支':'已应用到工作区')
    :isProcessing()?processingTitle():settledTitle();
  const canMerge=()=>ready() && guidance().primary==='merge';
  const showActions=()=>canExpand() || (isProcessing()?execution()==='building':
    hasConflict() || verifyFailed() || isDeliveryInterrupted() || isStopped() || ready());
  const cardSurfaceClass=()=>r.mobile?'':' rounded-[10px] bg-card border border-border';
  const cardSurfaceStyle=():ViewStyle=>r.mobile
    ? mobileMinimalCardSurface({tone:isDelivered()?'muted':'default',radius:20})
    : (isDelivered()?{}:{boxShadow:softShadow()});

  return <View testID="repo-delivery-card" style={{minWidth:0}}>
    <View class={`${r.mobile?layoutSpace.cardPadMobile:layoutSpace.cardPadDesktop} ${layoutSpace.inlineGap}${cardSurfaceClass()}`}
      style={{minWidth:0,position:'relative',overflow:'hidden',...cardSurfaceStyle()}}>
      <If when={p.milestoneScan!==undefined}>
        <EvidenceScanBeam triggerKey={p.milestoneScan??''} tone="success"/>
      </If>
      <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
        <View class="flex-row items-center gap-2 flex-1" style={{minWidth:120}}>
          <If when={isDelivered()} else={
            <StatusDot tone={isProcessing()?(showProgress()?'primary':'warning'):settledTone()} pulse={isProcessing() && showProgress()}/>
          }>
            <View style={{flexShrink:0,...(reduceMotion() || !p.deliveredCheckScale?{}:{transform:[{scale:p.deliveredCheckScale}]})}}>
              <Glyph name="check" size={15} tone="success"/>
            </View>
          </If>
          <Text class="flex-1 text-foreground" accessibilityLiveRegion="polite" style={{...chatType.role,minWidth:0}}>
            {title()}
          </Text>
        </View>
        <If when={isProcessing() && !!primaryElapsedText()}>
          <Text class={captionClass} style={tabular}>{primaryElapsedText()}</Text>
        </If>
        <If when={hasCandidate()}>
          <Action variant={r.mobile?'ghost':'chip'} size={r.mobile?'lg':'sm'} compact={!r.mobile} centered touch={r.mobile}
            leadingIcon="fileDiff" label="查看改动" hint={p.compact?undefined:'宽屏查看改动'}
            onPress={()=>p.openDiff()}/>
        </If>
      </View>
      <If when={!!req()?.branch || (!p.compact && hasCandidate()) || !!skipBadge()}>
        <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
          <BranchShaPill branch={req()?.branch} sha={p.compact?null:req()?.candidate}/>
          <If when={skipBadge()}>{label=><SkipVerificationBadge label={label()}/>}</If>
        </View>
      </If>

      <If when={!isDelivered()}>
        <If when={!isProcessing()}>
          <If when={workspaceHint()}>{reason=>
            <Text testID="candidate-conversation-summary" class={`${typeClass.caption} text-warning`}
              accessibilityLiveRegion="polite">{reason()}</Text>
          }</If>
          <If when={activeDeliveryErr()}>{err=>
            <View testID="repo-delivery-error" class="gap-1 rounded-lg bg-destructive/10 px-2 py-1" style={{minWidth:0}}>
              <View class="flex-row items-center gap-2">
                <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`}
                  style={{minWidth:0}}>{err().title}</Text>
                <IconButton size="md" touch={r.mobile} icon="close" label="关闭交付错误提示" onPress={r.clearDeliveryError}/>
              </View>
              <If when={!!err().hint && (!blocked() || expanded())}>
                <Text class={captionClass}>{err().hint}</Text>
              </If>
            </View>
          }</If>
          <If when={errorSummary()}>{message=>
            <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}
              style={{userSelect:'text'}}>{message()}</Text>
          }</If>
          <If when={autoResolved()}>{info=>
            <Text class={`${typeClass.caption} text-warning`}>{autoResolvedSummary(info())}</Text>
          }</If>
        </If>
        <If when={isProcessing()}>
          <If when={showProgress()}>
            <AppProgress indeterminate tone="primary" accessibilityLabel="候选处理进度" class="w-full"/>
          </If>
          <If when={processingHint()}>{hint=>
            <Text class={captionClass} style={{...tabular,minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>{hint()}</Text>
          }</If>
        </If>

        <ReviewSummary prioritizeRetry={canMerge()}/>
        <If when={showActions()}>
          <View class={cardActionRow} style={{minWidth:0,justifyContent:'flex-end'}}>
            <If when={canExpand()}>
              <View style={{marginRight:'auto',maxWidth:'100%'}}>
                <Action variant="ghost" size={r.mobile?'lg':'md'} centered touch={r.mobile}
                  expanded={expanded()} trailingIcon={expanded()?'chevronUp':'chevronDown'}
                  label={expandLabel()}
                  hint={expanded()?'收起候选详情与次要操作':'展开候选详情与次要操作'}
                  onPress={()=>setDetailsExpanded(!expanded())}/>
              </View>
            </If>
            <If when={isProcessing()} else={
              <CandidateActions repo={r} delivery={guidance().primary} conflict={hasConflict()} commitWorkspace={canCommitWorkspace()}
                expanded={expanded()} reviewSelected={hasSelection()}/>
            }>
              <If when={execution()==='building'}>
                <CoordinatorAction repo={r} action="stop" variant="danger-text" size={r.mobile?'lg':'md'} centered
                  leadingIcon="stop" label="停止整合"/>
              </If>
            </If>
          </View>
        </If>

        <If when={expanded()}>
          <View class={layoutSpace.cardGap} style={{minWidth:0}}>
            <If when={!isProcessing()}>
              <If when={settledReqError() && settledReqError()!==errorSummary()}>
                <Text class={captionClass} style={{...codeFont,userSelect:'text'}}>{settledReqError()}</Text>
              </If>
              <If when={activeDeliveryErr()}>{err=><>
                <If when={err().conflicts.length>0}>
                  <ConflictFiles paths={err().conflicts} openDiff={p.openDiff}/>
                </If>
                <If when={!!err().detail}>
                  <Collapsible open={showDeliveryDetail()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                    <Text class={captionClass} style={{...codeFont,userSelect:'text'}}>{err().detail}</Text>
                  }>
                    <Action variant="ghost" size={r.mobile?'lg':'sm'} touch={r.mobile} expanded={showDeliveryDetail()}
                      label={showDeliveryDetail()?'收起日志':'查看日志'}
                      onPress={()=>setShowDeliveryDetail(!showDeliveryDetail())}/>
                  </Collapsible>
                </If>
              </>}</If>
              <If when={autoResolved()}>{info=>
                <ConflictFiles paths={info().paths} resolved openDiff={p.openDiff}/>
              }</If>
            </If>
            <ReviewDetails now={p.now} canMerge={canMerge() && !r.busy()} openDiff={p.openDiff}/>
            <CandidateVisualEvidence repo={r} compact={p.compact} evidence={evidence()} onPreview={p.onPreview} allowRework={!isProcessing()}/>
            <If when={!isProcessing() && (isDeliveryInterrupted() || hasHandoffActions() || canRefreshWorkspace())}>
              <View class={cardActionRow} style={{minWidth:0}}>
                <If when={isDeliveryInterrupted()}>
                  <CoordinatorAction repo={r} action="verify" label="重试验证" variant="secondary" size={r.mobile?'lg':'sm'} centered
                    disabled={!hasCandidate() || r.disconnected() || r.discussing()}/>
                </If>
                <If when={ready()}>
                  <CoordinatorAction repo={r} action="simplify" label="简化改动" disabled={!canSimplifyCandidate(req())}
                    variant="secondary" size={r.mobile?'lg':'sm'} centered/>
                  <If when={!visibleReview()}>
                    <CoordinatorAction repo={r} action="review" label="AI 审查" disabled={!canReviewCandidate(req())}
                      variant="secondary" size={r.mobile?'lg':'sm'} centered/>
                  </If>
                </If>
                <If when={canRefreshWorkspace()}>
                  <Action variant="ghost" size={r.mobile?'lg':'sm'} centered touch={r.mobile}
                    leadingIcon="refresh" label="刷新工作区"
                    disabled={r.busy()} busy={r.actionBusy('refresh-workspace')} busyLabel="正在刷新工作区"
                    onPress={()=>void r.refreshWorkspace()}/>
                </If>
                <If when={hasHandoffActions()}>
                  <Action variant="ghost" size="sm" centered label="迁移会话到其他 PC"
                    onPress={()=>r.requestHandoff('transfer')}/>
                  <If when={hasCandidate()}>
                    <Action variant="ghost" size="sm" centered label="仅投递补丁到其他 PC"
                      onPress={()=>r.requestHandoff('patch')}/>
                  </If>
                </If>
              </View>
            </If>
          </View>
        </If>
      </If>
    </View>
  </View>;
}
