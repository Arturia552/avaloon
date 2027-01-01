import {computed,keyboardFrame,linkedSignal,Text,untracked,View} from 'nsh';
import {
  Action,AppScroll,Glyph,IconButton,StatusDot,
  color,hapticImpact,hapticSelection,layoutSpace,mobileControlMetrics,mobileMinimalCardSurface,
  radius,softShadow,space,tabular,typeClass,type SemanticTone
} from '../../shared/ui';
import {
  shouldShowCandidate,
  type CanvasStageStatusInput,
  type CanvasStageStatusModel,
  type RepoStore
} from '../store/repoStore';
import {QuestionOptions} from './QuestionOptions';

export type CanvasStageStatusBarProps={
  repo:RepoStore;
  compact:()=>boolean;
  gutter:()=>number;
  selected?:()=>number[];
  onToggleOption?:(index:number)=>void;
  onBackToChat:()=>void;
};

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

export function CanvasStageStatusBar(p:CanvasStageStatusBarProps){
  const r=p.repo;
  const isCompact=()=>r.mobile || p.compact();
  const req=()=>r.selectedRequirement();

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
      dismissedError:dismissedError()
    };
  });

  const model=computed<CanvasStageStatusModel>(()=>r.deriveCanvasStageStatus(statusInput()));
  const mobileRunning=()=>r.mobile && model().kind==='running';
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

  return <If when={model().kind!=='hidden' && (!mobileRunning() || showStop() || keyboardFrame().height<=0)}>
    <View testID="canvas-stage-status-bar"
      accessibilityLiveRegion={model().kind==='running' || model().kind==='question'?undefined:'polite'}
      style={{
        paddingHorizontal:isCompact()?space.md:p.gutter(),
        paddingTop:mobileRunning()?space.xs:space.sm,
        minWidth:0
      }}>
      <If when={model().kind==='question' && !!activeChoiceQuestion() && !!p.selected && !!p.onToggleOption} else={
        <View testID={'canvas-stage-status-'+model().kind}
          class={mobileRunning()?'flex-row items-center gap-2 px-1'
            :'flex-row flex-wrap items-center gap-2 '+(isCompact()?'px-3 py-2':'px-3 py-1')+(r.mobile || model().kind==='error'?'':' bg-card border border-border')}
          style={mobileRunning()?{minWidth:0,minHeight:showStop()?mobileControlMetrics.md.minHeight:24}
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

          <View class="shrink-0 flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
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
          </View>
        </View>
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
