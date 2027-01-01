import {computed,linkedSignal,platform,safeAreaInsets,signal,Text,untracked,View,windowSize} from 'nsh';
import {Button} from 'nsh/base';
import {AppPopover,AppScroll,chatType,focusRingClass,hapticSelection,layoutSpace,mobileTouchSize,pressScale,pressTransition,space} from '../../shared/ui';

/** Single-line toolbar heading; desktop relies on native hover expansion and uses a popover for multiline titles, while mobile detects ellipsis truncation. */
export function ToolbarTitle(p:{title:string}){
  const titleStyle=chatType.title;
  const hasNewline=()=>/[\r\n]/.test(p.title);
  const width=platform.desktop?null:signal(0);
  const naturalWidth=platform.desktop?null:signal(0);
  const truncated=computed(()=>width && naturalWidth
    ? width()>0 && (naturalWidth()>width() || hasNewline())
    : hasNewline());
  const open=linkedSignal(()=>{
    void truncated();
    return false;
  });
  const insets=safeAreaInsets();
  const touch=mobileTouchSize();
  const triggerHitSlop=touch
    ? {
      top:Math.max(space.xs,Math.ceil((touch-titleStyle.lineHeight)/2)),
      bottom:Math.max(space.xs,Math.ceil((touch-titleStyle.lineHeight)/2)),
      left:space.xs,
      right:space.xs
    }
    : undefined;

  return <View style={{minWidth:0}} onLayout={width?e=>{
    const w=e.bounds.size.width;
    if(w>0 && Math.abs(w-untracked(width))>0.5)width.set(w);
  }:undefined}>
    <If when={truncated()} else={
      <Text role="header" accessibilityLevel={1} class="text-foreground"
        style={{...titleStyle,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{p.title}</Text>
    }>
      <AppPopover open={open()} onOpenChange={e=>{
        const next=e.open && truncated();
        if(next && !untracked(open))hapticSelection();
        open.set(next);
      }}
        placement="bottom" align="start" padding={0}
        width={Math.min(360,Math.max(0,windowSize().width-insets().left-insets().right-2*space.md))}
        style={{minWidth:0,maxWidth:'100%'}}
        trigger={
          <Button accessibilityLabel={p.title} accessibilityHint="查看完整标题" expanded={open()} hasPopup
            hitSlop={triggerHitSlop}
            activeStyle={pressScale()}
            class={'bg-transparent rounded-md hover:bg-muted/60 active:bg-muted '+focusRingClass}
            style={{minWidth:0,maxWidth:'100%',alignItems:'flex-start',...pressTransition()}}>
            <Text role="header" accessibilityLevel={1} class="text-foreground"
              style={{...titleStyle,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{p.title}</Text>
          </Button>
        }>
        <AppScroll style={{maxHeight:windowSize().height/2}} contentClass={layoutSpace.rowPad}>
          <Text testID="toolbar-title-full" class="text-foreground" style={chatType.body}>{p.title}</Text>
        </AppScroll>
      </AppPopover>
    </If>
    <If when={!platform.desktop}>
      {/* NSH Text has no truncation-state callback; measure single-line natural width to detect ellipsis. */}
      <View accessibilityElementsHidden importantForAccessibility="no-hide-descendants"
        style={{position:'absolute',top:0,left:0,right:0,flexDirection:'row',overflow:'hidden',visibility:'hidden',pointerEvents:'none'}}>
        <Text style={{...titleStyle,flexShrink:0,numberOfLines:1}}
          onLayout={e=>{
            const w=e.bounds.size.width;
            if(naturalWidth && w>=0 && Math.abs(w-untracked(naturalWidth))>0.5)naturalWidth.set(w);
          }}>{p.title}</Text>
      </View>
    </If>
  </View>;
}
