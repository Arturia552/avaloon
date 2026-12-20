import {computed,linkedSignal,platform,safeAreaInsets,signal,Text,View,windowSize} from 'nsh';
import {Button} from 'nsh/base';
import {AppPopover,AppScroll,chatType,focusRingClass,tooltip} from '../../shared/ui';

/** Single-line toolbar heading that opens a full-text popover when truncated by ellipsis or newlines. */
export function ToolbarTitle(p:{title:string}){
  const width=signal(0),naturalWidth=signal(0);
  const titleStyle=platform.desktop?{...chatType.title,fontSize:17,lineHeight:24}:chatType.title;
  const truncated=computed(()=>width()>0 && (naturalWidth()>width() || /[\r\n]/.test(p.title)));
  const open=linkedSignal(()=>{
    void truncated();
    return false;
  });
  const insets=safeAreaInsets();

  return <View style={{minWidth:0}} onLayout={e=>width.set(e.bounds.size.width)}>
    <If when={truncated()} else={
      <Text role="header" accessibilityLevel={1} class="text-foreground"
        style={{...titleStyle,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{p.title}</Text>
    }>
      <AppPopover open={open()} onOpenChange={e=>open.set(e.open && truncated())}
        placement="bottom" align="start" padding={0}
        width={Math.min(360,Math.max(0,windowSize().width-insets().left-insets().right-24))}
        style={{minWidth:0,maxWidth:'100%'}}
        trigger={
          <Button accessibilityLabel={p.title} accessibilityHint="查看完整标题" expanded={open()} hasPopup
            class={'bg-transparent '+focusRingClass} style={{minWidth:0,maxWidth:'100%',alignItems:'flex-start'}}
            tooltip={!open()?tooltip(p.title):undefined}>
            <Text role="header" accessibilityLevel={1} class="text-foreground"
              style={{...titleStyle,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{p.title}</Text>
          </Button>
        }>
        <AppScroll style={{maxHeight:windowSize().height/2}} contentClass="px-3 py-2">
          <Text testID="toolbar-title-full" class="text-foreground" style={chatType.body}>{p.title}</Text>
        </AppScroll>
      </AppPopover>
    </If>
    {/* NSH Text has no truncation-state callback; measure single-line natural width to detect ellipsis. */}
    <View accessibilityElementsHidden importantForAccessibility="no-hide-descendants"
      style={{position:'absolute',top:0,left:0,right:0,flexDirection:'row',overflow:'hidden',visibility:'hidden',pointerEvents:'none'}}>
      <Text style={{...titleStyle,flexShrink:0,numberOfLines:1}}
        onLayout={e=>naturalWidth.set(e.bounds.size.width)}>{p.title}</Text>
    </View>
  </View>;
}
