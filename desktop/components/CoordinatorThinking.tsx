import {Animated,cleanup,computed,createAnimatedValue,effect,linkedSignal,List,platform,reduceMotion,signal,Text,untracked,View,windowSize,type CompositeAnimation,type Signal} from 'nsh';
import {Button} from 'nsh/base';
import {
  AgentStatus,captionClass,chatType,codeFont,focusRingClass,Glyph,hapticImpact,isMotionActive,isMotionLifecycleActive,mobileTouchSize,
  pressScale,pressTransition,scaledLineHeight,space,springLayout,tabular,typeScale
} from '../../shared/ui';
import type {AnalysisStep} from '../store/repoTypes';
import {groupAnalysisSteps,type AnalysisDetail,type AnalysisGroup} from './coordinatorThinkingModel';

const mobile=!platform.desktop;
const toggleClass='flex-row items-center gap-2 rounded-md bg-transparent '+(mobile?'active:bg-muted/60 ':'hover:bg-muted/50 active:bg-accent/60 ')+focusRingClass;
const singleLine={minWidth:0,numberOfLines:1,textOverflow:'ellipsis'} as const;
const canAnimate=()=>!reduceMotion() && isMotionLifecycleActive() && isMotionActive();
const markerSize=13;
const connectorGap=Math.ceil(markerSize/2);
const connector={position:'absolute',left:(markerSize-1)/2,width:1,pointerEvents:'none'} as const;
const stepType={fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight};
const rowEstimate=()=>Math.max(mobile?40:0,scaledLineHeight(stepType)+space.sm);

function rowHitSlop(){
  const target=mobileTouchSize();
  if(!target)return;
  const extra=Math.ceil((target-rowEstimate())/2);
  return extra>0?{top:extra,bottom:extra}:undefined;
}

function LiveSummary(p:{id:string;text:string}){
  type SummaryTransition={outgoing:string;seq:number};
  let last=untracked(()=>p.text);
  const animated=computed(canAnimate);
  const transition=computed<SummaryTransition>((prev:SummaryTransition|undefined)=>{
    const current=prev??{outgoing:'',seq:0};
    const next=p.text;
    const previous=last;
    last=next;
    if(!animated() || previous===next)return {outgoing:'',seq:current.seq};
    return {outgoing:previous,seq:current.seq+1};
  });
  const outgoing=linkedSignal(()=>transition().outgoing);
  const fade=createAnimatedValue(1);
  const inverse=fade.interpolate({inputRange:[0,1],outputRange:[1,0],extrapolate:'clamp'});
  const shift=fade.interpolate({inputRange:[0,1],outputRange:[0,-4],extrapolate:'clamp'});
  const enter=fade.interpolate({inputRange:[0,1],outputRange:[4,0],extrapolate:'clamp'});
  let fadeDirty=false;
  let disposed=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    const {outgoing:prevText,seq}=transition();
    if(!prevText || !seq){
      if(fadeDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || disposed)return;
          fadeDirty=false;
          fade.set(1);
        });
        return ()=>{active=false;};
      }
      return;
    }
    let cancelled=false;
    let started=false;
    let animation:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(cancelled || disposed)return;
      started=true;
      fadeDirty=true;
      fade.set(0);
      animation=Animated.timing(fade,{toValue:1,duration:160,easing:'easeOut'});
      void animation.start(({finished})=>{
        if(finished && !cancelled && !disposed && untracked(transition).seq===seq){
          fadeDirty=false;
          outgoing.set('');
        }
      });
    });
    return ()=>{
      cancelled=true;
      animation?.stop();
      if(started){
        fadeDirty=false;
        queueMicrotask(()=>{if(!disposed)fade.set(1);});
      }
    };
  });
  return <View class="flex-1" style={{minWidth:0,position:'relative',overflow:'hidden'}}>
    <If when={outgoing()}>{text=>
      <Text accessible={false} class={captionClass}
        style={{...singleLine,position:'absolute',left:0,right:0,opacity:inverse,transform:[{translateY:shift}]}}>{text()}</Text>
    }</If>
    <Text testID={p.id+'-status'} accessibilityLiveRegion="polite" class={captionClass}
      style={{...singleLine,opacity:fade,transform:[{translateY:enter}]}}>{p.text}</Text>
  </View>;
}

type ThinkingRow={
  item:AnalysisGroup|AnalysisDetail;
  expanded:boolean;
  detail?:AnalysisDetail;
};

function visibleRows(groups:AnalysisGroup[],expanded:Set<string>){
  const rows:ThinkingRow[]=[];
  for(const group of groups){
    const shown=expanded.has(group.key);
    const single=group.details.length===1;
    rows.push({item:group,expanded:shown,detail:shown && single?group.details[0]:undefined});
    if(shown && !single){
      for(const item of group.details){
        const open=expanded.has(item.key);
        rows.push({item,expanded:open,detail:open?item:undefined});
      }
    }
  }
  return rows;
}

export function CoordinatorThinking(p:{
  id:string;steps?:AnalysisStep[];groups?:AnalysisGroup[];duration?:string;live?:boolean;status?:string;stopping?:boolean;interrupting?:boolean;interrupted?:boolean;focused?:boolean;
  expansion?:Signal<Map<string,Set<string>>>;
}){
  const expansion=p.expansion??signal(new Map<string,Set<string>>());
  const scope=()=>p.live?'live':p.id;
  const expanded=computed(()=>expansion().get(scope()));
  const groups=computed(()=>p.groups??groupAnalysisSteps(p.steps??[]));
  const stepCount=computed(()=>{
    let total=0;
    for(const group of groups())total+=group.details.length;
    return total;
  });
  const open=()=>stepCount()>0 && expanded()!==undefined;
  const title=()=>p.stopping
    ?'正在停止分析'
    :p.live && p.interrupting
      ?'正在打断上一轮...'
      :p.live
        ?'思考中'
        :p.interrupted
          ?'已中断'
          :p.duration
            ?'已思考'
            :'思考过程';
  const summary=computed(()=>{
    if(!p.live || p.stopping || p.interrupting)return '';
    const text=p.status || groups().at(-1)?.summary || '';
    return text===title() || (open() && text===groups().at(-1)?.summary)?'':text;
  });
  const count=()=>stepCount()+' 步';

  function ThinkingMark(mark:{running:boolean;error?:string;nested?:boolean}){
    return <Glyph name={mark.error?'close':mark.running?'skill':'check'}
      size={mark.nested?11:markerSize} tone={mark.error?'danger':p.live && mark.running?'lead':'muted'}/>;
  }

  function toggle(item?:AnalysisGroup|AnalysisDetail){
    hapticImpact();
    if(canAnimate())springLayout();
    const next=new Map(expansion());
    const id=scope();
    if(item){
      const keys=new Set(next.get(id));
      if(keys.delete(item.key)){
        if('details' in item)for(const step of item.details)keys.delete(step.key);
      }else{
        keys.add(item.key);
        // Keep the first command open when a second operation turns it into a group.
        if('details' in item && item.details.length===1)keys.add(item.details[0].key);
      }
      next.set(id,keys);
    }else if(!next.delete(id)){
      next.set(id,new Set());
    }
    expansion.set(next);
  }

  function renderRow(row:()=>ThinkingRow){
    const item=()=>row().item;
    const nested=()=>!('details' in item());
    const multiple=()=>{
      const value=item();
      return 'details' in value && value.details.length>1;
    };
    const id=()=>p.id+'-'+item().key;
    const highlighted=()=>item().running || (mobile && row().expanded);
    return <View class={nested()?'ml-2 pl-3 border-l border-border':''} style={{minWidth:0,position:'relative'}}>
      <If when={mobile && !nested() && item().index>0}>
        <View accessible={false} class="bg-border" style={{...connector,top:0,height:rowEstimate()/2-connectorGap}}/>
      </If>
      <If when={mobile && !nested() && (item().key!==groups().at(-1)?.key || (multiple() && row().expanded))}>
        <View accessible={false} class="bg-border" style={{...connector,top:rowEstimate()/2+connectorGap,bottom:0}}/>
      </If>
      <Button testID={id()} class={toggleClass} expanded={row().expanded} hitSlop={rowHitSlop()}
        accessibilityLabel={item().summary}
        accessibilityHint={(row().expanded?'收起':'展开')+(multiple()?'操作列表':'操作详情')}
        onPress={()=>toggle(item())} activeStyle={pressScale()}
        style={{minWidth:0,...(mobile?{height:rowEstimate()}:{paddingVertical:space.xs}),...pressTransition()}}>
        <ThinkingMark running={item().running} error={item().error} nested={nested()}/>
        <Text class={'flex-1 '+(item().error?'text-destructive':highlighted()?'text-foreground':'text-muted-foreground')}
          style={{...singleLine,...stepType}}>{item().summary}</Text>
        <Glyph name={row().expanded?'chevronDown':'chevronRight'} size={14} tone="muted"/>
      </Button>
      <If when={row().detail}>{step=>
        <View testID={id()+'-detail'} class={mobile?'ml-5 rounded-lg bg-muted/60 p-2 gap-1':'ml-5 pl-2 pb-2 gap-1 border-l border-border'}
          style={{minWidth:0}}>
          <Text class="text-foreground" style={{
            minWidth:0,...stepType,lineHeight:mobile?stepType.lineHeight:chatType.body.lineHeight,userSelect:'text',
            ...(step().kind==='command'?codeFont:{})
          }}>{step().command || step().label}</Text>
          <If when={step().error}>{error=>
            <Text class="text-destructive" style={{minWidth:0,userSelect:'text',...chatType.meta}}>{error()}</Text>
          }</If>
        </View>
      }</If>
    </View>;
  }

  function renderTimeline(){
    const rows=computed(()=>{
      const keys=expanded();
      return keys?visibleRows(groups(),keys):[];
    });
    const contentHeight=signal(0);
    const limit=computed(()=>{
      const available=windowSize().height*0.32;
      if(!mobile)return available;
      // Keep the first visible step whole when the live list follows its tail.
      const rowHeight=rowEstimate();
      return Math.max(1,Math.floor(available/rowHeight))*rowHeight;
    });
    const height=computed(()=>Math.min(contentHeight() || rowEstimate()*rows().length,limit()));
    return <List testID={p.id+'-steps'} each={rows()} keyExtractor={row=>row.item.key}
      scrollbar={platform.desktop} keyboardShouldPersistTaps="handled" alignment="top"
      style={{height:height()}} estimatedItemSize={rowEstimate()} initialScrollAtEnd={!!p.live}
      onContentSizeChange={e=>contentHeight.set(e.size.height)}
      maintainVisibleContentPosition={p.live?{autoscrollToBottomThreshold:24}:undefined}>
      {row=>renderRow(row)}
    </List>;
  }

  return <View testID={p.id} style={{alignSelf:'stretch',minWidth:0,paddingBottom:p.live?0:space.xs}}>
    <Button testID={p.id+'-toggle'} class={toggleClass} disabled={!stepCount()} expanded={open()}
      accessibilityLabel={['协调员',title(),summary(),p.duration,stepCount()?count():''].filter(Boolean).join(' ')}
      accessibilityHint={stepCount()?(open()?'收起思考过程':'展开思考过程'):undefined}
      onPress={()=>toggle()} activeStyle={pressScale()}
      style={{minWidth:0,minHeight:mobileTouchSize(),paddingVertical:space.xs,...pressTransition()}}>
      <If when={p.live} else={
        <If when={p.interrupted} else={<Glyph name="skill" size={markerSize} tone="muted"/>}>
          <Glyph name="stop" size={11} tone="warning"/>
        </If>
      }>
        <AgentStatus state={p.stopping || p.interrupting?'waiting':'thinking'} active={p.focused}/>
      </If>
      <Text class={p.interrupted || (p.live && p.interrupting)?'text-warning':mobile?'text-foreground':'text-muted-foreground'}
        style={{...chatType.role,...singleLine,flexShrink:1,flexGrow:mobile && !summary()?1:0}}>{title()}</Text>
      <If when={!!summary()}><LiveSummary id={p.id} text={summary()}/></If>
      <If when={p.duration}>{duration=>
        <Text testID={p.id+'-duration'} class={captionClass} style={{...chatType.meta,...tabular,...singleLine}}>{duration()}</Text>
      }</If>
      <If when={!p.live && stepCount()>0}>
        <Text class={captionClass} style={{...chatType.meta,...tabular,...singleLine,flexShrink:1}}>{count()}</Text>
      </If>
      <If when={stepCount()>0}>
        <Glyph name={open()?'chevronDown':'chevronRight'} size={14} tone="muted"/>
      </If>
    </Button>
    <Each of={open()?[scope()]:[]} key={id=>id}>{()=>renderTimeline()}</Each>
  </View>;
}
