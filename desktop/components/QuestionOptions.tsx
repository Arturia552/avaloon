import {Animated,createAnimatedValue,effect,platform,reduceMotion,Text,untracked,View,type CompositeAnimation} from 'nsh';
import {Button} from 'nsh/base';
import {
  AppCheckbox,Glyph,Radio,RadioGroup,StatusDot,
  captionClass,controlMetrics,discussionPillActiveSurface,discussionPillHoverSurface,discussionPillSurface,focusRingClass,hapticSelection,layoutSpace,mobileControlMetrics,mobileTouchSize,pressScale,pressTransition,space,spring,typeClass,typeScale,
  scaledLineHeight,type SemanticTone
} from '../../shared/ui';
import {recommendationForOption,type ChoiceQuestion} from '../../shared/chat';
import type {DiscussionRound} from '../store/repoStore';
import type {DiscussionDetail} from './DiscussionModal';

export const discussionLabels={
  awaitingAnswer:'待回答',
  awaitingConfirmation:'摘要待确认',
  confirmed:'已达成共识'
};

const discussionPillLabels:Record<DiscussionRound['status'],string>={
  awaitingAnswer:'问题',
  awaitingConfirmation:'摘要',
  confirmed:'共识'
};

/** Compact pill summarizing a discussion round status and opening the full discussion modal. */
export function DiscussionSummary(p:{id?:string;round:DiscussionRound;current:boolean;showQuestion:boolean;compact?:boolean;onOpenDetail:(detail:DiscussionDetail)=>void}){
  const title=()=>p.current || p.round.status==='confirmed'
    ? discussionLabels[p.round.status]
    : p.round.status==='awaitingAnswer'?'本轮问题':'本轮摘要';
  const shortLabel=()=>discussionPillLabels[p.round.status];
  const tone=():SemanticTone=>p.round.status==='confirmed'
    ? 'success'
    : p.current?'warning':'muted';
  const isActive=()=>p.current && p.round.status!=='confirmed';
  const hasSummary=()=>!!p.round.summary.trim();
  const hasDetails=()=>p.round.confirmedItems.length>0 || Boolean(p.round.question?.trim());
  const interactive=()=>hasSummary() || hasDetails();
  const detailMode=():'summary'|'question'=>hasSummary()?'summary':'question';
  const actionLabel=()=>(hasSummary()?'查看摘要 · ':'查看详情 · ')+title();
  const compact=()=>!!p.compact || !platform.desktop;
  const height=()=>platform.desktop?controlMetrics.sm.minHeight:mobileControlMetrics.md.minHeight;
  const hitSlop=()=>{
    const touch=mobileTouchSize();
    if(!touch)return 4;
    const y=Math.max(4,Math.ceil((touch-height())/2));
    return {top:y,bottom:y,left:6,right:6};
  };

  const openDetail=(mode:'summary'|'question')=>{
    hapticSelection();
    p.onOpenDetail({
      round:p.round,
      title:title(),
      tone:tone(),
      mode,
      showQuestion:p.showQuestion
    });
  };

  const pillLayout=()=>({
    minHeight:height(),
    paddingHorizontal:space.sm,
    gap:space.xs,
    flexShrink:0
  });

  const pillContent=()=><>
    <View accessible={false} class="items-center justify-center" style={{flexShrink:0,width:compact()?12:11,height:compact()?12:11}}>
      <If when={tone()==='success'} else={<StatusDot tone={tone()} activity={isActive()?'waiting':'static'}/>}>
        <Glyph name="check" size={compact()?12:11} tone="success" strokeWidth={2.4}/>
      </If>
    </View>
    <Text
      classList={{
        'text-success':tone()==='success',
        'text-warning':tone()==='warning',
        'text-muted-foreground':tone()==='muted'
      }}
      style={{
        ...(compact()?typeScale.caption:typeScale.micro),
        fontWeight:tone()==='muted'?500:600,
        numberOfLines:1
      }}>
      {shortLabel()}
    </Text>
  </>;

  const pillId=()=>p.id?'discussion-pill-'+p.id:'discussion-pill';
  return <If when={interactive()} else={
    <View testID={pillId()}
      class="flex-row items-center rounded-full"
      style={{...discussionPillSurface({tone:tone(),interactive:false}),...pillLayout()}}>
      {pillContent()}
    </View>
  }>
    <Button testID={pillId()}
      accessibilityLabel={actionLabel()}
      hitSlop={hitSlop()}
      onPress={()=>openDetail(detailMode())}
      class={'flex-row items-center rounded-full '+focusRingClass}
      hoverStyle={discussionPillHoverSurface(tone())}
      activeStyle={discussionPillActiveSurface(tone())}
      style={{...discussionPillSurface({tone:tone(),interactive:true}),...pressTransition(true),...pillLayout()}}>
      {pillContent()}
    </Button>
  </If>;
}

/** Single- or multi-choice question option list rendered inside the coordinator thread. */
export function QuestionOptions(p:{compact?:boolean;question:()=>ChoiceQuestion;selected:()=>number[];disabled:()=>boolean;toggle:(index:number)=>void}){
  const isMobile=!platform.desktop;
  const optionClass=()=>isMobile
    ? `group flex-row items-center ${layoutSpace.cardGap} px-4 py-3 rounded-xl bg-secondary/70 active:bg-accent checked:bg-accent disabled:opacity-45 ${focusRingClass}`
    : `group flex-row items-start ${layoutSpace.inlineGap} ${layoutSpace.rowPad} rounded-lg bg-muted/65 hover:bg-muted active:bg-accent checked:bg-accent disabled:opacity-45 ${focusRingClass}`;
  function optionText(opt:()=>string,idx:()=>number,checked:()=>boolean){
    const recommendation=()=>recommendationForOption(p.question(),idx());
    return <View class="flex-1 gap-1" style={{minWidth:0}}>
      <View class={p.compact?'gap-1':'flex-row flex-wrap items-center gap-2'}>
        <Text class="text-foreground"
          style={{...(isMobile?typeScale.heading:typeScale.label),fontWeight:checked()?600:500,minWidth:0,flexShrink:1,maxWidth:'100%'}}>
          {opt()}
        </Text>
        <If when={recommendation()}>
          <Text class={`px-2 rounded-md bg-action-soft ${typeClass.caption} font-medium text-action-soft-foreground`} style={{alignSelf:'flex-start'}}>推荐</Text>
        </If>
      </View>
      <If when={recommendation()}>{reason=><Text class={captionClass}>{reason()}</Text>}</If>
    </View>;
  }

  return <If when={p.question().mode==='single'} else={
    <View class="gap-2" accessibilityLabel={p.question().prompt}>
      <Each of={p.question().options} key="index">
        {(opt,idx)=>{
          const checked=()=>p.selected().includes(idx());
          return <AppCheckbox checked={checked()} disabled={p.disabled()} accessibilityLabel={opt()}
            align={isMobile?'center':'start'} compact={isMobile} touch={isMobile}
            onChange={()=>p.toggle(idx())}
            class={optionClass()}
            style={platform.desktop?{minHeight:controlMetrics.lg.minHeight}:undefined}>
            {optionText(opt,idx,checked)}
          </AppCheckbox>;
        }}
      </Each>
    </View>
  }>
    <RadioGroup accessibilityLabel={p.question().prompt} class="gap-2">
      <Each of={p.question().options} key="index">
        {(opt,idx)=>{
          const checked=()=>p.selected().includes(idx());
          const pop=createAnimatedValue(1);
          let wasChecked=untracked(checked);
          effect(()=>{
            const next=checked();
            const turnedOn=next && !wasChecked;
            wasChecked=next;
            if(!turnedOn || reduceMotion())return;
            let active=true;
            let anim:CompositeAnimation|null=null;
            queueMicrotask(()=>{
              if(!active)return;
              pop.set(0.6);
              anim=Animated.spring(pop,{toValue:1,...spring.tactile});
              void anim.start();
            });
            return ()=>{active=false;anim?.stop();};
          });
          return <Radio checked={checked()} disabled={p.disabled()} accessibilityLabel={opt()}
            onChange={e=>{if(e.checked){hapticSelection();p.toggle(idx());}}}
            class={optionClass()}
            activeStyle={p.disabled()?undefined:pressScale()}
            style={{minHeight:mobileTouchSize()??controlMetrics.lg.minHeight,...pressTransition()}}>
            <View style={{height:isMobile?undefined:scaledLineHeight(typeScale.label),justifyContent:'center',flexShrink:0}}>
              <View class={isMobile?'w-[18px] h-[18px] rounded-full items-center justify-center':'w-4 h-4 rounded-full items-center justify-center'}
                classList={{'border-primary':checked(),'border-muted-foreground':!checked()}}
                style={{borderWidth:1.5}}>
                <If when={checked()}><View class="w-2.5 h-2.5 rounded-full bg-primary" style={reduceMotion()?undefined:{transform:[{scale:pop}]}}/></If>
              </View>
            </View>
            {optionText(opt,idx,checked)}
          </Radio>;
        }}
      </Each>
    </RadioGroup>
  </If>;
}
