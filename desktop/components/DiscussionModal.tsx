import {Animated,cleanup,Clipboard,createAnimatedValue,effect,linkedSignal,platform,reduceMotion,Text,untracked,View,type CompositeAnimation} from 'nsh';
import {Button} from 'nsh/base';
import {formatAccessError} from '../../shared/request';
import type {DiscussionRound,RepoStore} from '../store/repoStore';
import type {OpenPreviewFn} from './AttachmentPreviewDialog';
import {
  APP_SHEET_DETENTS,AppDialog,AppScroll,AppSheet,AppSheetHeader,AppTab,AppTabs,Glyph,IconButton,Spinner,StatusDot,
  chatType,createRetainedValue,dialogStyles,discussionBadgeSurface,discussionInsetSurface,focusRingClass,hapticNotify,hapticSelection,layoutSpace,mobileMinimalCardSurface,mobileSheetActionSurface,mobileTouchSize,pressScale,pressTransition,pushToast,spring,tabular,tooltip,typeClass,
  scaledLineHeight,type SemanticTone
} from '../../shared/ui';
import {ReportBody} from '../WorkbenchUI';

export type DiscussionModalMode='summary'|'question';

export type DiscussionDetail={
  round:DiscussionRound;
  title:string;
  tone:SemanticTone;
  mode:DiscussionModalMode;
  showQuestion:boolean;
};

function formatDiscussionCopyText(detail:DiscussionDetail,tab:'summary'|'confirmed'):string{
  if(detail.mode==='summary'){
    if(tab==='confirmed' && detail.round.confirmedItems.length>0){
      return '已确认事项\n'+detail.round.confirmedItems.map((item,i)=>`${i+1}. ${item}`).join('\n');
    }
    return detail.round.summary.trim();
  }
  const sections:string[]=[];
  const q=detail.round.question?.trim();
  if(q)sections.push('## 本轮问题\n'+q);
  if(detail.round.confirmedItems.length>0){
    sections.push('## 已确认事项\n'+detail.round.confirmedItems.map((item,i)=>`${i+1}. ${item}`).join('\n'));
  }
  return sections.join('\n\n');
}

function StatusMedallion(p:{tone:SemanticTone}){
  return <View class="w-7 h-7 rounded-full items-center justify-center"
    classList={{
      'bg-success/15':p.tone==='success',
      'bg-warning/15':p.tone==='warning',
      'bg-muted-foreground/12':p.tone!=='success' && p.tone!=='warning'
    }}
    style={{flexShrink:0}}>
    <If when={p.tone==='success'} else={<StatusDot tone={p.tone} activity={p.tone==='warning'?'waiting':'static'} intensity="strong"/>}>
      <Glyph name="check" size={14} tone="success" strokeWidth={2.2}/>
    </If>
  </View>;
}

/** Modal (desktop dialog or mobile bottom sheet) showing a discussion round's summary, confirmed items, and question. */
export function DiscussionModal(p:{detail:()=>DiscussionDetail|null;compact:()=>boolean;onClose:()=>void;repo?:RepoStore;onPreview?:OpenPreviewFn}){
  const retained=createRetainedValue(p.detail);
  const summaryTab=linkedSignal<'summary'|'confirmed'>(()=>{
    void retained.value();
    return 'summary';
  });
  const copied=linkedSignal<boolean>(()=>{
    void retained.value();
    return false;
  });
  const copying=linkedSignal<boolean>(()=>{
    void retained.value();
    return false;
  });
  const copyPop=createAnimatedValue(1);
  let copyTimer:ReturnType<typeof setTimeout>|undefined;
  let closed=false;

  cleanup(()=>{
    closed=true;
    if(copyTimer)clearTimeout(copyTimer);
  });

  effect(()=>{
    if(!p.detail())return;
    if(copyTimer){
      clearTimeout(copyTimer);
      copyTimer=undefined;
    }
  });

  let wasCopied=untracked(copied);
  effect(()=>{
    const nowCopied=copied();
    const justCopied=nowCopied && !wasCopied;
    wasCopied=nowCopied;
    if(!justCopied || reduceMotion())return;
    let active=true;
    let started=false;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || closed)return;
      started=true;
      copyPop.set(0.78);
      anim=Animated.spring(copyPop,{toValue:1,...spring.tactile});
      void anim.start();
    });
    return ()=>{
      active=false;
      anim?.stop();
      if(started)queueMicrotask(()=>{if(!closed)copyPop.set(1);});
    };
  });

  const dialogLabel=()=>retained.value()?.mode==='summary'?'讨论摘要':'本轮问题';
  const closeLabel=(mode:DiscussionModalMode)=>mode==='summary'?'关闭讨论摘要':'关闭讨论详情';
  const sheetCircleHitSlop=()=>{
    const target=mobileTouchSize()??44;
    return Math.max(4,Math.ceil((target-36)/2));
  };
  function selectTab(next:'summary'|'confirmed'){
    hapticSelection();
    summaryTab.set(next);
    copied.set(false);
    if(copyTimer){
      clearTimeout(copyTimer);
      copyTimer=undefined;
    }
  }

  async function handleCopy(){
    const current=untracked(p.detail);
    if(!current || untracked(copying))return;
    const text=formatDiscussionCopyText(current,untracked(summaryTab));
    if(!text)return;
    copying.set(true);
    try{
      await Clipboard.writeText(text);
    }catch(e){
      pushToast('复制失败：'+formatAccessError(e),'danger');
      return;
    }finally{
      copying.set(false);
    }
    if(closed)return;
    copied.set(true);
    hapticNotify('success');
    if(copyTimer)clearTimeout(copyTimer);
    copyTimer=setTimeout(()=>{copyTimer=undefined;copied.set(false);},1600);
  }

  function renderConfirmedList(items:()=>string[],showHeading:boolean){
    return <View class={p.compact()?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:layoutSpace.cardGap}
      style={p.compact()?mobileMinimalCardSurface():undefined}>
      <If when={showHeading && items().length>0}>
        <View class="flex-row items-center justify-between gap-2">
          <Text class="text-foreground" style={chatType.role}>已确认事项</Text>
          <View class="px-2 rounded-full" style={discussionBadgeSurface('success')}>
            <Text class={`${typeClass.micro} font-semibold text-success`} style={tabular}>{items().length+' 项'}</Text>
          </View>
        </View>
      </If>
      <If when={items().length>0} else={
        <Text class={`${typeClass.label} text-muted-foreground`}>暂无已确认事项</Text>
      }>
        <View class={p.compact()?layoutSpace.cardGap:layoutSpace.inlineGap}>
          <Each of={items()} key="index">
            {(item,idx)=><View
              class={p.compact()
                ? `flex-row items-start ${layoutSpace.inlineGap}`+(idx()>0?' pt-3 border-t border-border/50':'')
                : `rounded-[10px] ${layoutSpace.cardPad} flex-row items-start ${layoutSpace.inlineGap}`}
              style={p.compact()?undefined:discussionInsetSurface('default')}>
              <View style={{height:scaledLineHeight(chatType.body),justifyContent:'center',flexShrink:0}}>
                <View class="w-5 h-5 rounded-full bg-success/15 items-center justify-center">
                  <Glyph name="check" size={11} tone="success" strokeWidth={2.2}/>
                </View>
              </View>
              <Text class="flex-1 text-foreground" style={{...chatType.body,minWidth:0,userSelect:'text'}}>
                {item()}
              </Text>
            </View>}
          </Each>
        </View>
      </If>
    </View>;
  }

  function content(){
    return <If when={retained.value()}>{d=>{
      const confirmedCount=()=>d().round.confirmedItems.length;
      const hasQuestion=()=>Boolean(d().round.question?.trim());
      const hasSummaryTabs=()=>d().mode==='summary' && confirmedCount()>0;
      const canCopy=()=>!!formatDiscussionCopyText(d(),summaryTab());
      const copyAriaLabel=()=>copying()?'正在复制':copied()?'已复制':'复制内容';

      return <View testID="discussion-detail-modal"
        style={p.compact()?{flexDirection:'column',flex:1,minHeight:0}:{flexDirection:'column',flexShrink:1,minHeight:0}}>
        <If when={p.compact()} else={
          <View class="border-b border-border/70 py-2" style={dialogStyles.header}>
            <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
              <StatusMedallion tone={d().tone}/>
              <Text role="header" accessibilityLevel={2} class="text-foreground"
                style={{...dialogStyles.title,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                {d().title}
              </Text>
            </View>
            <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
              <View style={reduceMotion()?undefined:{transform:[{scale:copyPop}]}}>
                <Button disabled={copying() || !canCopy()} busy={copying()}
                  accessibilityLabel={copyAriaLabel()} tooltip={tooltip(copyAriaLabel())}
                  onPress={()=>void handleCopy()}
                  class={'flex-row items-center gap-2 px-3 py-1 rounded-lg hover:bg-muted/80 active:bg-accent disabled:opacity-40 '+focusRingClass}
                  activeStyle={copying() || !canCopy()?undefined:pressScale(true)}
                  style={{minHeight:30,...pressTransition(true)}}>
                  <Glyph name={copied()?'check':'copy'} size={14} tone={copied()?'success':'muted'}/>
                  <Text class={`${typeClass.caption} font-medium`}
                    classList={{'text-success':copied(),'text-muted-foreground':!copied()}}>
                    {copying()?'正在复制':copied()?'已复制':'复制'}
                  </Text>
                </Button>
              </View>
              <IconButton size="sm" touch={false} icon="close" label={closeLabel(d().mode)} onPress={p.onClose}/>
            </View>
          </View>
        }>
          <AppSheetHeader
            title={d().title}
            titleLeading={<StatusDot tone={d().tone} activity={d().tone==='warning'?'waiting':'static'} intensity="strong"/>}
            closeLabel={closeLabel(d().mode)}
            onClose={p.onClose}
            trailing={platform.desktop?(
              <View style={reduceMotion()?undefined:{transform:[{scale:copyPop}]}}>
                <Button disabled={copying() || !canCopy()} busy={copying()}
                  accessibilityLabel={copyAriaLabel()} tooltip={tooltip(copyAriaLabel())}
                  onPress={()=>void handleCopy()}
                  class={'flex-row items-center gap-1 px-2 py-1 rounded-lg hover:bg-muted/80 active:bg-accent disabled:opacity-40 '+focusRingClass}
                  activeStyle={copying() || !canCopy()?undefined:pressScale(true)}
                  style={{minHeight:28,...pressTransition(true)}}>
                  <If when={copying()} else={<Glyph name={copied()?'check':'copy'} size={14} tone={copied()?'success':'muted'}/>}>
                    <Spinner size={13} tone="muted"/>
                  </If>
                  <Text class={`${typeClass.caption} font-medium`}
                    classList={{'text-success':copied(),'text-muted-foreground':!copied()}}>
                    {copying()?'正在复制':copied()?'已复制':'复制'}
                  </Text>
                </Button>
              </View>
            ):(
              <View style={reduceMotion()?undefined:{transform:[{scale:copyPop}]}}>
                <Button
                  disabled={copying() || !canCopy()}
                  busy={copying()}
                  accessibilityLabel={copyAriaLabel()}
                  hitSlop={sheetCircleHitSlop()}
                  onPress={()=>void handleCopy()}
                  class={`items-center justify-center rounded-full disabled:opacity-40 ${focusRingClass}`}
                  activeStyle={copying() || !canCopy()?undefined:pressScale(true)}
                  style={{
                    width:36,height:36,
                    ...mobileSheetActionSurface(),
                    ...pressTransition(true)
                  }}>
                  <If when={copying()} else={<Glyph name={copied()?'check':'copy'} size={16} tone={copied()?'success':'default'}/>}>
                    <Spinner size={15} tone="muted"/>
                  </If>
                </Button>
              </View>
            )}/>
        </If>

        <If when={hasSummaryTabs()}>
          <View class={p.compact()?'px-4 pb-2':'pt-3'} style={p.compact()?{flexShrink:0}:dialogStyles.body}>
            <AppTabs variant="segmented" compact={!p.compact()} equal={p.compact()} align={p.compact()?'stretch':'start'}
              orientation="horizontal" accessibilityLabel="讨论摘要视图切换">
              <AppTab label="摘要" selected={summaryTab()==='summary'}
                onPress={()=>selectTab('summary')}/>
              <AppTab label={'已确认 ('+confirmedCount()+')'} selected={summaryTab()==='confirmed'}
                onPress={()=>selectTab('confirmed')}/>
            </AppTabs>
          </View>
        </If>

        <AppScroll style={p.compact()?{flex:1,minHeight:0}:{flexShrink:1,minHeight:0}}>
          <If when={d().mode==='summary'} else={
            <View testID="discussion-question-body" class={p.compact()?`${layoutSpace.sheetPad} pt-1 ${layoutSpace.cardGap}`:'pt-3 pb-5'} style={p.compact()?undefined:dialogStyles.body}>
              <If when={hasQuestion()}>
                <View testID="discussion-question-quote" class={p.compact()?layoutSpace.cardPadMobile:`rounded-xl ${layoutSpace.cardPad}`}
                  style={p.compact()?mobileMinimalCardSurface():discussionInsetSurface(d().tone==='warning'?'warning':'lead')}>
                  <Text class="text-foreground"
                    style={{...chatType.body,fontWeight:500,userSelect:'text'}}>
                    {d().round.question?.trim()??''}
                  </Text>
                </View>
              </If>
              {renderConfirmedList(()=>d().round.confirmedItems,true)}
            </View>
          }>
            <If when={summaryTab()==='summary'} else={
              <View testID="discussion-confirmed-body" class={p.compact()?`${layoutSpace.sheetPad} pt-1`:'pt-3 pb-5'} style={p.compact()?undefined:dialogStyles.body}>
                {renderConfirmedList(()=>d().round.confirmedItems,false)}
              </View>
            }>
              <View testID="discussion-summary-body" class={p.compact()?`${layoutSpace.sheetPad} pt-1`:'pt-3 pb-5'} style={p.compact()?undefined:dialogStyles.body}>
                <If when={p.compact()} else={<ReportBody body={d().round.summary} repo={p.repo} onPreview={p.onPreview} onAfterNavigate={p.onClose}/>}>
                  <View class={layoutSpace.cardPadMobile} style={mobileMinimalCardSurface()}>
                    <ReportBody body={d().round.summary} repo={p.repo} onPreview={p.onPreview} onAfterNavigate={p.onClose}/>
                  </View>
                </If>
              </View>
            </If>
          </If>
        </AppScroll>
      </View>;
    }}</If>;
  }

  return <If when={p.compact()} else={
    <AppDialog open={!!p.detail()} testID="discussion-detail-dialog" accessibilityLabel={dialogLabel()}
      onOpenChange={e=>{if(!e.open)p.onClose();}}
      onClose={retained.clear}
      cardStyle={{
        width:620,
        maxWidth:'100%',
        maxHeight:'82%',
        overflow:'hidden',
        flexDirection:'column'
      }}>
      {content()}
    </AppDialog>
  }>
    <AppSheet side="bottom" surface="canvas" open={!!p.detail()} accessibilityLabel={dialogLabel()}
      detents={APP_SHEET_DETENTS.medium}
      onOpenChange={e=>{if(!e.open)p.onClose();}}
      onClose={retained.clear}>
      {content()}
    </AppSheet>
  </If>;
}
