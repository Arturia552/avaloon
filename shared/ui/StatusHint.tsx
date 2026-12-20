import {cleanup,inputModality,safeAreaInsets,signal,Text,untracked,View,windowSize,type JSX,type ViewStyle} from 'nsh';
import {AppPopover,type AppPopoverProps} from './Menu';
import {AppScroll} from './Primitives';
import {chatType,focusRingClass,layoutSpace,mobileTouchSize,space,tabular,textScale,typeScale} from './tokens';

export interface StatusHintProps{
  label:string;
  description?:string;
  progress?:number|null;
  trigger:JSX.Element;
  placement?:AppPopoverProps['placement'];
  style?:ViewStyle;
}

export function StatusHint(p:StatusHintProps){
  const open=signal(false);
  const insets=safeAreaInsets();
  const touch=mobileTouchSize();
  const hitSlop=signal<{top:number;bottom:number;left:number;right:number}|undefined>(undefined);
  const margin=space.md;
  const maxWidth=()=>Math.min(280*textScale(),Math.max(0,windowSize().width-insets().left-insets().right-2*margin));
  const progressValue=()=>{
    const value=p.progress;
    return value!=null && Number.isFinite(value) && value>=0 && value<=100?{text:value+'%'}:undefined;
  };

  let focused=false;
  let closeTimer:ReturnType<typeof setTimeout>|undefined;
  function cancelClose(){
    if(closeTimer!==undefined)clearTimeout(closeTimer);
    closeTimer=undefined;
  }
  cleanup(cancelClose);
  function setOpen(next:boolean){
    cancelClose();
    open.set(next);
  }
  function leave(){
    cancelClose();
    if(!focused)closeTimer=setTimeout(()=>setOpen(false),150);
  }

  return <AppPopover open={open()} onOpenChange={e=>setOpen(e.open)}
    placement={p.placement??'top'} offset={space.sm} margin={margin} padding={0}
    style={p.style} popupStyle={{maxWidth:maxWidth()}}
    trigger={
      <View role="button" focusable class={'rounded-md '+focusRingClass}
        accessibilityLabel={p.label} accessibilityDescription={p.description}
        accessibilityValue={progressValue()} accessibilityState={{expanded:open()}}
        hitSlop={hitSlop()} onLayout={touch?e=>{
          const {width,height}=e.bounds.size;
          const x=Math.max(0,Math.ceil((touch-width)/2));
          const y=Math.max(0,Math.ceil((touch-height)/2));
          const prev=untracked(hitSlop);
          if(prev && prev.top===y && prev.bottom===y && prev.left===x && prev.right===x)return;
          hitSlop.set({top:y,bottom:y,left:x,right:x});
        }:undefined}
        onMouseEnter={()=>setOpen(true)} onMouseLeave={leave}
        onFocus={()=>{
          focused=inputModality()==='keyboard';
          if(focused)setOpen(true);
        }}
        onBlur={()=>{
          if(focused)setOpen(false);
          focused=false;
        }}>
        {p.trigger}
      </View>
    }>
    <View onMouseEnter={cancelClose} onMouseLeave={leave}>
      <AppScroll style={{maxHeight:windowSize().height/2}} contentClass={`${layoutSpace.tightGap} ${layoutSpace.rowPad}`}>
        <View class="flex-row items-center justify-between gap-3">
          <Text class="text-popover-foreground" style={{...chatType.role,minWidth:0,flexShrink:1}}>{p.label}</Text>
          <If when={progressValue()}>{value=>
            <Text class="text-action-soft-foreground" style={{...chatType.role,...tabular,flexShrink:0}}>{value().text}</Text>
          }</If>
        </View>
        <If when={p.description}>{description=>
          <Text class="text-muted-foreground" style={touch?{fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight}:typeScale.caption}>{description()}</Text>
        }</If>
      </AppScroll>
    </View>
  </AppPopover>;
}
