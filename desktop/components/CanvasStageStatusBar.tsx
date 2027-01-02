import {computed,keyboardFrame,linkedSignal,reduceMotion,Text,untracked,View} from 'nsh';
import {Button} from 'nsh/base';
import {
  Action,AppProgress,AppScroll,Collapsible,Glyph,IconButton,StatusDot,
  captionClass,codeFont,color,easeOutCurve,focusRingClass,hapticImpact,hapticSelection,layoutSpace,mobileControlMetrics,mobileMinimalCardSurface,
  motion,pressTransition,radius,softShadow,space,spring,tabular,toneTextClass,typeClass,type SemanticTone
} from '../../shared/ui';
import {
  selectCanvasBuildView,
  shouldShowCandidate,
  type CanvasBuildFileItem,
  type CanvasBuildView,
  type CanvasStageStatusInput,
  type CanvasStageStatusModel,
  type RepoStore
} from '../store/repoStore';
import {QuestionOptions} from './QuestionOptions';

export type CanvasStageStatusBarProps={
  repo:RepoStore;
  compact:()=>boolean;
  gutter:()=>number;
  buildView?:()=>CanvasBuildView|null;
  selected?:()=>number[];
  onToggleOption?:(index:number)=>void;
  onSelectFile?:(target:{canvasId:string;path:string})=>void;
  onBackToChat:()=>void;
};

const EMPTY_BUILD_ITEMS:CanvasBuildFileItem[]=[];

function resolveStatusTone(tone:CanvasStageStatusModel['tone']):SemanticTone{
  switch(tone){
    case 'primary':
    case 'success':
    case 'warning':
    case 'danger':
    case 'muted':
      return tone;
    default:
      return 'default';
  }
}

function buildItemStatusMeta(item:CanvasBuildFileItem):{tone:SemanticTone;activity:'static'|'running'|'waiting';label:string}{
  switch(item.status){
    case 'ready':
      return {tone:'success',activity:'static',label:'已就绪'};
    case 'writing':
      return {tone:'primary',activity:'running',label:item.stage?.trim() || '编写中'};
    case 'error':
      return {tone:'danger',activity:'static',label:'出错'};
    default:
      return {tone:'muted',activity:'waiting',label:item.stage?.trim() || '等待中'};
  }
}

export function CanvasStageStatusBar(p:CanvasStageStatusBarProps){
  const r=p.repo;
  const isCompact=()=>r.mobile || p.compact();
  const req=()=>r.selectedRequirement();

  const activeStageCanvas=computed(()=>{
    const list=r.canvases();
    const explicit=r.stageCanvasId()??'';
    if(explicit){
      const matched=list.find(item=>item.id===explicit);
      if(matched)return matched;
    }
    return list.find(item=>!item.archived)??list[0]??null;
  });

  const buildView=computed<CanvasBuildView|null>(()=>{
    if(p.buildView)return p.buildView();
    const active=activeStageCanvas();
    return selectCanvasBuildView(req(),{
      canvasId:active?.id??r.stageCanvasId(),
      canvasSlug:active?.slug
    });
  });

  const buildItems=computed<CanvasBuildFileItem[]>(()=>buildView()?.items??EMPTY_BUILD_ITEMS);
  const buildCanvasId=computed(()=>buildView()?.canvasId || activeStageCanvas()?.id || r.stageCanvasId() || '');
  const buildCanvasKey=computed(()=>`${buildView()?.canvasSlug??''}\0${buildView()?.canvasId??''}`);
  const buildListOpen=linkedSignal<boolean>(()=>{
    void r.draftKey();
    void buildCanvasKey();
    return false;
  });

  const latestAssistant=computed(()=>{
    const list=r.messages();
    for(let i=list.length-1;i>=0;i--){
      const msg=list[i];
      if(msg.role!=='user' && msg.id!=null && msg.content.trim().length>0){
        return msg;
      }
    }
    return null;
  });

  const dismissedReplyId=linkedSignal<number|null>(()=>{
    void r.draftKey();
    return untracked(()=>latestAssistant()?.id??null);
  });

  const rawError=computed(()=>req()?.error?.trim() || r.deliveryError()?.raw?.trim() || '');
  const dismissedError=linkedSignal<boolean>(()=>{
    void r.draftKey();
    void rawError();
    return false;
  });

  const stopAction=computed<'stop-analysis'|'stop'|null>(()=>{
    if(r.readOnly() || r.disconnected())return null;
    const current=req();
    if(current?.state==='planning' || current?.nativeLive || r.interrupting() || r.actionBusy('stop-analysis')){
      return 'stop-analysis';
    }
    const exec=current?.executionState??current?.state;
    if(!r.mobile && (exec==='running' || exec==='pausing' || !!current?.candidateRun)){
      return 'stop';
    }
    return null;
  });

  const stopping=computed(()=>Boolean(
    req()?.stopping
    || r.actionBusy('stop-analysis')
    || (!r.mobile && r.actionBusy('stop'))
  ));

  const statusInput=computed<CanvasStageStatusInput>(()=>{
    const current=req();
    const tasks=r.enabledSessionTasks();
    const activeTaskCount=tasks.reduce((sum,task)=>sum+(task.state==='running'?1:0),0);
    const live=r.liveStream();
    const liveText=live?.text?.trim() || '';
    const liveExcerpt=liveText
      || current?.buildView?.lastEvent?.text?.trim()
      || current?.analysisGroups?.at(-1)?.summary?.trim()
      || current?.analysisSteps?.at(-1)?.label?.trim()
      || null;
    const question=r.activeQuestion();
    const latestDiscussion=r.messages().at(-1)?.discussion;
    const discussionSummary=latestDiscussion?.question?.trim() || latestDiscussion?.summary?.trim() || null;
    const hasCandidate=shouldShowCandidate(current,tasks);
    const review=current?.candidateReview;
    const candidateSummary=review?.status==='running'
      ? 'AI 审查运行中'
      : review?.findings?.length
        ? `AI 审查发现 ${review.findings.length} 条建议`
        : current?.candidate
          ? `候选提交 ${current.candidate.slice(0,7)} 待审查合并`
          : null;
    const reply=latestAssistant();
    const errorMessage=rawError() || null;
    const build=buildView();
    const execState=current?.executionState??current?.state??'';
    const settledOrStopped=execState==='stopped' || execState==='paused'
      || execState==='completed' || execState==='merged' || execState==='applied';
    const activeBuild=build && (!!build.activeLabel || !settledOrStopped)?build:null;
    return {
      sessionState:current?.state??'',
      executionState:current?.executionState??null,
      sessionBusy:Boolean(r.discussing() || r.interrupting() || current?.nativeLive || r.actionBusy('discuss')),
      streaming:liveText.length>0,
      stopping:stopping(),
      canStop:!!stopAction() && !stopping(),
      activeTaskCount,
      liveExcerpt,
      errorMessage,
      hasQuestion:!!question,
      questionPrompt:question?.prompt??null,
      discussionStatus:latestDiscussion?.status??null,
      discussionSummary,
      hasPendingPlan:current?.state==='ready',
      hasCandidate,
      candidateSummary,
      lastReplyId:reply?.id??null,
      lastReplyExcerpt:reply?.content??null,
      dismissedReplyId:dismissedReplyId(),
      dismissedError:dismissedError(),
      canvasBuildTotal:activeBuild?activeBuild.totalModules:null,
      canvasBuildDone:activeBuild?activeBuild.doneModules:null,
      canvasBuildActiveLabel:activeBuild?activeBuild.activeLabel:null
    };
  });

  const model=computed<CanvasStageStatusModel>(()=>r.deriveCanvasStageStatus(statusInput()));
  const canExpandBuildItems=computed(()=>
    buildItems().length>0 && (model().kind==='running' || model().kind==='error')
  );
  const isBuildListOpen=()=>canExpandBuildItems() && buildListOpen();
  const buildProgressPct=computed<number|null>(()=>{
    const build=buildView();
    if(!build || build.totalModules<=0)return null;
    return Math.min(100,Math.max(0,Math.round((build.doneModules/build.totalModules)*100)));
  });
  const mobileRunning=()=>r.mobile && model().kind==='running';
  const slimMobileRunning=()=>mobileRunning() && !canExpandBuildItems();
  const showStop=computed(()=>{
    if(model().kind!=='running' || !model().canStop)return false;
    if(!r.mobile)return true;
    // RepoComposer replaces stop with send controls for drafts and disables it while busy.
    return (req()?.state!=='planning' && !r.interrupting())
      || !!r.draftValue().trim() || r.draftAttachments().length>0 || r.draftRefs().length>0
      || !!p.selected?.().length || r.discussing() || r.busy() || r.pasting() || r.picking() || r.composerComposing();
  });
  const activeChoiceQuestion=computed(()=>{
    const q=r.activeQuestion();
    return q && !q.mergeCandidate && q.options.length>0?q:null;
  });

  function handleStop(){
    const action=stopAction();
    if(!action || stopping())return;
    hapticImpact('medium');
    void r.sendCoordinator(action,'');
  }

  function handleDismiss(){
    const cur=model();
    hapticSelection();
    if(cur.kind==='reply'){
      const id=untracked(latestAssistant)?.id??null;
      if(id!==null)dismissedReplyId.set(id);
    }else if(cur.kind==='error'){
      dismissedError.set(true);
    }
  }

  function handleBackToChat(){
    hapticSelection();
    p.onBackToChat();
  }

  function handleToggleBuildList(){
    if(!canExpandBuildItems())return;
    hapticSelection();
    buildListOpen.set(!buildListOpen());
  }

  function handleSelectBuildFile(path:string){
    const canvasId=buildCanvasId();
    if(!p.onSelectFile || !canvasId || !path)return;
    hapticSelection();
    buildListOpen.set(false);
    p.onSelectFile({canvasId,path});
  }

  const surfaceStyle=(kind:CanvasStageStatusModel['kind'])=>{
    if(r.mobile){
      return mobileMinimalCardSurface({
        tone:kind==='error'?'danger':'default',
        radius:kind==='question' || kind==='error'?16:14,
        shadow:false
      });
    }
    if(kind==='error'){
      return {
        borderRadius:radius.sheet,
        backgroundColor:color.tintDanger,
        borderWidth:1,
        borderColor:color.tintDangerBorder
      };
    }
    return {
      borderRadius:radius.sheet,
      boxShadow:softShadow()
    };
  };

  function renderStatusActions(){
    return <View class="shrink-0 flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
      <If when={showStop()}>
        <Action size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile}
          variant={r.mobile?'danger-text':'danger-chip'} leadingIcon="stop"
          label="停止" busy={stopping()} busyLabel="停止中"
          disabled={!stopAction() || stopping()}
          onPress={handleStop}/>
      </If>
      <If when={!mobileRunning() && !!model().actionLabel}>
        <Action size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile}
          variant={model().kind==='discussion' || model().kind==='candidate'?'tonal':model().kind==='running'?'ghost':'secondary'}
          label={model().actionLabel!}
          onPress={handleBackToChat}/>
      </If>
      <If when={model().dismissible}>
        <IconButton size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} icon="close"
          label={model().kind==='error'?'关闭错误提示':'关闭回复提示'}
          onPress={handleDismiss}/>
      </If>
    </View>;
  }

  function renderBuildItem(item:()=>CanvasBuildFileItem){
    const meta=computed(()=>buildItemStatusMeta(item()));
    const canJump=()=>!!p.onSelectFile && !!buildCanvasId();
    const showTaskTitle=()=>!isCompact() && !!item().taskTitle && item().taskTitle!==item().path;
    return <Button
      testID={'canvas-build-item-'+item().path}
      disabled={!canJump()}
      accessibilityLabel={`${item().path}，${meta().label}${item().taskTitle?'，'+item().taskTitle:''}${item().error?'，'+item().error:''}`}
      accessibilityHint={canJump()?'跳转到对应文件源码':undefined}
      onPress={()=>handleSelectBuildFile(item().path)}
      class={'w-full rounded-md px-2 py-1 gap-1 bg-transparent hover:bg-muted/65 active:bg-accent/70 disabled:opacity-75 '+focusRingClass}
      style={{minWidth:0,minHeight:r.mobile?36:30,...pressTransition()}}>
      <View class="flex-row items-center gap-2" style={{minWidth:0}}>
        <View class="shrink-0">
          <StatusDot tone={meta().tone} activity={meta().activity}/>
        </View>
        <Text class={`${typeClass.caption} font-medium text-foreground`}
          style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
          {item().path}
        </Text>
        <If when={showTaskTitle()} else={<View class="flex-1" style={{minWidth:0}}/>}>
          <Text class={`flex-1 ${captionClass}`}
            style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {item().taskTitle}
          </Text>
        </If>
        <View class="shrink-0 flex-row items-center gap-1">
          <Text class={`${typeClass.micro} font-medium ${item().status==='waiting'?'text-muted-foreground':toneTextClass(meta().tone)}`}
            style={{...tabular,numberOfLines:1}}>
            {meta().label}
          </Text>
          <If when={canJump()}>
            <Glyph name="chevronRight" size={12} tone="muted" animate={false}/>
          </If>
        </View>
      </View>
      <If when={item().status==='error' && !!item().error}>
        <Text class={`pl-4 ${typeClass.micro} text-destructive`}
          style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
          {item().error!}
        </Text>
      </If>
    </Button>;
  }

  return <If when={model().kind!=='hidden' && (!mobileRunning() || showStop() || keyboardFrame().height<=0)}>
    <View testID="canvas-stage-status-bar"
      accessibilityLiveRegion={model().kind==='running' || model().kind==='question'?undefined:'polite'}
      style={{
        paddingHorizontal:isCompact()?space.md:p.gutter(),
        paddingTop:slimMobileRunning()?space.xs:space.sm,
        minWidth:0
      }}>
      <If when={model().kind==='question' && !!activeChoiceQuestion() && !!p.selected && !!p.onToggleOption} else={
        <If when={canExpandBuildItems()} else={
          <View testID={'canvas-stage-status-'+model().kind}
            class={slimMobileRunning()?'flex-row items-center gap-2 px-1'
              :'flex-row flex-wrap items-center gap-2 '+(isCompact()?'px-3 py-2':'px-3 py-1')+(r.mobile || model().kind==='error'?'':' bg-card border border-border')}
            style={slimMobileRunning()?{minWidth:0,minHeight:showStop()?mobileControlMetrics.md.minHeight:24}
              :{minWidth:0,minHeight:isCompact()?40:36,...surfaceStyle(model().kind)}}>
            <View class="shrink-0 flex-row items-center gap-2">
              <If when={model().kind==='reply'} else={
                <StatusDot
                  tone={resolveStatusTone(model().tone)}
                  activity={model().kind==='running'?'running':model().tone==='warning'?'waiting':'static'}/>
              }>
                <Glyph name="chat" size={14} tone="lead" animate={false}/>
              </If>
              <Text
                class={`${typeClass.caption} font-semibold`}
                classList={{
                  'text-destructive':model().kind==='error',
                  'text-foreground':model().kind!=='error'
                }}
                style={{...tabular,flexShrink:0,numberOfLines:1}}>
                {model().label}
              </Text>
            </View>

            <If when={!!model().excerpt} else={<View class="flex-1" style={{minWidth:0}}/>}>
              <Text
                class={`flex-1 ${typeClass.caption}`}
                classList={{
                  'text-destructive/90':model().kind==='error',
                  'text-muted-foreground':model().kind!=='error'
                }}
                style={model().kind==='error'
                  ? {...tabular,minWidth:0}
                  : {...tabular,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                {model().excerpt!}
              </Text>
            </If>

            {renderStatusActions()}
          </View>
        }>
          <View testID={'canvas-stage-status-'+model().kind}
            class={'overflow-hidden'+(r.mobile || model().kind==='error'?'':' bg-card border border-border')}
            style={{minWidth:0,...surfaceStyle(model().kind)}}>
            <View class="flex-row items-center gap-1 px-2 py-1"
              style={{minWidth:0,minHeight:isCompact()?40:36}}>
              <Button testID="canvas-stage-build-toggle"
                expanded={isBuildListOpen()}
                accessibilityLabel={`${isBuildListOpen()?'收起':'展开'}画布构建清单，${model().label}${model().excerpt?'，'+model().excerpt:''}`}
                accessibilityHint="点击查看各模块状态并跳转文件源码"
                onPress={handleToggleBuildList}
                class={'flex-1 flex-row items-center gap-2 px-1 py-1 rounded-md bg-transparent hover:bg-muted/60 active:bg-accent/65 '+focusRingClass}
                style={{minWidth:0,minHeight:r.mobile?32:28,...pressTransition()}}>
                <View class="shrink-0">
                  <StatusDot
                    tone={resolveStatusTone(model().tone)}
                    activity={model().kind==='running'?'running':model().tone==='warning'?'waiting':'static'}/>
                </View>
                <Text
                  class={`${typeClass.caption} font-semibold`}
                  classList={{
                    'text-destructive':model().kind==='error',
                    'text-foreground':model().kind!=='error'
                  }}
                  style={{...tabular,flexShrink:0,numberOfLines:1}}>
                  {model().label}
                </Text>
                <If when={!!model().excerpt} else={<View class="flex-1" style={{minWidth:0}}/>}>
                  <Text
                    class={`flex-1 ${typeClass.caption}`}
                    classList={{
                      'text-destructive/90':model().kind==='error',
                      'text-muted-foreground':model().kind!=='error'
                    }}
                    style={{...tabular,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {model().excerpt!}
                  </Text>
                </If>
                <If when={!isCompact() && model().kind==='running' && buildProgressPct()!==null}>
                  <AppProgress value={buildProgressPct()!} tone="primary"
                    accessibilityLabel={model().label} class="w-12 shrink-0"/>
                </If>
                <View class="shrink-0" style={{
                  transform:[{rotate:isBuildListOpen()?'180deg':'0deg'}],
                  transitionProperty:'transform',
                  transitionDuration:reduceMotion()?0:motion.reveal,
                  transitionTimingFunction:easeOutCurve
                }}>
                  <Glyph name="chevronDown" size={13} tone="muted" animate={false}/>
                </View>
              </Button>
              {renderStatusActions()}
            </View>
            <Collapsible open={isBuildListOpen()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
              <View testID="canvas-stage-build-list" class="border-t border-border/60" style={{minWidth:0}}>
                <If when={model().kind==='error' && !!model().excerpt && !buildItems().some(item=>!!item.error)}>
                  <View class="px-3 pt-2 pb-1">
                    <Text class={`${typeClass.caption} text-destructive`} style={{userSelect:'text'}}>
                      {model().excerpt!}
                    </Text>
                  </View>
                </If>
                <AppScroll style={{maxHeight:isCompact()?168:216}} keyboardShouldPersistTaps="handled">
                  <View class="p-1 gap-1" style={{minWidth:0}}>
                    <Each of={buildItems()} key={item=>item.path}>
                      {item=>renderBuildItem(item)}
                    </Each>
                  </View>
                </AppScroll>
              </View>
            }/>
          </View>
        </If>
      }>
        <If when={activeChoiceQuestion()}>
          {q=><View testID="canvas-stage-status-question"
            class={r.mobile?`${layoutSpace.rowPad} gap-2`:`${layoutSpace.cardPadDesktop} gap-2 bg-card border border-border`}
            style={{minWidth:0,...surfaceStyle('question')}}>
            <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
              <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
                <View class="shrink-0">
                  <StatusDot tone="warning" activity="waiting"/>
                </View>
                <Text role="header" accessibilityLevel={3} class={`flex-1 ${typeClass.label} font-semibold text-foreground`}
                  style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
                  {q().prompt || model().label}
                </Text>
                <Text class={`shrink-0 px-2 rounded bg-muted/80 ${typeClass.micro} font-medium text-muted-foreground`}>
                  {q().mode==='multiple'?'多选':'单选'}
                </Text>
              </View>
              <Action size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} variant="ghost"
                label={model().actionLabel || '回到对话'}
                onPress={handleBackToChat}/>
            </View>
            <AppScroll style={{maxHeight:isCompact()?164:196}} keyboardShouldPersistTaps="handled">
              <QuestionOptions
                compact={isCompact()}
                question={q}
                disabled={r.busy}
                selected={p.selected!}
                toggle={p.onToggleOption!}/>
            </AppScroll>
          </View>}
        </If>
      </If>
    </View>
  </If>;
}
