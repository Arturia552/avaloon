import {Animated,cleanup,colorScheme,computed,createAnimatedValue,effect,reduceMotion,Text,View,type AnimatedValue,type CompositeAnimation,type ViewStyle} from 'nsh';
import {Button} from 'nsh/base';
import {activityTitle,isAgentOperation} from '../../shared/tasks';
import {
  Action,AppProgress,Collapsible,EvidenceScanBeam,Glyph,IconButton,InlineAction,StatusDot,
  captionClass,chatType,codeFont,color,focusRingClass,formatDuration,layoutSpace,mobileMinimalCardSurface,softShadow,
  space,spring,tabular,typeClass,withAlpha,type SemanticTone
} from '../../shared/ui';
import {
  candidateReviewLabel,deliveryGuidance,hasCandidateConflict,parseDeliveryError,parseWorkspaceChanges,reqStateLabels,
  type AutoResolvedConflicts,type DiffSide,type RepoStore
} from '../store/repoStore';
import {CandidateActions,cardActionRow,CoordinatorAction} from './CoordinatorAction';
import {createCandidateReviewCard} from './CandidateReview';
import {CandidateVisualEvidence} from './CandidateVisualEvidence';
import {createSessionSettingsState} from './SessionSettingsPopover';
import type {OpenPreviewFn} from './AttachmentPreviewDialog';
import type {PetNudgeTarget} from '../store/petStore';

const PET_NUDGE_SPRING={stiffness:620,damping:34,mass:0.75} as const;

const autoResolvedSourceLabels:Record<AutoResolvedConflicts['source'],string>={
  synthesis:'候选整合时',
  delivery:'交付合并时',
  rebase:'重建候选时'
};

function autoResolvedSummary(info:AutoResolvedConflicts,detailed=true){
  const prefix=autoResolvedSourceLabels[info.source]??'候选整合时';
  return detailed
    ? `${prefix}已自动解决 ${info.paths.length} 个文件的冲突，点击文件可查看改动`
    : `${prefix}已自动解决 ${info.paths.length} 个文件的冲突`;
}

function skipSettingLabel(mod?:boolean,full?:boolean){
  if(mod && full)return '已开启跳过模块检查与全量测试';
  if(mod)return '已开启跳过模块检查';
  if(full)return '已开启跳过全量测试';
  return '';
}

export function SkipVerificationBadge(p:{module?:boolean;full?:boolean;label?:string}={}){
  return <View class="flex-row items-center gap-1 px-2 py-1 rounded-[7px] bg-warning/12" style={{flexShrink:0}}>
    <StatusDot tone="warning"/>
    <Text class={`${typeClass.micro} font-semibold text-warning`}>{p.label??skipSettingLabel(p.module,p.full)}</Text>
  </View>;
}

export function BranchShaPill(p:{branch?:string|null;sha?:string|null}){
  const text=()=>{
    const b=p.branch?.trim()||'';
    const s=p.sha?p.sha.slice(0,12):'';
    return b && s?b+' · '+s:b||s;
  };
  return <If when={!!text()}>
    <View class="flex-row items-center gap-1 px-2 py-1 rounded-[7px] bg-muted/75" style={{maxWidth:'100%',minWidth:0,flexShrink:1}}>
      <View style={{flexShrink:0}}><Glyph name="branch" size={11} tone="muted"/></View>
      <Text class={`${typeClass.micro} text-muted-foreground`} style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
        {text()}
      </Text>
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
  petNudge?:()=>PetNudgeTarget|null;
};

type CollapsedNotice={
  tone:SemanticTone;
  pulse?:boolean;
  text:string;
  expandLabel?:string;
  expandVariant?:'tonal'|'chip';
  stopReview?:boolean;
  commitWorkspace?:boolean;
};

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
  const {execution,isDelivered,skipModuleVerification,skipFullVerification,skipBusy}=createSessionSettingsState(r);
  const review=()=>req()?.candidateReview??null;
  const isStopped=computed(()=>execution()==='stopped');
  const isProcessing=computed(()=>!isDelivered() && !isStopped() && (execution()==='building' || execution()==='delivering'));
  const hasConflict=computed(()=>hasCandidateConflict(req(),work()));
  const verifyFailed=computed(()=>req()?.state==='failed' && !!req()?.candidate);
  const isDeliveryInterrupted=computed(()=>execution()==='delivery_interrupted' || req()?.state==='delivery_interrupted');
  const guidance=computed(()=>deliveryGuidance(req(),r.repo()));
  const dirtyWorkspaceCount=computed(()=>parseWorkspaceChanges(r.repo()).length);
  const canCommitWorkspace=computed(()=>
    req()?.state==='artifact_ready'
    && !!req()?.candidate
    && !!req()?.branch
    && r.repo()?.branch===req()?.branch
    && dirtyWorkspaceCount()>0
    && !r.readOnly()
    && !r.disconnected()
  );
  const canRefreshWorkspace=computed(()=>req()?.state==='artifact_ready' && !!req()?.candidate);
  const refreshBusy=()=>r.actionBusy('refresh-workspace');
  const commitBusy=()=>r.actionBusy('commit-workspace');
  const isCleanReadyRefresh=computed(()=>canRefreshWorkspace() && !guidance().reason);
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

  const ReviewCard=createCandidateReviewCard(r);

  const reviewStartedAt=computed(()=>{
    const rev=review();
    return rev?.status==='running' && rev.startedAt?rev.startedAt:0;
  });
  const hasVisibleReview=computed(()=>{
    const rev=review();
    return !!rev && !(rev.status==='running' && execution()==='building');
  });
  const settledReqError=computed(()=>{
    const err=req()?.error?.trim()||'';
    if(!err)return '';
    return hasConflict() || verifyFailed() || isDeliveryInterrupted() || req()?.state==='artifact_ready'?err:'';
  });
  const hasSecondaryActions=computed(()=>{
    const current=req();
    if(!current || hasConflict())return false;
    const exec=execution();
    if(current.state==='delivery_interrupted' || exec==='delivery_interrupted')return true;
    return current.state==='artifact_ready' && exec==='artifact_ready' && !!current.candidate;
  });
  const hasHandoffActions=computed(()=>!hasConflict() && !r.mobile && r.canHandoff() && !r.sessionHandedOff());
  const canExpandSettled=computed(()=>
    !!settledReqError()
    || hasVisibleReview()
    || !!autoResolved()
    || !!guidance().reason
    || isCleanReadyRefresh()
    || !!activeDeliveryErr()
    || hasSecondaryActions()
    || hasHandoffActions()
  );
  const canExpandProcessing=computed(()=>hasVisibleReview());
  const expanded=computed(()=>detailsExpanded() && (isProcessing()?canExpandProcessing():!isDelivered() && canExpandSettled()));

  const collapsedNotice=computed<CollapsedNotice|null>(():CollapsedNotice|null=>{
    const err=activeDeliveryErr();
    if(err){
      return {tone:'danger',text:err.title,expandLabel:'展开处理'};
    }
    const resolved=autoResolved();
    if(resolved){
      return {tone:'warning',text:autoResolvedSummary(resolved,false),expandLabel:'展开处理'};
    }
    const guide=guidance().reason;
    if(guide){
      if(canCommitWorkspace()){
        return {tone:'warning',text:guide,commitWorkspace:true};
      }
      return {tone:'warning',text:guide,expandLabel:'展开处理'};
    }
    const reqErr=settledReqError();
    if(reqErr){
      const firstLine=reqErr.split(/\r?\n/)[0]?.trim() || reqErr;
      return {
        tone:hasConflict() || verifyFailed() || isDeliveryInterrupted()?'danger':'warning',
        text:firstLine,
        expandLabel:'展开处理'
      };
    }
    const rev=review();
    if(rev?.status==='running'){
      const dur=reviewStartedAt()>0?formatDuration(Math.max(0,p.now()-reviewStartedAt()),true):'';
      return {tone:'primary',pulse:true,text:candidateReviewLabel(rev)+(dur?' · '+dur:''),stopReview:true};
    }
    if(rev?.status==='succeeded' && rev.findings.length>0 && !rev.submission){
      return {tone:'muted',text:`AI 审查给出 ${rev.findings.length} 项建议`,expandLabel:'查看建议',expandVariant:'tonal'};
    }
    if(rev?.status==='failed'){
      return {tone:'muted',text:rev.error?.trim() || '候选审查失败',expandLabel:'展开查看',expandVariant:'chip'};
    }
    if(rev?.status==='succeeded' && rev.findings.length===0 && !rev.submission){
      return {tone:'success',text:candidateReviewLabel(rev)};
    }
    return null;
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
    if(skipBusy())return '正在更新验证设置';
    if(execution()==='building' && (stoppingCheck() || skippedCheck()))return '';
    return skippedResult() || skipSettingLabel(skipModuleVerification(),skipFullVerification());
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

  const settledTone=computed<SemanticTone>(()=>{
    if(hasConflict() || verifyFailed() || isDeliveryInterrupted())return 'danger';
    if(isStopped())return 'muted';
    if(req()?.state==='artifact_ready' && req()?.error)return 'warning';
    return 'success';
  });
  const settledTitle=computed(()=>{
    if(hasConflict())return '候选整合冲突';
    if(verifyFailed())return '候选验证失败';
    if(isDeliveryInterrupted())return reqStateLabels.delivery_interrupted;
    if(req()?.state==='artifact_ready' && req()?.error)return '候选已保留（可重试交付）';
    if(isStopped())return req()?.candidate?'候选处理已停止':'候选生成已停止';
    return '候选已就绪';
  });

  const touch=()=>p.compact || r.mobile;
  const diffHint=()=>p.compact?undefined:'宽屏查看改动';
  const canStopBuild=()=>execution()==='building';
  const hasCandidate=()=>!!req()?.candidate;
  const cardSurfaceClass=()=>r.mobile?'':' rounded-[10px] bg-card border border-border';
  const cardSurfaceStyle=(delivered=false):ViewStyle=>r.mobile
    ? mobileMinimalCardSurface({tone:delivered?'muted':'default',radius:20})
    : (delivered?{}:{boxShadow:softShadow()});
  const warningInsetStyle=():ViewStyle=>{
    const dark=colorScheme()==='dark';
    return {
      borderRadius:r.mobile?14:10,
      backgroundColor:withAlpha(color.tintWarning,dark?(r.mobile?0.58:0.52):(r.mobile?0.78:0.74)),
      borderWidth:1,
      borderColor:withAlpha(color.tintWarningBorder,dark?0.30:0.22)
    };
  };
  const dangerInsetStyle=():ViewStyle=>r.mobile
    ? mobileMinimalCardSurface({tone:'danger',radius:14,shadow:false})
    : {borderWidth:1,borderColor:color.tintDangerBorder};

  const nudgeX=createAnimatedValue(0);
  const nudgeY=createAnimatedValue(0);
  let cardDisposed=false;
  cleanup(()=>{cardDisposed=true;});
  if(p.petNudge){
    const readNudge=p.petNudge;
    let lastNudgeSeq=0;
    effect(()=>{
      const target=readNudge();
      if(!target || target.id!=='candidate-card' || target.seq===lastNudgeSeq || reduceMotion())return;
      lastNudgeSeq=target.seq;
      let alive=true;
      let anim:CompositeAnimation|null=null;
      queueMicrotask(()=>{
        if(!alive || cardDisposed)return;
        anim=Animated.sequence([
          Animated.parallel([
            Animated.timing(nudgeX,{toValue:target.dx,duration:50,easing:'easeOut'}),
            Animated.timing(nudgeY,{toValue:target.dy,duration:50,easing:'easeOut'})
          ]),
          Animated.parallel([
            Animated.spring(nudgeX,{toValue:0,...PET_NUDGE_SPRING}),
            Animated.spring(nudgeY,{toValue:0,...PET_NUDGE_SPRING})
          ])
        ]);
        void anim.start();
      });
      return ()=>{alive=false;anim?.stop();};
    });
  }

  return <View testID="repo-delivery-card"
    style={{minWidth:0,...(reduceMotion() || !p.petNudge?{}:{transform:[{translateX:nudgeX},{translateY:nudgeY}]})}}>
    <If when={isDelivered()} else={
      <If when={isProcessing()} else={
        <View class={`${r.mobile?layoutSpace.cardPadMobile:layoutSpace.cardPadDesktop} ${expanded()?layoutSpace.cardGap:layoutSpace.inlineGap}${cardSurfaceClass()}`}
          style={{minWidth:0,position:'relative',overflow:'hidden',...cardSurfaceStyle()}}>
          <If when={p.milestoneScan!==undefined}>
            <EvidenceScanBeam triggerKey={p.milestoneScan??''} tone="success"/>
          </If>
          <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
            <View class="flex-row items-center gap-2 flex-1" style={{minWidth:120}}>
              <View style={{flexShrink:0}}><StatusDot tone={settledTone()}/></View>
              <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                {settledTitle()}
              </Text>
            </View>
            <If when={hasCandidate() || canExpandSettled()}>
              <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
                <If when={hasCandidate()}>
                  <Action variant="chip" size="sm" compact centered touch={touch()}
                    leadingIcon="fileDiff" label="查看改动" hint={diffHint()}
                    onPress={()=>p.openDiff()}/>
                </If>
                <If when={canExpandSettled()}>
                  <Action variant="chip" size="sm" compact centered touch={touch()}
                    expanded={expanded()}
                    trailingIcon={expanded()?'chevronUp':'chevronDown'}
                    label={expanded()?'收起':'详情'}
                    hint={expanded()?'收起候选详情与次要操作':'展开候选详情与次要操作'}
                    onPress={()=>setDetailsExpanded(!expanded())}/>
                </If>
              </View>
            </If>
          </View>

          <If when={(!p.compact && hasCandidate()) || (!!skipBadge() && !hasConflict())}>
            <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
              <If when={!p.compact && hasCandidate()}>
                <BranchShaPill branch={req()?.branch} sha={req()?.candidate}/>
              </If>
              <If when={!!skipBadge() && !hasConflict()}>
                <SkipVerificationBadge label={skipBadge()}/>
              </If>
            </View>
          </If>

          <CandidateVisualEvidence repo={r} compact={p.compact} onPreview={p.onPreview}/>

          <If when={expanded()?null:collapsedNotice()}>{notice=>
            <View testID="candidate-conversation-summary" class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
              <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
                <View style={{flexShrink:0}}>
                  <If when={notice().tone==='success'} else={<StatusDot tone={notice().tone} pulse={notice().pulse}/>}>
                    <Glyph name="check" size={13} tone="success"/>
                  </If>
                </View>
                <Text class={`flex-1 ${typeClass.caption} `+(notice().tone==='danger'?'text-destructive font-medium':notice().tone==='success'?'text-success font-medium':'text-muted-foreground')}
                  style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {notice().text}
                </Text>
              </View>
              <If when={notice().stopReview} else={
                <If when={notice().commitWorkspace} else={
                  <If when={notice().expandLabel}>{label=>
                    <View style={{flexShrink:0}}>
                      <Action variant={notice().expandVariant??(notice().tone==='muted'?'chip':'tonal')} size="sm" compact centered touch={touch()}
                        label={label()} onPress={()=>setDetailsExpanded(true)}/>
                    </View>
                  }</If>
                }>
                  <View testID="candidate-collapsed-commit-workspace" style={{flexShrink:0}}>
                    <Action variant="tonal" size="sm" compact centered touch={touch()}
                      label="提交改动" disabled={r.busy()} busy={commitBusy()} busyLabel="提交中"
                      onPress={()=>r.openCommitWorkspaceDialog({allowMergeCandidate:true})}/>
                  </View>
                </If>
              }>
                <View style={{flexShrink:0}}>
                  <CoordinatorAction repo={r} action="stop-review" variant="danger-chip" size="sm" compact centered touch={touch()}
                    label="停止"/>
                </View>
              </If>
            </View>
          }</If>

          <If when={expanded()}>
            <If when={settledReqError()}>
              {err=><Text class={captionClass} style={{numberOfLines:3,textOverflow:'ellipsis',userSelect:'text'}}>{err()}</Text>}
            </If>

            <If when={hasVisibleReview()}>
              <ReviewCard now={p.now} compact={p.compact} canMerge={guidance().primary==='merge' && !r.busy()} openDiff={p.openDiff}/>
            </If>

            <If when={autoResolved()}>{info=><View testID="candidate-auto-resolved-conflicts"
              class={`${r.mobile?'':'rounded-[10px] '}${layoutSpace.rowPad} gap-2`}
              style={{minWidth:0,...warningInsetStyle()}}>
              <View class="flex-row items-start gap-2" style={{minWidth:0}}>
                <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="warning"/></View>
                <Text class={`flex-1 ${typeClass.caption} text-foreground/90`} style={{minWidth:0}}>
                  {autoResolvedSummary(info())}
                </Text>
              </View>
              <View class="flex-row flex-wrap gap-2" style={{minWidth:0,paddingLeft:p.compact?0:space.lg}}>
                <Each of={info().paths} key={f=>f}>{path=><Button accessibilityLabel={'查看已解决冲突文件 '+path()}
                  hitSlop={touch()?{top:8,bottom:8,left:4,right:4}:undefined}
                  onPress={()=>p.openDiff(path())}
                  class={`flex-row items-center gap-1 px-2 py-1 rounded-[7px] bg-card border border-border/70 hover:bg-muted active:bg-muted ${focusRingClass}`}
                  style={{minHeight:touch()?28:26,maxWidth:'100%',minWidth:0}}>
                  <View style={{flexShrink:0}}><Glyph name="fileDiff" size={12} tone="warning"/></View>
                  <Text class={`${typeClass.caption} text-foreground`}
                    style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {path()}
                  </Text>
                </Button>}</Each>
              </View>
            </View>}</If>

            <If when={!!guidance().reason}>
              <View class={`${r.mobile?'':'rounded-[10px] '}${layoutSpace.rowPad} flex-row flex-wrap items-center justify-between gap-2`}
                style={{minWidth:0,...warningInsetStyle()}}>
                <View class="flex-row items-start gap-2 flex-1" style={{minWidth:180}}>
                  <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="warning"/></View>
                  <Text class={`flex-1 ${typeClass.caption} text-foreground/90`} style={{minWidth:0}}>
                    {guidance().reason}
                  </Text>
                </View>
                <If when={canCommitWorkspace() || canRefreshWorkspace()}>
                  <View class="flex-row flex-wrap items-center gap-2" style={{flexShrink:0}}>
                    <If when={canCommitWorkspace()}>
                      <View testID="candidate-commit-workspace">
                        <Action variant="primary" size="sm" compact centered touch={touch()}
                          leadingIcon="check" label="提交本地改动"
                          disabled={r.busy()} busy={commitBusy()} busyLabel="正在提交改动"
                          onPress={()=>r.openCommitWorkspaceDialog({allowMergeCandidate:true})}/>
                      </View>
                    </If>
                    <If when={canRefreshWorkspace()}>
                      <Action variant="secondary" size="sm" compact centered touch={touch()}
                        leadingIcon="refresh" label="刷新工作区"
                        disabled={r.busy()} busy={refreshBusy()} busyLabel="正在刷新工作区"
                        onPress={()=>void r.refreshWorkspace()}/>
                    </If>
                  </View>
                </If>
              </View>
            </If>
          </If>

          <If when={hasConflict()} else={
            <CandidateActions repo={r} delivery={guidance().primary} touch={p.compact} expanded={expanded()}/>
          }>
            <View class={cardActionRow} style={{minWidth:0,width:p.compact?'100%':undefined}}>
              <CoordinatorAction repo={r} action="resolve" variant="primary"
                size={p.compact?'lg':'md'} centered={p.compact} touch={touch()} fullWidth={p.compact}
                label="重试解决冲突"/>
            </View>
          </If>

          <If when={expanded()}>
            <If when={isCleanReadyRefresh() || hasHandoffActions()}>
              <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
                <If when={isCleanReadyRefresh()}>
                  <Action variant="ghost" size="sm" centered touch={touch()}
                    leadingIcon="refresh" label="刷新工作区"
                    disabled={r.busy()} busy={refreshBusy()} busyLabel="正在刷新工作区"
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

            <If when={activeDeliveryErr()}>{err=><View testID="repo-delivery-error"
              class={`${r.mobile?layoutSpace.rowPad:`rounded-[10px] ${layoutSpace.rowPad} bg-destructive/10`} gap-2`}
              style={{minWidth:0,...dangerInsetStyle()}}>
              <View class="flex-row items-start justify-between gap-2">
                <View class="flex-row items-start gap-2 flex-1" style={{minWidth:0}}>
                  <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="danger"/></View>
                  <Text class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>{err().title}</Text>
                </View>
                <View style={{flexShrink:0}}>
                  <IconButton size="sm" compact touch={touch()} icon="close" label="关闭提示" onPress={r.clearDeliveryError}/>
                </View>
              </View>
              <If when={err().conflicts.length>0}>
                <View class="flex-row flex-wrap gap-2" style={{minWidth:0,paddingLeft:p.compact?0:space.lg}}>
                  <Each of={err().conflicts} key={f=>f}>{path=><Button accessibilityLabel={'查看冲突文件 '+path()}
                    hitSlop={touch()?{top:8,bottom:8,left:4,right:4}:undefined}
                    onPress={()=>p.openDiff(path())}
                    class={`flex-row items-center gap-1 px-2 py-1 rounded-[7px] bg-card border border-border/70 hover:bg-muted active:bg-muted ${focusRingClass}`}
                    style={{minHeight:touch()?28:26,maxWidth:'100%',minWidth:0}}>
                    <View style={{flexShrink:0}}><Glyph name="file" size={12} tone="danger"/></View>
                    <Text class={`${typeClass.caption} text-foreground`}
                      style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{path()}</Text>
                  </Button>}</Each>
                </View>
              </If>
              <If when={!!err().hint}>
                <Text class={captionClass} style={{paddingLeft:p.compact?0:space.lg}}>{err().hint}</Text>
              </If>
              <If when={!!err().detail}>
                <View style={{paddingLeft:p.compact?0:space.lg}}>
                  <Collapsible open={showDeliveryDetail()} reveal revealSpring={spring.fluid} content={
                    <View class="pt-2">
                      <View class="rounded-md bg-card/90 p-2">
                        <Text class={captionClass} style={codeFont}>{err().detail}</Text>
                      </View>
                    </View>
                  }>
                    <InlineAction id="toggle-delivery-error-detail" size={12} expanded={showDeliveryDetail()}
                      label={showDeliveryDetail()?'收起日志':'查看日志'}
                      onPress={()=>setShowDeliveryDetail(!showDeliveryDetail())}/>
                  </Collapsible>
                </View>
              </If>
            </View>}</If>
          </If>
        </View>
      }>
        <View class={`${r.mobile?layoutSpace.cardPadMobile:layoutSpace.cardPadDesktop} ${expanded()?layoutSpace.cardGap:layoutSpace.inlineGap}${cardSurfaceClass()}`}
          style={{minWidth:0,position:'relative',overflow:'hidden',...cardSurfaceStyle()}}>
          <If when={p.milestoneScan!==undefined}>
            <EvidenceScanBeam triggerKey={p.milestoneScan??''} tone="success"/>
          </If>
          <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
            <View class="flex-row items-center gap-2 flex-1" style={{minWidth:120}}>
              <View style={{flexShrink:0}}><StatusDot tone={showProgress()?'primary':'warning'} pulse={showProgress()}/></View>
              <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:expanded()?2:1,textOverflow:'ellipsis'}}>
                {processingTitle()}
              </Text>
            </View>
            <If when={!!primaryElapsedText() || hasCandidate() || canExpandProcessing()}>
              <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
                <If when={!!primaryElapsedText()}>
                  <Text class={captionClass} style={{...tabular,flexShrink:0,numberOfLines:1,marginRight:space.xs}}>
                    {primaryElapsedText()}
                  </Text>
                </If>
                <If when={hasCandidate()}>
                  <Action variant="chip" size="sm" compact centered touch={touch()}
                    leadingIcon="fileDiff" label="查看改动" hint={diffHint()}
                    onPress={()=>p.openDiff()}/>
                </If>
                <If when={canExpandProcessing()}>
                  <Action variant="chip" size="sm" compact centered touch={touch()}
                    expanded={expanded()}
                    trailingIcon={expanded()?'chevronUp':'chevronDown'}
                    label={expanded()?'收起':'审查'}
                    hint={expanded()?'收起审查记录':'展开查看审查记录'}
                    onPress={()=>setDetailsExpanded(!expanded())}/>
                </If>
              </View>
            </If>
          </View>

          <If when={showProgress()}>
            <AppProgress indeterminate tone="primary" accessibilityLabel="候选处理进度" class="w-full"/>
          </If>

          <If when={!!processingHint()}>
            <Text class={captionClass} style={{opacity:0.88,minWidth:0,numberOfLines:expanded()?2:1,textOverflow:'ellipsis'}}>
              {processingHint()}
            </Text>
          </If>

          <If when={(!p.compact && hasCandidate()) || !!skipBadge()}>
            <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
              <If when={!p.compact && hasCandidate()}>
                <BranchShaPill branch={req()?.branch} sha={req()?.candidate}/>
              </If>
              <If when={skipBadge()}>
                <SkipVerificationBadge label={skipBadge()}/>
              </If>
            </View>
          </If>

          <CandidateVisualEvidence repo={r} compact={p.compact} onPreview={p.onPreview} allowRework={false}/>

          <If when={expanded() && hasVisibleReview()}>
            <ReviewCard now={p.now} compact={p.compact} canMerge={false} openDiff={p.openDiff}/>
          </If>

          <If when={canStopBuild()}>
            <If when={p.compact} else={
              <View class={cardActionRow} style={{minWidth:0}}>
                <CoordinatorAction repo={r} action="stop" variant="danger" size="md" centered touch={r.mobile}
                  leadingIcon="stop" label="停止整合"/>
              </View>
            }>
              <View class="flex-row items-center gap-2 pt-1" style={{minWidth:0,width:'100%'}}>
                <View class="flex-1" style={{minWidth:0}}>
                  <CoordinatorAction repo={r} action="stop" variant="danger" size="md" centered touch fullWidth
                    leadingIcon="stop" label="停止整合"/>
                </View>
              </View>
            </If>
          </If>
        </View>
      </If>
    }>
      <View class={`${r.mobile?'px-4 py-3':layoutSpace.rowPad} flex-row items-center justify-between gap-2${cardSurfaceClass()}`}
        style={{minWidth:0,position:'relative',overflow:'hidden',...cardSurfaceStyle(true)}}>
        <If when={p.milestoneScan!==undefined}>
          <EvidenceScanBeam triggerKey={p.milestoneScan??''} tone="success"/>
        </If>
        <View class="flex-row flex-wrap items-center gap-2 flex-1" style={{minWidth:0}}>
          <View style={{flexShrink:0,...(reduceMotion() || !p.deliveredCheckScale?{}:{transform:[{scale:p.deliveredCheckScale}]})}}>
            <Glyph name="check" size={15} tone="success"/>
          </View>
          <Text class="text-foreground" style={{...chatType.role,flexShrink:0}}>
            {execution()==='merged'?'已合并到分支':'已应用到工作区'}
          </Text>
          <If when={!p.compact && hasCandidate()}>
            <BranchShaPill branch={req()?.branch} sha={req()?.candidate}/>
          </If>
          <If when={skippedResult()}>
            <SkipVerificationBadge label={skippedResult()}/>
          </If>
        </View>
        <If when={hasCandidate()}>
          <View style={{flexShrink:0}}>
            <Action variant="chip" size="sm" compact centered touch={touch()}
              leadingIcon="fileDiff" label="查看改动" hint={diffHint()}
              onPress={()=>p.openDiff()}/>
          </View>
        </If>
      </View>
    </If>
  </View>;
}
