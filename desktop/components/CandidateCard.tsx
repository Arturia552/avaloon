import {colorScheme,computed,linkedSignal,reduceMotion,Text,View,type AnimatedValue,type ViewStyle} from 'nsh';
import {Button} from 'nsh/base';
import {activityTitle,isAgentOperation} from '../../shared/tasks';
import {
  Action,AppProgress,Collapsible,EvidenceScanBeam,Glyph,IconButton,InlineAction,StatusDot,
  captionClass,chatType,codeFont,color,focusRingClass,formatDuration,layoutSpace,mobileMinimalCardSurface,softShadow,
  space,spring,tabular,tooltip,typeClass,withAlpha,type SemanticTone
} from '../../shared/ui';
import {
  candidateReviewLabel,deliveryGuidance,hasCandidateConflict,parseDeliveryError,reqStateLabels,
  skipFullVerificationOf,skipModuleVerificationOf,
  type AutoResolvedConflicts,type RepoStore
} from '../store/repoStore';
import {CandidateActions,cardActionRow,CoordinatorAction} from './CoordinatorAction';
import {createCandidateReviewCard} from './CandidateReview';

const autoResolvedSourceLabels:Record<AutoResolvedConflicts['source'],string>={
  synthesis:'候选整合时',
  delivery:'交付合并时',
  rebase:'重建候选时'
};

function autoResolvedSummary(info:AutoResolvedConflicts,inspector=true){
  const prefix=autoResolvedSourceLabels[info.source]??'候选整合时';
  return inspector
    ? `${prefix}已自动解决 ${info.paths.length} 个文件的冲突，点击文件可查看改动`
    : `${prefix}已自动解决 ${info.paths.length} 个文件的冲突`;
}

export function SkipVerificationBadge(p:{module?:boolean;full?:boolean}={}){
  const label=()=>{
    const mod=p.module,full=p.full;
    if(mod && !full)return '已跳过模块检查';
    if(full && !mod)return '已跳过全量测试';
    return '已跳过验证';
  };
  return <View class="flex-row items-center gap-1 px-2 py-1 rounded-[7px] bg-warning/12" style={{flexShrink:0}}>
    <StatusDot tone="warning"/>
    <Text class={`${typeClass.micro} font-semibold text-warning`}>{label()}</Text>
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
  surface:'conversation'|'inspector';
  compact:boolean;
  mobileGlass?:boolean;
  now:()=>number;
  openDiff:(file?:string)=>void;
  milestoneScan?:string;
  deliveredCheckScale?:AnimatedValue;
};

type ConversationNotice={
  tone:SemanticTone;
  pulse?:boolean;
  text:string;
  inspectorLabel?:string;
  inspectorVariant?:'tonal'|'chip';
  stopReview?:boolean;
};

export function CandidateCard(p:CandidateCardProps){
  const r=p.repo;
  const req=r.selectedRequirement;
  const snap=r.snapshot;
  const rid=r.requirement;
  const showDeliveryDetail=linkedSignal(()=>{void r.deliveryError();return false;});
  const inConversation=()=>p.surface==='conversation';

  const work=computed(()=>(snap()?.tasks??[]).filter(t=>t.requirement===rid() && !!t.enabled));
  const execution=computed(()=>req()?.executionState??req()?.state);
  const review=()=>req()?.candidateReview??null;
  const isDelivered=computed(()=>execution()==='merged' || execution()==='applied');
  const isStopped=computed(()=>execution()==='stopped');
  const isProcessing=computed(()=>!isDelivered() && !isStopped() && (execution()==='building' || execution()==='delivering'));
  const hasConflict=computed(()=>hasCandidateConflict(req(),work()));
  const verifyFailed=computed(()=>req()?.state==='failed' && !!req()?.candidate);
  const isDeliveryInterrupted=computed(()=>execution()==='delivery_interrupted' || req()?.state==='delivery_interrupted');
  const skipModuleVerification=computed(()=>skipModuleVerificationOf(req()));
  const skipFullVerification=computed(()=>skipFullVerificationOf(req()));
  const skipAnyVerification=computed(()=>skipModuleVerification() || skipFullVerification());
  const guidance=computed(()=>deliveryGuidance(req(),r.repo()));
  const canRefreshWorkspace=computed(()=>req()?.state==='artifact_ready' && !!req()?.candidate);
  const refreshBusy=()=>r.actionBusy('refresh-workspace');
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

  const conversationNotice=computed<ConversationNotice|null>(():ConversationNotice|null=>{
    const err=activeDeliveryErr();
    if(err){
      return {tone:'danger',text:err.title,inspectorLabel:'在检查器处理'};
    }
    const resolved=autoResolved();
    if(resolved){
      return {tone:'warning',text:autoResolvedSummary(resolved,false),inspectorLabel:'在检查器处理'};
    }
    const guide=guidance().reason;
    if(guide){
      return {tone:'warning',text:guide,inspectorLabel:'在检查器处理'};
    }
    const reqErr=req()?.error?.trim();
    if(reqErr && (hasConflict() || verifyFailed() || isDeliveryInterrupted() || req()?.state==='artifact_ready')){
      const firstLine=reqErr.split(/\r?\n/)[0]?.trim() || reqErr;
      return {
        tone:hasConflict() || verifyFailed() || isDeliveryInterrupted()?'danger':'warning',
        text:firstLine,
        inspectorLabel:'在检查器处理'
      };
    }
    const rev=review();
    if(rev?.status==='running'){
      const dur=reviewStartedAt()>0?formatDuration(Math.max(0,p.now()-reviewStartedAt()),true):'';
      return {tone:'primary',pulse:true,text:candidateReviewLabel(rev)+(dur?' · '+dur:''),stopReview:true};
    }
    if(rev?.status==='succeeded' && rev.findings.length>0 && !rev.submission){
      return {tone:'muted',text:`AI 审查给出 ${rev.findings.length} 项建议`,inspectorLabel:'查看建议',inspectorVariant:'tonal'};
    }
    if(rev?.status==='failed'){
      return {tone:'muted',text:rev.error?.trim() || '候选审查失败',inspectorLabel:'在检查器查看',inspectorVariant:'chip'};
    }
    if(rev?.status==='succeeded' && rev.findings.length===0 && !rev.submission){
      return {tone:'success',text:candidateReviewLabel(rev)};
    }
    return null;
  });

  const buildEvents=computed(()=>{
    if(execution()!=='building' || req()?.buildView!==undefined)return [] as NonNullable<ReturnType<RepoStore['snapshot']>>['timeline'];
    const all=(snap()?.timeline??[]).filter(e=>e.requirement===rid() && !e.task && !!e.attempt?.startsWith('build:'));
    const latestAttempt=req()?.candidateRun?'build:'+req()?.candidateRun:all.at(-1)?.attempt;
    return latestAttempt?all.filter(e=>e.attempt===latestAttempt):[];
  });
  const explicitBuildStage=computed(()=>{
    if(execution()!=='building')return '';
    const view=req()?.buildView;
    if(view!==undefined)return view?.stage?.trim()||'';
    const rows=buildEvents();
    return rows.findLast(e=>['stage','delivery_reason'].includes(e.event.kind) && !!e.event.text)?.event.text?.trim()||'';
  });
  const buildStartedAt=computed(()=>{
    if(execution()!=='building')return 0;
    const view=req()?.buildView;
    if(view!==undefined)return view?.startedAt??0;
    return buildEvents()[0]?.at??0;
  });
  const primaryElapsedText=computed(()=>{
    if(execution()==='building' && buildStartedAt()>0){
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

  const diffHint=()=>p.compact?undefined:'宽屏查看改动';
  const canStopBuild=()=>execution()==='building';
  const hasCandidate=()=>!!req()?.candidate;
  const hasProcessingActions=()=>inConversation()?canStopBuild():(hasCandidate() || canStopBuild());
  const detailToggleId=()=>p.surface==='conversation'?'toggle-delivery-error-detail':'inspector-toggle-delivery-error-detail';
  const isMobileCard=()=>!!p.mobileGlass || r.mobile;
  const cardSurfaceClass=()=>isMobileCard()?'':' rounded-[10px] bg-card border border-border';
  const cardSurfaceStyle=(delivered=false):ViewStyle=>isMobileCard()
    ? mobileMinimalCardSurface({tone:delivered?'muted':'default',radius:20})
    : (delivered?{}:{boxShadow:softShadow()});
  const warningInsetStyle=():ViewStyle=>{
    const dark=colorScheme()==='dark';
    return {
      borderRadius:isMobileCard()?14:10,
      backgroundColor:withAlpha(color.tintWarning,dark?(isMobileCard()?0.58:0.52):(isMobileCard()?0.78:0.74)),
      borderWidth:1,
      borderColor:withAlpha(color.tintWarningBorder,dark?0.30:0.22)
    };
  };
  const dangerInsetStyle=():ViewStyle=>isMobileCard()
    ? mobileMinimalCardSurface({tone:'danger',radius:14,shadow:false})
    : {borderWidth:1,borderColor:color.tintDangerBorder};
  const openTasksInspector=()=>r.openInspector({kind:'tasks'});

  return <View testID={inConversation()?'repo-delivery-card':'inspector-delivery-card'} style={{minWidth:0}}>
    <If when={isDelivered()} else={
      <If when={isProcessing()} else={
        <View class={`${isMobileCard()?layoutSpace.cardPadMobile:layoutSpace.cardPadDesktop} ${inConversation()?layoutSpace.inlineGap:layoutSpace.cardGap}${cardSurfaceClass()}`}
          style={{minWidth:0,position:'relative',overflow:'hidden',...cardSurfaceStyle()}}>
          <If when={p.milestoneScan!==undefined}>
            <EvidenceScanBeam triggerKey={p.milestoneScan??''} tone="success"/>
          </If>
          <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
            <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
              <View style={{flexShrink:0}}><StatusDot tone={settledTone()}/></View>
              <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                {settledTitle()}
              </Text>
            </View>
            <If when={(!inConversation() && isCleanReadyRefresh()) || hasCandidate()}>
              <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
                <If when={!inConversation() && isCleanReadyRefresh()}>
                  <IconButton size="sm" compact touch={p.compact} icon="refresh"
                    label={refreshBusy()?'正在刷新工作区':'刷新工作区'}
                    disabled={r.busy()} busy={refreshBusy()}
                    onPress={()=>void r.refreshWorkspace()}/>
                </If>
                <If when={hasCandidate()}>
                  <Action variant="chip" size="sm" compact centered touch={p.compact}
                    leadingIcon="fileDiff" label="查看改动" hint={diffHint()}
                    onPress={()=>p.openDiff()}/>
                </If>
              </View>
            </If>
          </View>

          <If when={(!p.compact && hasCandidate()) || (!inConversation() && skipAnyVerification() && !hasConflict())}>
            <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
              <If when={!p.compact && hasCandidate()}>
                <BranchShaPill branch={req()?.branch} sha={req()?.candidate}/>
              </If>
              <If when={!inConversation() && skipAnyVerification() && !hasConflict()}>
                <SkipVerificationBadge module={skipModuleVerification()} full={skipFullVerification()}/>
              </If>
            </View>
          </If>

          <If when={inConversation()} else={<>
            <If when={hasConflict() && req()?.error}>
              {err=><Text class={captionClass} style={{numberOfLines:3,textOverflow:'ellipsis'}}>{err()}</Text>}
            </If>

            <ReviewCard now={p.now} compact={p.compact} canMerge={guidance().primary==='merge' && !r.busy()} mobileGlass={p.mobileGlass}/>

            <If when={autoResolved()}>{info=><View testID="candidate-auto-resolved-conflicts"
              class={`${isMobileCard()?'':'rounded-[10px] '}${layoutSpace.rowPad} gap-2`}
              style={{minWidth:0,...warningInsetStyle()}}>
              <View class="flex-row items-start gap-2" style={{minWidth:0}}>
                <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="warning"/></View>
                <Text class={`flex-1 ${typeClass.caption} text-foreground/90`} style={{minWidth:0}}>
                  {autoResolvedSummary(info())}
                </Text>
              </View>
              <View class="flex-row flex-wrap gap-2" style={{minWidth:0,paddingLeft:p.compact?0:space.lg}}>
                <Each of={info().paths} key={f=>f}>{path=><Button accessibilityLabel={'查看已解决冲突文件 '+path()}
                  tooltip={tooltip('在代码改动中查看 '+path())}
                  hitSlop={p.compact?{top:8,bottom:8,left:4,right:4}:undefined}
                  onPress={()=>p.openDiff(path())}
                  class={`flex-row items-center gap-1 px-2 py-1 rounded-[7px] bg-card border border-border/70 hover:bg-muted active:bg-muted ${focusRingClass}`}
                  style={{minHeight:p.compact?28:26,maxWidth:'100%',minWidth:0}}>
                  <View style={{flexShrink:0}}><Glyph name="fileDiff" size={12} tone="warning"/></View>
                  <Text class={`${typeClass.caption} text-foreground`}
                    style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {path()}
                  </Text>
                </Button>}</Each>
              </View>
            </View>}</If>

            <If when={!!guidance().reason}>
              <View class={`${isMobileCard()?'':'rounded-[10px] '}${layoutSpace.rowPad} flex-row flex-wrap items-center justify-between gap-2`}
                style={{minWidth:0,...warningInsetStyle()}}>
                <View class="flex-row items-start gap-2 flex-1" style={{minWidth:180}}>
                  <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="warning"/></View>
                  <Text class={`flex-1 ${typeClass.caption} text-foreground/90`} style={{minWidth:0}}>
                    {guidance().reason}
                  </Text>
                </View>
                <If when={canRefreshWorkspace()}>
                  <Action variant="secondary" size="sm" compact centered touch={p.compact}
                    leadingIcon="refresh" label="刷新工作区"
                    disabled={r.busy()} busy={refreshBusy()} busyLabel="正在刷新工作区"
                    onPress={()=>void r.refreshWorkspace()}/>
                </If>
              </View>
            </If>

            <If when={hasConflict()} else={<>
              <CandidateActions repo={r} delivery={guidance().primary} touch={p.compact} conversationCard={false}/>
              <If when={!r.mobile && r.canHandoff() && !r.sessionHandedOff()}>
                <View class="flex-row flex-wrap items-center gap-2">
                  <Action variant="ghost" size="sm" centered label="迁移会话到其他 PC"
                    onPress={()=>r.requestHandoff('transfer')}/>
                  <If when={hasCandidate()}>
                    <Action variant="ghost" size="sm" centered label="仅投递补丁到其他 PC"
                      onPress={()=>r.requestHandoff('patch')}/>
                  </If>
                </View>
              </If>
            </>}>
              <View class={cardActionRow} style={{minWidth:0,width:p.compact?'100%':undefined}}>
                <CoordinatorAction repo={r} action="resolve" variant="primary"
                  size={p.compact?'lg':'md'} centered={p.compact} touch={p.compact} fullWidth={p.compact}
                  label="重试解决冲突"/>
              </View>
            </If>

            <If when={activeDeliveryErr()}>{err=><View testID="repo-delivery-error"
              class={`${isMobileCard()?layoutSpace.rowPad:`rounded-[10px] ${layoutSpace.rowPad} bg-destructive/10`} gap-2`}
              style={{minWidth:0,...dangerInsetStyle()}}>
              <View class="flex-row items-start justify-between gap-2">
                <View class="flex-row items-start gap-2 flex-1" style={{minWidth:0}}>
                  <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="danger"/></View>
                  <Text class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>{err().title}</Text>
                </View>
                <View style={{flexShrink:0}}>
                  <IconButton size="sm" compact touch={p.compact} icon="close" label="关闭提示" onPress={r.clearDeliveryError}/>
                </View>
              </View>
              <If when={err().conflicts.length>0}>
                <View class="flex-row flex-wrap gap-2" style={{paddingLeft:space.lg}}>
                  <Each of={err().conflicts} key={f=>f}>{path=><Button accessibilityLabel={'查看冲突文件 '+path()} tooltip={tooltip('在代码改动中查看 '+path())}
                    hitSlop={p.compact?8:undefined}
                    onPress={()=>p.openDiff(path())}
                    class={`flex-row items-center gap-1 px-2 py-1 rounded-[7px] bg-card border border-border/70 hover:bg-muted active:bg-muted ${focusRingClass}`}
                    style={{minHeight:26}}>
                    <Glyph name="file" size={12} tone="danger"/>
                    <Text class={`${typeClass.caption} text-foreground`} style={codeFont}>{path()}</Text>
                  </Button>}</Each>
                </View>
              </If>
              <If when={!!err().hint}>
                <Text class={captionClass} style={{paddingLeft:space.lg}}>{err().hint}</Text>
              </If>
              <If when={!!err().detail}>
                <View style={{paddingLeft:space.lg}}>
                  <Collapsible open={showDeliveryDetail()} reveal revealSpring={spring.fluid} content={
                    <View class="pt-2">
                      <View class="rounded-md bg-card/90 p-2">
                        <Text class={captionClass} style={codeFont}>{err().detail}</Text>
                      </View>
                    </View>
                  }>
                    <InlineAction id={detailToggleId()} size={12} expanded={showDeliveryDetail()}
                      label={showDeliveryDetail()?'收起日志':'查看日志'}
                      onPress={()=>showDeliveryDetail.set(!showDeliveryDetail())}/>
                  </Collapsible>
                </View>
              </If>
            </View>}</If>
          </>}>
            <>
              <If when={conversationNotice()}>{notice=>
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
                    <If when={notice().inspectorLabel}>{label=>
                      <View style={{flexShrink:0}}>
                        <Action variant={notice().inspectorVariant??(notice().tone==='muted'?'chip':'tonal')} size="sm" compact centered touch={p.compact}
                          label={label()} onPress={openTasksInspector}/>
                      </View>
                    }</If>
                  }>
                    <View style={{flexShrink:0}}>
                      <CoordinatorAction repo={r} action="stop-review" variant="danger-chip" size="sm" compact centered touch={p.compact}
                        disabled={r.sessionReadOnly()} label="停止"/>
                    </View>
                  </If>
                </View>
              }</If>

              <If when={hasConflict()} else={
                <CandidateActions repo={r} delivery={guidance().primary} touch={p.compact} conversationCard/>
              }>
                <View class={cardActionRow} style={{minWidth:0,width:p.compact?'100%':undefined}}>
                  <CoordinatorAction repo={r} action="resolve" variant="primary"
                    size={p.compact?'lg':'md'} centered={p.compact} touch={p.compact} fullWidth={p.compact}
                    label="重试解决冲突"/>
                </View>
              </If>
            </>
          </If>
        </View>
      }>
        <View class={`${isMobileCard()?layoutSpace.cardPadMobile:layoutSpace.cardPadDesktop} ${inConversation()?layoutSpace.inlineGap:layoutSpace.cardGap}${cardSurfaceClass()}`}
          style={{minWidth:0,position:'relative',overflow:'hidden',...cardSurfaceStyle()}}>
          <If when={p.milestoneScan!==undefined}>
            <EvidenceScanBeam triggerKey={p.milestoneScan??''} tone="success"/>
          </If>
          <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
            <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
              <View style={{flexShrink:0}}><StatusDot tone="primary" pulse/></View>
              <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:inConversation()?1:2,textOverflow:'ellipsis'}}>
                {processingTitle()}
              </Text>
            </View>
            <View class="flex-row items-center gap-2" style={{flexShrink:0}}>
              <If when={!!primaryElapsedText()}>
                <Text class={captionClass} style={{...tabular,flexShrink:0,numberOfLines:1}}>
                  {primaryElapsedText()}
                </Text>
              </If>
              <If when={inConversation() && hasCandidate()}>
                <Action variant="chip" size="sm" compact centered touch={p.compact}
                  leadingIcon="fileDiff" label="查看改动" hint={diffHint()}
                  onPress={()=>p.openDiff()}/>
              </If>
            </View>
          </View>

          <AppProgress indeterminate tone="primary" accessibilityLabel="候选处理进度" class="w-full"/>

          <If when={!!processingHint()}>
            <Text class={captionClass} style={{opacity:0.88,minWidth:0,numberOfLines:inConversation()?1:2,textOverflow:'ellipsis'}}>
              {processingHint()}
            </Text>
          </If>

          <If when={(!p.compact && hasCandidate()) || (!inConversation() && skipAnyVerification())}>
            <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
              <If when={!p.compact && hasCandidate()}>
                <BranchShaPill branch={req()?.branch} sha={req()?.candidate}/>
              </If>
              <If when={!inConversation() && skipAnyVerification()}>
                <SkipVerificationBadge module={skipModuleVerification()} full={skipFullVerification()}/>
              </If>
            </View>
          </If>

          <If when={!inConversation()}>
            <ReviewCard now={p.now} compact={p.compact} canMerge={false} mobileGlass={p.mobileGlass}/>
          </If>

          <If when={hasProcessingActions()}>
            <If when={p.compact} else={
              <View class={cardActionRow} style={{minWidth:0}}>
                <If when={!inConversation() && hasCandidate()}>
                  <Action shape="card" variant="secondary" size="md" centered touch={false}
                    leadingIcon="fileDiff" label="查看改动" hint={diffHint()}
                    onPress={()=>p.openDiff()}/>
                </If>
                <If when={canStopBuild()}>
                  <CoordinatorAction repo={r} action="stop" variant="danger" size="md" centered touch={false}
                    leadingIcon="stop" label="停止整合"/>
                </If>
              </View>
            }>
              <View class="flex-row items-center gap-2 pt-1" style={{minWidth:0,width:'100%'}}>
                <If when={!inConversation() && hasCandidate()}>
                  <View class="flex-1" style={{minWidth:0}}>
                    <Action shape="card" variant="secondary" size="md" centered touch fullWidth
                      leadingIcon="fileDiff" label="查看改动" hint={diffHint()}
                      onPress={()=>p.openDiff()}/>
                  </View>
                </If>
                <If when={canStopBuild()}>
                  <View class="flex-1" style={{minWidth:0}}>
                    <CoordinatorAction repo={r} action="stop" variant="danger" size="md" centered touch fullWidth
                      leadingIcon="stop" label="停止整合"/>
                  </View>
                </If>
              </View>
            </If>
          </If>
        </View>
      </If>
    }>
      <View class={`${isMobileCard()?'px-4 py-3':layoutSpace.rowPad} flex-row items-center justify-between gap-2${cardSurfaceClass()}`}
        style={{minWidth:0,position:'relative',overflow:'hidden',...cardSurfaceStyle(true)}}>
        <If when={p.milestoneScan!==undefined}>
          <EvidenceScanBeam triggerKey={p.milestoneScan??''} tone="success"/>
        </If>
        <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
          <View style={{flexShrink:0,...(reduceMotion() || !p.deliveredCheckScale?{}:{transform:[{scale:p.deliveredCheckScale}]})}}>
            <Glyph name="check" size={15} tone="success"/>
          </View>
          <Text class="text-foreground" style={{...chatType.role,flexShrink:0}}>
            {execution()==='merged'?'已合并到分支':'已应用到工作区'}
          </Text>
          <If when={!p.compact && hasCandidate()}>
            <BranchShaPill branch={req()?.branch} sha={req()?.candidate}/>
          </If>
        </View>
        <If when={hasCandidate()}>
          <View style={{flexShrink:0}}>
            <Action variant="chip" size="sm" compact centered touch={p.compact}
              leadingIcon="fileDiff" label="查看改动" hint={diffHint()}
              onPress={()=>p.openDiff()}/>
          </View>
        </If>
      </View>
    </If>
  </View>;
}
