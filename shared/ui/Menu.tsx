import {Animated,cleanup,createAnimatedValue,effect,Overlay,platform,reduceMotion,Text,View,type Bounds,type CompositeAnimation,type JSX,type Point,type ViewRef,type ViewStyle} from 'nsh';
import {ContextMenu,Menu,MenuItem,MenuSeparator,Popover,type Align,type OpenChangeReason,type Placement} from 'nsh/base';
import {Glyph,type SymbolName} from './Icon';
import {hapticSelection,layoutSpace,menuSurface,mobileHeaderIslandSurface,mobileTouchSize,motion,popupEdgeStyle,popupSurface,pressScale,pressTransition,radius,space,spring,typeScale} from './tokens';

function edgeForPlacement(placement?:Placement):'top'|'bottom'|'left'|'right'{
  if(placement==='top')return 'bottom';
  if(placement==='left')return 'right';
  if(placement==='right')return 'left';
  return 'top';
}

/** Default Tailwind classes for the mobile menu grabber touch target. */
export const MENU_GRABBER_CLASS='w-full h-6 items-center justify-center';
const MENU_GRABBER_BAR_CLASS='w-9 h-1 rounded-full bg-muted-foreground/35';
const MENU_GRABBER_ACCESSIBILITY_LABEL='下滑关闭';

/** Returns platform-appropriate grabber configuration for dropdown and context menus. */
export function menuGrabberConfig(isDesktop=platform.desktop):{
  grabber:boolean;
  grabberClass:string;
  grabberContent:JSX.Element;
  grabberAccessibilityLabel:string;
}{
  return {
    grabber:!isDesktop,
    grabberClass:MENU_GRABBER_CLASS,
    grabberContent:()=><View accessible={false} class={MENU_GRABBER_BAR_CLASS}/>,
    grabberAccessibilityLabel:MENU_GRABBER_ACCESSIBILITY_LABEL
  };
}

/** Props for AppMenu. */
export interface AppMenuProps{
  open?:boolean;
  onOpenChange?:(e:{open:boolean})=>void;
  placement?:Placement;
  align?:Align;
  offset?:number;
  margin?:number;
  minWidth?:number;
  header?:JSX.Element;
  trigger:JSX.Element;
  children:JSX.Element;
}

/** Styled dropdown menu on desktop that adapts into a bottom sheet on mobile. */
export function AppMenu(p:AppMenuProps){
  const edgeStyle=()=>popupEdgeStyle(edgeForPlacement(p.placement));
  const grabber=menuGrabberConfig();
  return <Menu open={p.open} onOpenChange={p.onOpenChange} placement={p.placement} align={p.align} offset={p.offset??space.sm} margin={p.margin??space.md}
    backdropClass="bg-scrim"
    grabber={grabber.grabber}
    grabberClass={grabber.grabberClass}
    grabberContent={grabber.grabberContent}
    grabberAccessibilityLabel={grabber.grabberAccessibilityLabel}
    popupClass={!platform.desktop?'bg-card':undefined}
    popupStyle={menuSurface(p.minWidth??184)}
    popupStartingStyle={edgeStyle()}
    popupEndingStyle={edgeStyle()}
    header={p.header}
    trigger={p.trigger}>
    <View class={layoutSpace.tightGap}>{p.children}</View>
  </Menu>;
}

/** Props for AppContextMenu. */
export interface AppContextMenuProps{
  open?:boolean;
  onOpenChange?:(e:{open:boolean})=>void;
  minWidth?:number;
  class?:string;
  style?:ViewStyle;
  header?:JSX.Element;
  trigger:JSX.Element;
  children:JSX.Element;
}

/** Styled right-click / long-press context menu. */
export function AppContextMenu(p:AppContextMenuProps){
  const edgeStyle=()=>popupEdgeStyle('top');
  const grabber=menuGrabberConfig();
  return <ContextMenu
    open={p.open}
    onOpenChange={p.onOpenChange}
    class={p.class}
    style={p.style}
    backdropClass="bg-scrim"
    grabber={grabber.grabber}
    grabberClass={grabber.grabberClass}
    grabberContent={grabber.grabberContent}
    grabberAccessibilityLabel={grabber.grabberAccessibilityLabel}
    popupClass={!platform.desktop?'bg-card':undefined}
    popupStyle={menuSurface(p.minWidth??164)}
    popupStartingStyle={edgeStyle()}
    popupEndingStyle={edgeStyle()}
    header={p.header}
    trigger={p.trigger}>
    <View class={layoutSpace.tightGap}>{p.children}</View>
  </ContextMenu>;
}

/** Visual separator between groups inside AppMenu and AppContextMenu. */
export function AppMenuSeparator(p:{class?:string;style?:ViewStyle}={}){
  return <MenuSeparator class={'h-1'+(p.class?' '+p.class:'')} style={p.style}/>;
}

/** Props for AppMenuItem. */
export interface AppMenuItemProps{
  disabled?:boolean;
  haptic?:boolean;
  label:string;
  accessibilityLabel?:string;
  icon?:SymbolName;
  danger?:boolean;
  size?:'sm'|'md';
  onSelect:()=>void;
}

/** Styled menu action item with optional icon, danger styling, and mobile haptics. */
export function AppMenuItem(p:AppMenuItemProps){
  const compact=()=>p.size==='sm';
  return <MenuItem disabled={p.disabled} destructive={p.danger} accessibilityLabel={p.accessibilityLabel??p.label} onSelect={()=>{if(p.haptic!==false)hapticSelection();p.onSelect();}}
    class="flex-row items-center px-3 py-1 rounded-lg disabled:opacity-45"
    classList={{
      'gap-3':!!p.icon,
      [layoutSpace.inlineGap]:!p.icon,
      'hover:bg-muted focus:bg-muted active:bg-accent':!p.danger,
      'hover:bg-destructive/10 focus:bg-destructive/10 active:bg-destructive/15':!!p.danger
    }}
    activeStyle={pressScale()}
    style={{minHeight:mobileTouchSize()??(compact()?34:38),borderRadius:radius.md,...pressTransition()}}>
    <If when={p.icon}>{icon=><View accessible={false} class="w-5 items-center justify-center" style={{flexShrink:0}}><Glyph name={icon()} size={!platform.desktop?18:16} tone={p.danger?'danger':'default'}/></View>}</If>
    <Text classList={{'text-destructive':!!p.danger,'text-foreground':!p.danger}}
      style={{minWidth:0,flexShrink:1,...typeScale.label}}>{p.label}</Text>
  </MenuItem>;
}

/** Props for AppPopover. */
export interface AppPopoverProps{
  open?:boolean;
  defaultOpen?:boolean;
  onOpenChange?:(e:{open:boolean;reason:OpenChangeReason})=>void;
  onOpen?:()=>void;
  onClose?:()=>void;
  onCancel?:()=>void;
  placement?:Placement;
  align?:Align;
  offset?:number;
  margin?:number;
  width?:number;
  padding?:number;
  /** Surface style preset ("popover" default or "glass" for mobile header menus). */
  surface?:'popover'|'glass';
  closeOnEscape?:boolean;
  closeOnPressOutside?:boolean;
  anchor?:ViewRef|null;
  popupClass?:string;
  popupStyle?:ViewStyle;
  class?:string;
  style?:ViewStyle;
  trigger:JSX.Element;
  children:JSX.Element;
}

/** Styled anchored popover wrapping nsh/base Popover with theme surface and edge spring motion. */
export function AppPopover(p:AppPopoverProps){
  const edgeStyle=()=>popupEdgeStyle(edgeForPlacement(p.placement));
  const surfaceStyle=():ViewStyle=>{
    const base:ViewStyle={
      ...(p.surface==='glass'?mobileHeaderIslandSurface():{}),
      ...(p.padding!==undefined?{padding:p.padding}:{}),
      ...(p.width!==undefined?{width:p.width}:{}),
      overflow:'hidden',
      ...p.popupStyle
    };
    return popupSurface(base);
  };
  return <Popover
    open={p.open}
    defaultOpen={p.defaultOpen}
    onOpenChange={p.onOpenChange}
    onOpen={p.onOpen}
    onClose={p.onClose}
    onCancel={p.onCancel}
    placement={p.placement??'bottom'}
    align={p.align??'center'}
    offset={p.offset??space.sm}
    margin={p.margin??space.md}
    closeOnEscape={p.closeOnEscape??true}
    closeOnPressOutside={p.closeOnPressOutside??true}
    anchor={p.anchor}
    class={p.class}
    style={p.style}
    popupClass={p.popupClass}
    popupStyle={surfaceStyle()}
    popupStartingStyle={edgeStyle()}
    popupEndingStyle={edgeStyle()}
    trigger={p.trigger}>
    {p.children}
  </Popover>;
}

/** Props for AppOverlay. */
export interface AppOverlayProps{
  anchor?:ViewRef|Point|Bounds|null;
  placement?:Placement;
  align?:Align;
  offset?:number;
  margin?:number;
  onPressOutside?:()=>void;
  onCancel?:()=>void;
  width?:number;
  children:JSX.Element;
}

/** Anchored floating overlay card with spring entrance. */
export function AppOverlay(p:AppOverlayProps){
  const opacity=createAnimatedValue(1);
  const scale=createAnimatedValue(1);
  const shift=createAnimatedValue(0);
  let animDirty=false;
  let animSeq=0;
  let disposed=false;
  cleanup(()=>{disposed=true;animSeq++;});
  effect(()=>{
    const placement=p.placement;
    if(reduceMotion()){
      if(animDirty){
        const seq=++animSeq;
        queueMicrotask(()=>{
          if(disposed || seq!==animSeq)return;
          animDirty=false;
          opacity.set(1);scale.set(1);shift.set(0);
        });
      }
      return;
    }
    const seq=++animSeq;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(disposed || seq!==animSeq)return;
      animDirty=true;
      opacity.set(0);scale.set(0.95);shift.set(placement==='top'?space.sm:-space.sm);
      anim=Animated.parallel([
        Animated.timing(opacity,{toValue:1,duration:motion.instant,easing:'easeOut'}),
        Animated.spring(scale,{toValue:1,...spring.snappy}),
        Animated.spring(shift,{toValue:0,...spring.snappy})
      ]);
      void anim.start();
    });
    return ()=>{
      if(seq===animSeq)animSeq++;
      anim?.stop();
    };
  });
  return <Overlay anchor={p.anchor} placement={p.placement??'top'} align={p.align??'start'} offset={p.offset??space.sm} margin={p.margin??space.md}
    onPressOutside={p.onPressOutside} onCancel={p.onCancel}>
    <View style={{
      ...popupSurface({padding:0,width:p.width,overflow:'hidden'}),
      ...(reduceMotion()?{}:{opacity,transform:[{scale},{translateY:shift}]})
    }}>
      {p.children}
    </View>
  </Overlay>;
}
