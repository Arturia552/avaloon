import {cleanup,computed,effect,linkedSignal,platform,reduceMotion,Text,untracked,View,type TextStyle,type ViewRef,type ViewStyle} from 'nsh';
import {Button,Tooltip} from 'nsh/base';
import {DesktopDialogContext} from './Dialog';
import {Glyph,type SymbolName} from './Icon';
import {Spinner,TopProgressBar} from './Primitives';
import {
  codeFontFamily,color,controlMetrics,dialogStyles,focusRingClass,hapticSelection,isMobilePlatform,layoutSpace,mobileControlMetrics,mobileGlassIslandSurface,mobileTouchSize,motion,pressScale,pressTransition,primaryPressedShadow,primaryShadow,primaryTouchShadow,radius,softShadow,space,springCurve,
  supportsDesktopBackdropBlur,tabular,textAction,toneBgClass,typeClass,typeScale,type ControlSize,type IconTone,type SemanticTone
} from './tokens';

/** Builds a themed tooltip element when text is provided. */
export function tooltip(text?:string){
  if(!platform.desktop || !text)return undefined;
  return <Tooltip class={`max-w-[280px] bg-primary rounded-md ${layoutSpace.rowPad}`+(reduceMotion()?'':' transition')}
    startingClass={reduceMotion()?'opacity-0':'opacity-0 scale-95'}
    endingClass={reduceMotion()?'opacity-0':'opacity-0 scale-95'}
    style={reduceMotion()?undefined:{transitionDuration:motion.instant,transitionTimingFunction:springCurve}}>
    <Text class={`${typeClass.label} text-primary-foreground`}>{text}</Text>
  </Tooltip>;
}

/** Handle passed to Action press handlers to restore keyboard focus later. */
export type ActionOrigin=Pick<ViewRef,'focus'>;
const actionNodes=new Map<string,ViewRef>();
/** Registers a focusable button ref, optionally keyed by focusId for focus restoration. */
export function actionRef(id?:string){
  let node:ViewRef|undefined;
  cleanup(()=>{if(id && actionNodes.get(id)===node)actionNodes.delete(id);});
  return {
    bind(view:ViewRef){node=view;if(id)actionNodes.set(id,view);},
    focus(){(id?actionNodes.get(id):node)?.focus();}
  };
}

/** Visual variants supported by Action. */
export type ActionVariant='primary'|'tonal'|'secondary'|'ghost'|'danger'|'subtle'|'text'|'danger-text'|'chip'|'danger-chip';
/** Shape presets for Action containers. */
export type ActionShape='default'|'composer'|'card';

/** Props for the primary command button primitive Action. */
export interface ActionProps{
  testID?:string;
  /** Accessible and visible label of the command. */
  label:string;
  /** Optional accessible name override (falls back to label). */
  accessibilityLabel?:string;
  /** Semantic visual variant (defaults to secondary). */
  variant?:ActionVariant;
  /** Control size scale. */
  size?:ControlSize;
  /** Keep compact visual height and use hitSlop for touch targets instead of stretching width/height. */
  compact?:boolean;
  /** Optional shape preset for composer-embedded controls. */
  shape?:ActionShape;
  /** Applies tabular numerals on label text. */
  tabular?:boolean;
  /** Applies monospace code font family on label text. */
  mono?:boolean;
  /** Stable identifier used to restore focus after closing a detail view. */
  focusId?:string;
  onBind?:(view:ViewRef)=>void;
  touch?:boolean;
  initialFocus?:boolean;
  selected?:boolean;
  disabled?:boolean;
  busy?:boolean;
  busyLabel?:string;
  centered?:boolean;
  fullWidth?:boolean;
  minWidth?:number;
  expanded?:boolean;
  hasPopup?:boolean;
  icon?:SymbolName;
  leadingIcon?:SymbolName;
  trailingIcon?:SymbolName;
  dot?:SemanticTone;
  dotTestID?:string;
  hint?:string;
  /** Command handler (preferred NSH naming). */
  onPress?:(trigger:ActionOrigin)=>void;
}

interface GlyphHover{
  active:()=>boolean;
  onMouseEnter:()=>((()=>void)|undefined);
  onMouseLeave:()=>((()=>void)|undefined);
}

const noopGlyphHover:GlyphHover={
  active:()=>false,
  onMouseEnter:()=>undefined,
  onMouseLeave:()=>undefined
};

function glyphHover(enabled:()=>boolean):GlyphHover{
  if(!platform.desktop)return noopGlyphHover;
  const canHover=computed(enabled);
  const active=linkedSignal(()=>{
    canHover();
    return false;
  });
  const enter=()=>active.set(true);
  const leave=()=>active.set(false);
  return {
    active:()=>canHover() && active(),
    onMouseEnter:()=>canHover()?enter:undefined,
    onMouseLeave:()=>canHover()?leave:undefined
  };
}

function hasGetter(obj:object,key:string):boolean{
  const desc=Object.getOwnPropertyDescriptor(obj,key);
  return !!desc && typeof desc.get==='function';
}

function ActionGlyph(p:{icon:SymbolName;busy?:boolean;size?:number;tone:IconTone;ink?:string;hover:GlyphHover;selected?:boolean;animate?:boolean}){
  return <If when={p.busy} else={<Glyph name={p.icon} hovered={p.hover.active()} selected={p.selected} size={p.size} tone={p.tone} ink={p.ink} animate={p.animate}/>}>
    <Spinner size={p.size??18} tone={p.tone} ink={p.ink}/>
  </If>;
}

function ButtonProgress(){
  return <View accessible={false} importantForAccessibility="no-hide-descendants" accessibilityElementsHidden
    class="absolute left-1.5 right-1.5 bottom-0.5 h-0.5"
    style={{pointerEvents:'none'}}>
    <TopProgressBar active decorative/>
  </View>;
}

function ActionLabel(p:{
  label:string;
  busy?:boolean;
  busyLabel?:string;
  class?:string;
  classList?:Record<string,boolean>;
  textStyle:TextStyle;
}){
  const shown=()=>p.busy && p.busyLabel?p.busyLabel:p.label;
  const reserve=()=>!!p.busyLabel && p.busyLabel!==p.label;
  return <If when={reserve()} else={
    <Text class={p.class} classList={p.classList} style={p.textStyle}>{shown()}</Text>
  }>
    <View style={{display:'grid',gridTemplateColumns:'minmax(0, 1fr)',alignItems:'center',justifyItems:'center',minWidth:0,flexShrink:1}}>
      <Text
        accessible={p.busy?false:undefined}
        importantForAccessibility={p.busy?'no-hide-descendants':'auto'}
        accessibilityElementsHidden={!!p.busy}
        class={p.class} classList={p.classList}
        style={{...p.textStyle,gridRow:1,gridColumn:1,visibility:p.busy?'hidden':'visible',pointerEvents:p.busy?'none':undefined}}>
        {p.label}
      </Text>
      <Text
        accessible={p.busy?undefined:false}
        importantForAccessibility={p.busy?'auto':'no-hide-descendants'}
        accessibilityElementsHidden={!p.busy}
        class={p.class} classList={p.classList}
        style={{...p.textStyle,gridRow:1,gridColumn:1,visibility:p.busy?'visible':'hidden',pointerEvents:p.busy?undefined:'none'}}>
        {p.busyLabel}
      </Text>
    </View>
  </If>;
}

/** Styled semantic button supporting icons, busy spinners, touch hitSlop, and focus restoration. */
export function Action(p:ActionProps){
  const disabled=computed(()=>!!p.disabled || !!p.busy);
  const hasIconProp=hasGetter(p,'icon') || !!p.icon
    || hasGetter(p,'leadingIcon') || !!p.leadingIcon
    || hasGetter(p,'trailingIcon') || !!p.trailingIcon;
  const hover=hasIconProp
    ? glyphHover(()=>!disabled() && !!(p.icon || p.leadingIcon || p.trailingIcon))
    : noopGlyphHover;
  const origin=actionRef(p.focusId);
  let boundNode:ViewRef|null=null;
  let focusedOnce=false;
  let disposed=false;
  cleanup(()=>{
    disposed=true;
    boundNode=null;
  });
  const scheduleInitialFocus=(node:ViewRef)=>{
    if(focusedOnce)return;
    focusedOnce=true;
    queueMicrotask(()=>{
      if(!disposed && boundNode===node)node.focus();
    });
  };
  const bind=(view:ViewRef)=>{
    origin.bind(view);
    boundNode=view;
    p.onBind?.(view);
    if(untracked(()=>p.initialFocus)){
      scheduleInitialFocus(view);
    }
  };
  effect(()=>{
    if(p.initialFocus && boundNode){
      scheduleInitialFocus(boundNode);
    }
  });
  const resolveVariant=():ActionVariant=>p.variant??'secondary';
  const isChip=()=>resolveVariant()==='chip' || resolveVariant()==='danger-chip';
  const isDangerChip=()=>resolveVariant()==='danger-chip';
  const isQuietChip=()=>resolveVariant()==='chip' && !!p.compact;
  const isCompact=()=>!!p.compact || isChip();
  const isSolidDanger=()=>resolveVariant()==='danger';
  const isDanger=()=>isSolidDanger() || resolveVariant()==='danger-text' || isDangerChip();
  const isSubtle=()=>resolveVariant()==='subtle';
  const isText=()=>isSubtle() || resolveVariant()==='text' || resolveVariant()==='danger-text';
  const isGhost=()=>resolveVariant()==='ghost';
  const isPrimary=()=>resolveVariant()==='primary';
  const isTonal=()=>resolveVariant()==='tonal';
  const isSecondary=()=>resolveVariant()==='secondary';
  const card=()=>p.shape==='card';
  const cardBusy=()=>card() && !!p.busy;
  const inDialog=DesktopDialogContext();
  const dialogButton=()=>inDialog && !p.touch && !p.icon && !isCompact() && !isText() && (p.shape??'default')==='default';
  const dialogMedium=()=>dialogButton() && (p.size??'md')==='md';
  const touchScaled=()=>!!p.touch && !p.icon && p.shape!=='composer';
  const metric=()=>{
    if(dialogMedium())return dialogStyles.control;
    const size=p.size??'md';
    return touchScaled()?mobileControlMetrics[size]:controlMetrics[size];
  };
  const iconBox=()=>p.touch?(mobileTouchSize()??44):controlMetrics[p.size??'md'].iconSize;
  const useExpandedSurface=()=>p.selected===undefined && !disabled();
  const textInk=()=>{
    if(disabled())return textAction.ink.disabled;
    if(isDanger())return textAction.ink.danger;
    if(isSubtle())return textAction.ink.link;
    return p.selected || p.expanded?textAction.ink.selected:textAction.ink.neutral;
  };
  const textTone=():IconTone=>{
    if(disabled())return 'muted';
    if(isDanger())return 'danger';
    if(isSubtle())return 'link';
    return p.selected || p.expanded?'default':'muted';
  };
  const textTouch=()=>mobileTouchSize()??(p.touch?44:undefined);
  const compactHeight=()=>p.compact?26:p.size==='md'?30:28;
  const buttonHeight=()=>{
    if(p.icon)return iconBox();
    if(isCompact())return compactHeight();
    if(touchScaled() || dialogMedium())return metric().minHeight;
    if(p.touch)return iconBox();
    return isGhost()?Math.max(28,metric().minHeight-4):metric().minHeight;
  };
  const hitSlop=()=>{
    if(p.icon)return undefined;
    const target=mobileTouchSize();
    const height=isCompact()?compactHeight():touchScaled()?metric().minHeight:undefined;
    if(!target || !height || height>=target)return undefined;
    const y=Math.min(isCompact()?4:6,Math.max(4,Math.ceil((target-height)/2)));
    const x=p.fullWidth?0:2;
    return {top:y,bottom:y,left:x,right:x};
  };
  const accessibleLabel=()=>p.busy && p.busyLabel?p.busyLabel:(p.accessibilityLabel??p.label);
  const labelStyle=():TextStyle=>({
    ...(p.mono?{fontFamily:codeFontFamily}:{}),
    ...(p.tabular?tabular:{})
  });
  const showBar=()=>!!p.busy && !p.icon && !p.leadingIcon;
  const invoke=()=>{if(!disabled())p.onPress?.(origin);};
  const glyphTone=():IconTone=>{
    if(cardBusy())return 'default';
    if(disabled())return 'muted';
    if(isPrimary())return 'action';
    if(isTonal())return 'action-soft';
    if(isDanger())return 'danger';
    if(isGhost() && !p.selected && !p.expanded)return 'muted';
    return 'default';
  };
  const leadingIconSize=()=>p.size==='lg' && touchScaled()?16:14;

  const fontSize=()=>isCompact()?(textTouch()?mobileControlMetrics.sm.fontSize:controlMetrics.sm.fontSize):metric().fontSize;

  return <If when={isText()} else={
    <Button testID={p.testID} onMouseEnter={hover.onMouseEnter()} onMouseLeave={hover.onMouseLeave()} ref={bind} accessibilityLabel={accessibleLabel()} accessibilityHint={p.hint} accessibilityLiveRegion={cardBusy()?'polite':undefined}
      tooltip={p.icon?tooltip(p.hint||p.label):undefined} disabled={disabled()} busy={p.busy}
      selected={p.selected} expanded={p.expanded} hasPopup={p.hasPopup} hitSlop={hitSlop()} onPress={invoke}
      class={focusRingClass}
      classList={{
        'relative':showBar() || (!!p.icon && !!p.dot),
        'self-stretch':!!p.fullWidth,
        'self-center':!p.fullWidth && !!p.centered,
        'self-start':!p.fullWidth && !p.centered,
        'w-full':!p.icon && !!p.fullWidth,
        'items-center justify-center':!!p.icon,
        'flex-row items-center justify-center':!p.icon,
        [layoutSpace.tightGap]:!p.icon && isCompact(),
        [layoutSpace.inlineGap]:!p.icon && !isCompact(),
        'disabled:bg-muted':card()?!p.busy:!isGhost(),
        'disabled:opacity-50':!isGhost() && !card() && !p.busy,
        'disabled:opacity-100':card() || !!p.busy,
        'disabled:bg-accent disabled:border-ring':cardBusy(),
        'border border-border':card() && !isPrimary() && !isTonal(),
        'bg-muted/65 hover:bg-muted active:bg-accent selected:bg-accent':card() && !isPrimary() && !isTonal() && !disabled(),
        'disabled:opacity-45':isGhost() && !p.busy,
        'bg-action hover:bg-action-hover active:bg-action-active':isPrimary() && !disabled(),
        'bg-action-soft hover:bg-action-soft-hover active:bg-action-soft-active selected:bg-action-soft-active':isTonal() && !disabled(),
        'border border-input':dialogButton() && (isSecondary() || isSolidDanger()),
        'bg-card hover:bg-muted active:bg-accent selected:bg-accent':dialogButton() && isSecondary() && !disabled(),
        'bg-card hover:bg-destructive/10 active:bg-destructive/15':dialogButton() && isSolidDanger() && !disabled(),
        'bg-secondary hover:bg-muted active:bg-accent selected:bg-accent':!dialogButton() && isSecondary() && !card() && !disabled(),
        'bg-transparent hover:bg-accent active:bg-accent selected:bg-card':isGhost(),
        'aria-expanded:bg-card':useExpandedSurface() && isGhost(),
        'aria-expanded:bg-action-soft-active':useExpandedSurface() && isTonal(),
        'aria-expanded:bg-accent':useExpandedSurface() && !isPrimary() && !isTonal() && !isGhost() && !isDangerChip() && !isSolidDanger(),
        'bg-destructive/10 hover:bg-destructive/15 active:bg-destructive/20':isDangerChip() || (!dialogButton() && isSolidDanger() && !card() && !disabled()),
        'bg-secondary/75 hover:bg-muted active:bg-accent selected:bg-accent':isQuietChip(),
        'bg-muted/85 hover:bg-accent active:bg-accent selected:bg-accent':!card() && !isPrimary() && !isTonal() && !isSecondary() && !isGhost() && !isDangerChip() && !isQuietChip() && !isSolidDanger()
      }}
      activeStyle={disabled()?undefined:isPrimary()?(p.touch || !platform.desktop?pressScale(!!p.icon):{...pressScale(!!p.icon),boxShadow:primaryPressedShadow}):pressScale(!!p.icon)}
      style={{
        maxWidth:'100%',
        boxShadow:isPrimary() && !disabled()?(p.touch || !platform.desktop?primaryTouchShadow:primaryShadow):undefined,
        minHeight:buttonHeight(),
        minWidth:p.icon?iconBox():touchScaled()?(p.size==='lg'?Math.max(iconBox(),p.minWidth??0):p.minWidth):p.touch && (card() || !isCompact())?Math.max(iconBox(),p.minWidth??0):p.minWidth,
        width:p.icon?iconBox():undefined,
        paddingHorizontal:p.icon?0:isChip()?(p.compact?8:10):metric().padX,
        paddingVertical:p.icon?0:isChip()?(p.compact?2:3):p.compact?3:metric().padY,
        borderRadius:p.shape==='composer'?(p.touch && p.icon?Math.round(iconBox()/2):radius.composerInner):p.icon?Math.round(iconBox()/2):isCompact()?radius.control:metric().radius,
        ...pressTransition(!!p.icon)
      }}>
      <If when={p.icon} else={
        <>
          <If when={p.leadingIcon}>{icon=><View class="shrink-0">
            <ActionGlyph hover={hover} selected={!disabled() && (p.selected || p.expanded)} icon={icon()} size={leadingIconSize()} tone={glyphTone()} busy={p.busy} animate={platform.desktop}/>
          </View>}</If>
          <ActionLabel
            label={p.label}
            busy={p.busy}
            busyLabel={p.busyLabel}
            classList={{
              'text-center':card(),
              'text-muted-foreground':!cardBusy() && (disabled() || (isGhost() && !p.selected && !p.expanded && !isDanger())),
              'text-foreground':cardBusy() || (!disabled() && !isPrimary() && !isTonal() && !isDanger() && !isQuietChip() && (!isGhost() || !!p.selected || !!p.expanded)),
              'text-action-foreground':!disabled() && isPrimary(),
              'text-action-soft-foreground':!disabled() && isTonal(),
              'text-destructive':!disabled() && !isPrimary() && !isTonal() && isDanger(),
              'text-foreground/85':!disabled() && isQuietChip()
            }}
            textStyle={{minWidth:0,flexShrink:1,fontWeight:p.selected?600:isGhost() || isChip()?500:600,fontSize:fontSize(),...labelStyle()}}/>
          <If when={p.trailingIcon}>{icon=><View class="shrink-0"><Glyph hovered={hover.active()} selected={!disabled() && (p.selected || p.expanded)} name={icon()} size={14} tone={glyphTone()} animate={platform.desktop}/></View>}</If>
        </>
      }>{icon=><ActionGlyph hover={hover} selected={!disabled() && (p.selected || p.expanded)} icon={icon()} tone={glyphTone()} busy={p.busy} animate={platform.desktop}/>}</If>
      <If when={showBar()}><ButtonProgress/></If>
      <If when={p.icon?p.dot:undefined}>{dot=><View testID={p.dotTestID} accessible={false} class={'absolute w-[7px] h-[7px] rounded-full '+toneBgClass(dot())+(p.touch?' top-2 right-2':' top-1 right-1')}/>}</If>
    </Button>
  }>
    <Button testID={p.testID} onMouseEnter={hover.onMouseEnter()} onMouseLeave={hover.onMouseLeave()} ref={bind} class={'group flex-row items-center justify-center bg-transparent border-0 '+focusRingClass}
      classList={{
        'relative':showBar() || (!!p.icon && !!p.dot),
        'self-stretch':!!p.fullWidth,
        'self-center':!p.fullWidth && !!p.centered,
        'self-start':!p.fullWidth && !p.centered,
        'w-full':!p.icon && !!p.fullWidth,
        [textAction.linkSurface]:!disabled() && isSubtle() && !isDanger(),
        [textAction.neutralSurface]:!disabled() && (!isSubtle() || isDanger()),
        'aria-expanded:bg-hit':useExpandedSurface() && isSubtle() && !isDanger(),
        'aria-expanded:bg-card':useExpandedSurface() && (!isSubtle() || isDanger())
      }}
      disabled={disabled()} busy={p.busy} accessibilityLabel={accessibleLabel()} accessibilityHint={p.hint}
      tooltip={p.icon?tooltip(p.hint||p.label):undefined} selected={p.selected} expanded={p.expanded} hasPopup={p.hasPopup}
      hitSlop={hitSlop()} onPress={invoke}
      activeStyle={disabled()?undefined:pressScale(!!p.icon)}
      style={{
        ...textAction.layout,maxWidth:'100%',
        minHeight:isCompact() && !p.icon?compactHeight():touchScaled()?metric().minHeight:textTouch()??(p.icon?iconBox():textAction.minHeight),
        minWidth:isCompact() && !p.icon?p.minWidth:touchScaled()?(p.size==='lg'?Math.max(iconBox(),p.minWidth??0):p.minWidth):textTouch(),
        ...(touchScaled() && !isCompact() && {paddingHorizontal:metric().padX,paddingVertical:metric().padY,borderRadius:metric().radius}),
        ...(isCompact() && !p.icon && {paddingHorizontal:8,paddingVertical:2,borderRadius:radius.control}),
        ...(p.icon && {width:textTouch()??iconBox(),paddingHorizontal:0,paddingVertical:0}),
        ...(p.shape==='composer' && {borderRadius:radius.composerInner}),
        ...pressTransition(!!p.icon)
      }}>
      <If when={p.icon} else={<>
        <If when={p.leadingIcon}>{icon=><View class="shrink-0">
          <ActionGlyph hover={hover} selected={!disabled() && (p.selected || p.expanded)} icon={icon()} size={leadingIconSize()} tone={textTone()} busy={p.busy} animate={platform.desktop}/>
        </View>}</If>
        <ActionLabel
          label={p.label}
          busy={p.busy}
          busyLabel={p.busyLabel}
          class={'text-'+textInk()}
          classList={{[textAction.linkHover]:textInk()===textAction.ink.link}}
          textStyle={{minWidth:0,flexShrink:1,fontSize:fontSize(),fontWeight:p.selected?textAction.selectedWeight:textAction.fontWeight,...labelStyle()}}/>
        <If when={p.trailingIcon}>{icon=><View class="shrink-0"><Glyph hovered={hover.active()} selected={!disabled() && (p.selected || p.expanded)} name={icon()} size={textAction.arrowSize} tone={textTone()} animate={platform.desktop}/></View>}</If>
      </>}>{icon=><ActionGlyph hover={hover} selected={!disabled() && (p.selected || p.expanded)} icon={icon()} tone={textTone()} busy={p.busy} animate={platform.desktop}/>}</If>
      <If when={showBar()}><ButtonProgress/></If>
      <If when={p.icon?p.dot:undefined}>{dot=><View testID={p.dotTestID} accessible={false} class={'absolute w-[7px] h-[7px] rounded-full '+toneBgClass(dot())+(p.touch?' top-2 right-2':' top-1 right-1')}/>}</If>
    </Button>
  </If>;
}

/** Props for IconButton. */
export interface IconButtonProps{
  testID?:string;
  icon:SymbolName;
  label:string;
  hint?:string;
  focusable?:boolean;
  haptic?:boolean;
  selected?:boolean;
  expanded?:boolean;
  hasPopup?:boolean;
  disabled?:boolean;
  busy?:boolean;
  danger?:boolean;
  tone?:SemanticTone;
  dot?:SemanticTone;
  badge?:number|string;
  size?:ControlSize;
  iconSize?:number;
  compact?:boolean;
  round?:boolean;
  elevated?:boolean;
  touch?:boolean;
  onPress?:()=>void;
}

/** Icon-only button supporting optional status dot, scalable counter badge, and elevated glass surface. */
export function IconButton(p:IconButtonProps){
  const disabled=computed(()=>!!p.disabled || !!p.busy);
  const hover=glyphHover(()=>!disabled());
  const canAnimate=platform.desktop
    || ((hasGetter(p,'icon') || p.icon==='check') && (hasGetter(p,'tone') || p.tone==='success'));
  const size=()=>p.size??'lg';
  const dim=()=>p.touch && !p.compact?(mobileTouchSize()??44):p.compact?26:controlMetrics[size()].iconSize;
  const glyphSize=()=>p.iconSize??(p.compact?14:size()==='sm'?15:size()==='md'?16:18);
  const hitSlop=()=>{
    if(p.touch && p.compact){
      const target=mobileTouchSize();
      if(!target)return {top:2,bottom:2,left:1,right:1};
      const slop=Math.min(8,Math.max(4,Math.ceil((target-dim())/2)));
      return {top:slop,bottom:slop,left:slop,right:slop};
    }
    if(p.compact || size()==='sm')return {top:2,bottom:2,left:1,right:1};
    return undefined;
  };
  const radiusClass=()=>p.round?'rounded-full':p.compact || size()==='sm'?'rounded-md':size()==='md'?'rounded-lg':'rounded-[10px]';
  const mobileSurface=isMobilePlatform();
  const surfaceClass=()=>{
    if(p.elevated)return mobileSurface?'':'bg-card/90 hover:bg-card active:bg-accent';
    if(p.danger)return 'hover:bg-destructive/12 active:bg-destructive/18 selected:bg-destructive/15';
    return 'hover:bg-muted active:bg-accent selected:bg-accent';
  };
  const glyphTone=():SemanticTone=>p.tone??(p.danger?'danger':(p.selected || p.expanded)?'default':'muted');
  const showBadge=()=>p.badge!==undefined && p.badge!==0 && p.badge!=='';
  return <Button testID={p.testID} focusable={p.focusable} onMouseEnter={hover.onMouseEnter()} onMouseLeave={hover.onMouseLeave()} accessibilityLabel={p.label} accessibilityHint={p.hint} tooltip={tooltip(p.hint??p.label)}
    selected={p.selected} expanded={p.expanded} hasPopup={p.hasPopup} disabled={disabled()} busy={p.busy}
    hitSlop={hitSlop()}
    onPress={()=>{if(disabled())return;if(p.haptic)hapticSelection();p.onPress?.();}}
    class={'items-center justify-center relative '+(p.busy?'':'disabled:opacity-40 ')+radiusClass()+(surfaceClass()?' '+surfaceClass():'')+' '+focusRingClass}
    hoverStyle={p.elevated && !mobileSurface?{boxShadow:softShadow()}:undefined}
    activeStyle={pressScale(true)}
    style={{
      minWidth:dim(),minHeight:dim(),width:p.round?dim():undefined,height:p.round?dim():undefined,
      ...(p.elevated
        ? (mobileSurface
          ? mobileGlassIslandSurface()
          : {...(supportsDesktopBackdropBlur()?{backdropFilter:'blur(8px)'}:{}),boxShadow:softShadow()})
        : {}),
      ...pressTransition(true)
    }}>
    <If when={p.busy} else={<Glyph hovered={hover.active()} selected={!p.disabled && (p.selected || p.expanded)} name={p.icon} size={glyphSize()} tone={glyphTone()} ink={glyphTone()==='primary'?color.accent:undefined} animate={canAnimate}/>}>
      <Spinner size={Math.max(12,glyphSize()-2)} tone={p.danger?'danger':'muted'} ink={!p.danger && p.tone==='primary'?color.accent:undefined}/>
    </If>
    <If when={!showBadge()?p.dot:undefined}>{dot=><View accessible={false} class={'absolute w-[7px] h-[7px] rounded-full '+toneBgClass(dot())+(size()==='lg'?' top-[7px] right-[7px]':' top-1 right-1')}/>}</If>
    <If when={showBadge()}>
      <View class="absolute top-[1px] right-[1px] px-1 items-center justify-center rounded-full bg-action"
        style={{minWidth:space.lg,minHeight:space.lg}}>
        <Text class={`${typeClass.micro} text-action-foreground font-semibold`} style={tabular}>{String(p.badge)}</Text>
      </View>
    </If>
  </Button>;
}

/** Props for PillButton. */
export interface PillButtonProps{
  busy?:boolean;
  label:string;
  icon?:SymbolName;
  elevated?:boolean;
  muted?:boolean;
  touch?:boolean;
  onPress?:()=>void;
}

/** Floating rounded pill button used for scroll-to-bottom and quick status triggers. */
export function PillButton(p:PillButtonProps){
  const hover=hasGetter(p,'icon') || !!p.icon?glyphHover(()=>!!p.icon && !p.busy):noopGlyphHover;
  const minHeight=()=>p.touch?mobileControlMetrics.md.minHeight:32;
  const hitSlop=()=>{
    if(!p.touch)return 4;
    const target=mobileTouchSize()??44;
    const y=Math.max(4,Math.ceil((target-minHeight())/2));
    return {top:y,bottom:y,left:6,right:6};
  };
  const mobileSurface=isMobilePlatform();
  return <Button onMouseEnter={hover.onMouseEnter()} onMouseLeave={hover.onMouseLeave()} busy={p.busy} disabled={p.busy} accessibilityLabel={p.label} onPress={()=>p.onPress?.()} hitSlop={hitSlop()}
    class={`relative flex-row items-center justify-center ${layoutSpace.inlineGap} px-3 py-1 rounded-2xl `+(mobileSurface?'':'bg-card/85 hover:bg-card active:bg-accent ')+focusRingClass}
    hoverStyle={mobileSurface?undefined:{boxShadow:softShadow()}}
    activeStyle={pressScale()}
    style={{
      maxWidth:'100%',
      minHeight:minHeight(),
      ...(mobileSurface
        ? mobileGlassIslandSurface()
        : {...(supportsDesktopBackdropBlur()?{backdropFilter:'blur(8px)'}:{}),boxShadow:softShadow()}),
      ...pressTransition()
    }}>
    <If when={p.icon}>{icon=><View class="shrink-0"><ActionGlyph hover={hover} icon={icon()} tone="default" busy={p.busy} animate={platform.desktop}/></View>}</If>
    <If when={p.busy && !p.icon}><ButtonProgress/></If>
    <Text classList={{'text-muted-foreground':!!p.muted,'text-foreground':!p.muted}}
      style={{...(p.elevated?{...typeScale.caption,fontWeight:600}:typeScale.label),...tabular,minWidth:0,flexShrink:1}}>{p.label}</Text>
  </Button>;
}

/** Props for CompactIconButton. */
export interface CompactIconButtonProps{
  busy?:boolean;
  icon:SymbolName;
  label:string;
  hint?:string;
  tone?:SemanticTone;
  text?:string;
  wide?:boolean;
  onPress?:()=>void;
}

/** Dense inline icon button with optional trailing caption for message toolbars. */
export function CompactIconButton(p:CompactIconButtonProps){
  const hover=glyphHover(()=>!p.busy);
  const canAnimate=platform.desktop
    || ((hasGetter(p,'icon') || p.icon==='check') && (hasGetter(p,'tone') || p.tone==='success'));
  const touch=mobileTouchSize();
  const touchDim=()=>touch?36:undefined;
  const hitSlop=()=>{
    if(!touch)return {top:2,bottom:2,left:1,right:1};
    const dim=touchDim()??36;
    const y=Math.min(6,Math.max(4,Math.ceil((touch-dim)/2)));
    const x=p.text?2:Math.min(6,Math.max(4,Math.ceil((touch-dim)/2)));
    return {top:y,bottom:y,left:x,right:x};
  };
  return <Button onMouseEnter={hover.onMouseEnter()} onMouseLeave={hover.onMouseLeave()} disabled={p.busy} busy={p.busy} accessibilityLabel={p.label} accessibilityHint={p.hint} tooltip={!p.text?tooltip(p.hint ?? p.label):undefined} hitSlop={hitSlop()}
    onPress={()=>p.onPress?.()}
    class={`flex-row items-center justify-center ${layoutSpace.tightGap} ${p.text?'px-2 py-1':'p-1'} rounded-md hover:bg-muted active:bg-accent `+focusRingClass}
    activeStyle={pressScale(true)}
    style={{minHeight:touchDim()??24,minWidth:p.text?undefined:touchDim(),...pressTransition(true)}}>
    <ActionGlyph hover={hover} icon={p.icon} tone={p.tone??'muted'} ink={p.tone==='primary'?color.accent:undefined} busy={p.busy} animate={canAnimate}/>
    <If when={p.text}>{text=><Text
      classList={{
        'text-primary':p.tone==='primary',
        'text-lead-ink':p.tone==='lead',
        'text-success':p.tone==='success',
        'text-warning':p.tone==='warning',
        'text-destructive':p.tone==='danger',
        'text-foreground':p.tone==='default',
        'text-muted-foreground':!p.tone || p.tone==='muted'
      }}
      style={typeScale.caption}>{text()}</Text>}</If>
  </Button>;
}

/** Props for NavItem. */
export interface NavItemProps{
  label:string;
  current:boolean;
  status?:SemanticTone;
  meta?:string;
  highlight?:boolean;
  borderless?:boolean;
  description?:string;
  icon?:SymbolName;
  onPress?:()=>void;
}

/** Sidebar navigation list item with optional leading icon, status dot, and trailing metadata. */
export function NavItem(p:NavItemProps){
  const hasIconProp=hasGetter(p,'icon') || !!p.icon || hasGetter(p,'highlight') || !!p.highlight;
  const hover=hasIconProp?glyphHover(()=>!!p.icon || !!p.highlight):noopGlyphHover;
  return <Button onMouseEnter={hover.onMouseEnter()} onMouseLeave={hover.onMouseLeave()} accessibilityLabel={p.label} accessibilityHint={p.description||p.meta}
    selected={p.current} onPress={()=>p.onPress?.()}
    class={p.borderless
      ? (`flex-row items-center ${layoutSpace.inlineGap} px-2 py-1 rounded-lg bg-transparent hover:bg-muted/80 active:bg-accent `+focusRingClass)
      : (`flex-row items-center ${layoutSpace.inlineGap} px-3 py-1 rounded-lg bg-transparent hover:bg-muted/80 active:bg-accent selected:bg-accent `+focusRingClass)}
    activeStyle={pressScale()}
    style={{minHeight:mobileTouchSize()??34,...pressTransition()}}>
    <If when={p.icon}>{icon=><View class="shrink-0"><Glyph hovered={hover.active()} selected={p.current} name={icon()} tone={p.current || p.highlight?'default':'muted'} animate={platform.desktop}/></View>}</If>
    <If when={p.highlight && !p.icon}><View class="shrink-0"><Glyph hovered={hover.active()} selected={p.current} name="plus" tone="muted" animate={platform.desktop}/></View></If>
    <If when={p.status}>{status=><View accessible={false} class={'w-[7px] h-[7px] shrink-0 rounded-full '+toneBgClass(status())}/>}</If>
    <Text class="flex-1 text-foreground" style={{...typeScale.label,minWidth:0,numberOfLines:1,textOverflow:'ellipsis',fontWeight:p.current || p.highlight?600:500}}>{p.label}</Text>
    <If when={p.meta}>{meta=><Text class="shrink-0 text-muted-foreground" style={{...typeScale.caption,...tabular}}>{meta()}</Text>}</If>
  </Button>;
}

/** Props for InlineAction. */
export interface InlineActionProps{
  id:string;
  label:string;
  accessibilityLabel?:string;
  hint?:string;
  size?:number;
  bold?:boolean;
  tone?:'link'|'quiet';
  expanded?:boolean;
  selected?:boolean;
  onPress?:(origin:ActionOrigin)=>void;
}

/** Baseline-aligned inline interactive chip for in-app references and disclosures. */
export function InlineAction(p:InlineActionProps){
  const origin=actionRef(p.id);
  const isQuiet=()=>p.tone==='quiet';
  const isLink=()=>p.tone==='link';
  const chipStyle=():ViewStyle=>{
    if(isQuiet()){
      return {
        maxWidth:'100%',
        verticalAlign:'baseline',
        borderRadius:radius.sm,
        paddingHorizontal:space.xs,
        marginHorizontal:-space.xs,
        ...pressTransition()
      };
    }
    const bg=p.expanded
      ? (isLink()?color.hit:color.leadAvatar)
      : isLink()
        ? color.tintInfoSubtle
        : color.tintAccentSubtle;
    return {
      maxWidth:'100%',
      verticalAlign:'baseline',
      borderRadius:radius.sm,
      paddingHorizontal:space.xs,
      paddingVertical:0.5,
      backgroundColor:bg,
      ...pressTransition()
    };
  };
  const chipHover=():ViewStyle=>isQuiet()
    ? {backgroundColor:color.tintAccentSubtle}
    : isLink()
      ? {backgroundColor:color.hit}
      : {backgroundColor:color.leadAvatar};

  return <Button class="group focus-visible:outline-1 focus-visible:outline-ring"
    accessibilityLabel={p.accessibilityLabel??p.label} accessibilityHint={p.hint} expanded={p.expanded}
    ref={origin.bind} selected={p.selected}
    style={chipStyle()}
    hoverStyle={chipHover()}
    activeStyle={pressScale()}
    onPress={()=>p.onPress?.(origin)}>
    <Text classList={{
        'text-link group-hover:text-link-hover group-focus-visible:text-link-hover':isLink(),
        'text-lead-ink':!isLink() && !isQuiet() && !!p.expanded,
        'text-foreground group-hover:text-lead-ink group-focus-visible:text-lead-ink':isQuiet() || (!isLink() && !p.expanded)
      }}
      style={{fontSize:p.size??typeScale.body.fontSize,fontWeight:p.bold || p.expanded?600:isLink()?500:400}}>{p.label}</Text>
  </Button>;
}
