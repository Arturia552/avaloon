import {inputModality,safeAreaInsets,signal,Text,untracked,View,windowSize,type JSX,type ViewStyle} from 'nsh';
import {HoverCard,type HoverCardProps,type Placement} from 'nsh/base';
import {AppScroll} from './Primitives';
import {chatType,focusRingClass,layoutSpace,mobileTouchSize,popupEdgeStyle,popupSurface,space,tabular,textScale,typeScale} from './tokens';

function edgeForPlacement(placement?:Placement):'top'|'bottom'|'left'|'right'{
  if(placement==='top')return 'bottom';
  if(placement==='left')return 'right';
  if(placement==='right')return 'left';
  return 'top';
}

export interface StatusHintProps{
  label:string;
  description?:string;
  progress?:number|null;
  trigger:JSX.Element;
  placement?:HoverCardProps['placement'];
  style?:ViewStyle;
}

export function StatusHint(p:StatusHintProps){
  const open=signal(false);
  const insets=safeAreaInsets();
  const touch=mobileTouchSize();
  const hitSlop=touch?signal<{top:number;bottom:number;left:number;right:number}|undefined>(undefined):undefined;
  const margin=space.md;
  const placement=():Placement=>p.placement??'top';
  const edgeStyle=()=>popupEdgeStyle(edgeForPlacement(placement()));
  const maxWidth=()=>Math.min(280*textScale(),Math.max(0,windowSize().width-insets().left-insets().right-2*margin));
  const progressValue=()=>{
    const value=p.progress;
    return value!=null && Number.isFinite(value) && value>=0 && value<=100?{text:value+'%'}:undefined;
  };

  let keyboardFocused=false;

  return <HoverCard open={open()}
    openDelay={0}
    closeDelay={150}
    onOpenChange={e=>{
      if(!e.open && e.reason==='hover' && keyboardFocused)return;
      if(!e.open)keyboardFocused=false;
      open.set(e.open);
    }}
    placement={placement()} align="center" offset={space.sm} margin={margin}
    style={p.style}
    popupStyle={popupSurface({padding:0,overflow:'hidden',maxWidth:maxWidth()})}
    popupStartingStyle={edgeStyle()}
    popupEndingStyle={edgeStyle()}
    trigger={
      <View role="button" focusable class={'rounded-md '+focusRingClass}
        accessibilityLabel={p.label} accessibilityDescription={p.description}
        accessibilityValue={progressValue()} accessibilityState={{expanded:open(),hasPopup:true}}
        hitSlop={hitSlop?.()} onLayout={touch && hitSlop?e=>{
          const {width,height}=e.bounds.size;
          if(width<=0 || height<=0){
            if(untracked(hitSlop)!==undefined)hitSlop.set(undefined);
            return;
          }
          const x=Math.min(12,Math.max(0,Math.ceil((touch-width)/2)));
          const y=Math.min(12,Math.max(0,Math.ceil((touch-height)/2)));
          const next=x>0 || y>0 ? {top:y,bottom:y,left:x,right:x} : undefined;
          const prev=untracked(hitSlop);
          if(prev===next || (prev && next && prev.top===next.top && prev.bottom===next.bottom && prev.left===next.left && prev.right===next.right))return;
          hitSlop.set(next);
        }:undefined}
        onKeyDown={e=>{
          if(!e.repeat && !e.isComposing && (e.key==='Enter' || e.key===' ')){
            keyboardFocused=true;
            open.set(!untracked(open));
          }
        }}
        onFocus={()=>{
          keyboardFocused=inputModality()==='keyboard';
          if(keyboardFocused)open.set(true);
        }}
        onBlur={()=>{
          if(keyboardFocused)open.set(false);
          keyboardFocused=false;
        }}>
        {p.trigger}
      </View>
    }>
    <AppScroll style={{maxHeight:windowSize().height/2}} contentClass={`${layoutSpace.tightGap} ${layoutSpace.rowPad}`}>
      <View class="flex-row items-center justify-between gap-3">
        <Text class="text-popover-foreground" style={{...chatType.role,minWidth:0,flexShrink:1}}>{p.label}</Text>
        <If when={progressValue()}>{value=>
          <Text class="text-primary shrink-0" style={{...chatType.role,...tabular}}>{value().text}</Text>
        }</If>
      </View>
      <If when={p.description}>{description=>
        <Text class="text-muted-foreground" style={typeScale.caption}>{description()}</Text>
      }</If>
    </AppScroll>
  </HoverCard>;
}
