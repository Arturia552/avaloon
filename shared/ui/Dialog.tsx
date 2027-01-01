import {
  Animated,batch,cleanup,computed,context,createAnimatedValue,effect,keyboardFrame,lifecycle,linkedSignal,Overlay,PanResponder,platform,reduceMotion,safeArea,
  signal,split,Text,untracked,View,windowSize,
  type AnimatedValue,type CompositeAnimation,type GestureResponderEvent,type JSX,type PanResponderGestureState,type PanResponderInstance,type Signal,type ViewStyle
} from 'nsh';
import {AlertDialog,Dialog,Sheet,type AlertDialogOptions,type AlertDialogResult,type OpenChangeReason,type Placement,type SheetDetent} from 'nsh/base';
import {isAvailable as desktopAvailable,titleBar} from 'nsh/desktop';
import {IconButton} from './Button';
import {chatLayout,chatType,dialogBackdropClass,dialogSurface,elevatedShadow,hapticSelection,isMobilePlatform,layoutSpace,mobileControlMetrics,mobileDrawerBackdropSurface,mobileGlassBackdropSurface,mobileGlassPanelSurface,motion,space,spring,supportsBackdropMask,type MobileGlassSurfaceVariant} from './tokens';

export const DesktopDialogContext=context<boolean>(false);

type Confirmation={options:AlertDialogOptions;resolve:(result:AlertDialogResult)=>void};
const confirmations=signal<Confirmation[]>([]);
let confirmHostMounted=false;

export function confirmAlert(options:AlertDialogOptions):Promise<AlertDialogResult>{
  if(!platform.desktop || !confirmHostMounted || options.presentation==='actionSheet' || !options.actions.length){
    return AlertDialog.show(options);
  }
  return new Promise(resolve=>confirmations.update(items=>[...items,{options,resolve}]));
}

export function confirmAlertOpen(){
  return confirmations().length>0;
}

export function useConfirmQueue(){
  confirmHostMounted=true;
  cleanup(()=>{
    confirmHostMounted=false;
    const pending=untracked(confirmations);
    if(pending.length){
      queueMicrotask(()=>{
        if(!confirmHostMounted)confirmations.set([]);
      });
    }
    for(const item of pending)item.resolve({action:null,value:null});
  });
  function finish(request:Confirmation,result:AlertDialogResult){
    if(untracked(confirmations)[0]!==request)return;
    confirmations.update(items=>items.slice(1));
    request.resolve(result);
  }
  return {current:()=>confirmations().slice(0,1),finish};
}

/** Props for the styled modal dialog container. */
export interface AppDialogProps{
  /** Controls whether the dialog is open. */
  open:boolean;
  /** Fired when native dismissal closes the dialog. */
  onOpenChange:(e:{open:boolean})=>void;
  /** Accessible title announced for the dialog. */
  accessibilityLabel:string;
  accessibilityDescription?:string;
  /** ARIA dialog role (default "dialog"). */
  role?:'dialog'|'alertdialog';
  /** Optional test identifier on the dialog card. */
  testID?:string;
  backdropTestID?:string;
  /** Outer viewport padding around the dialog card in points (default 16). */
  padding?:number;
  /** Vertical alignment of the dialog card within the viewport (default "center"). */
  align?:'center'|'top';
  /** Top offset in points when align is "top" (defaults to padding). */
  topOffset?:number;
  /** Additional layout/surface styles merged onto the dialog card. */
  cardStyle?:ViewStyle;
  /** Whether Escape or Android back closes the dialog natively (default true). */
  closeOnEscape?:boolean;
  /** Whether pressing the backdrop closes the dialog natively (default true). */
  closeOnBackdropPress?:boolean;
  /** Fired on user dismissal attempts even when native close flags are false. */
  onCancel?:()=>void;
  /** Fired once the dialog finishes closing. */
  onClose?:()=>void;
  children:JSX.Element;
}

/** Styled centered modal dialog with spring entrance and declarative dismissal controls. */
export function AppDialog(p:AppDialogProps){
  const isOpen=computed(()=>!!p.open);
  const opacity=createAnimatedValue(1);
  const lift=createAnimatedValue(0);
  const scale=createAnimatedValue(1);
  let animDirty=false;
  let animSeq=0;
  let disposed=false;
  cleanup(()=>{disposed=true;animSeq++;});
  effect(()=>{
    if(!isOpen())return;
    if(reduceMotion()){
      if(animDirty){
        const seq=++animSeq;
        queueMicrotask(()=>{
          if(disposed || seq!==animSeq)return;
          animDirty=false;
          opacity.set(1);lift.set(0);scale.set(1);
        });
      }
      return;
    }
    const seq=++animSeq;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(disposed || seq!==animSeq)return;
      animDirty=true;
      opacity.set(0);lift.set(10);scale.set(0.96);
      anim=Animated.parallel([
        Animated.timing(opacity,{toValue:1,duration:motion.fast,easing:'easeOut'}),
        Animated.spring(lift,{toValue:0,...spring.fluid}),
        Animated.spring(scale,{toValue:1,...spring.fluid})
      ]);
      void anim.start();
    });
    return ()=>{
      if(seq===animSeq)animSeq++;
      anim?.stop();
    };
  });
  const isTop=()=>p.align==='top';
  const pad=()=>p.padding??space.lg;
  const topPad=()=>isTop()?(p.topOffset??pad()):pad();
  return <Dialog role={p.role} open={isOpen()} animation={reduceMotion()?'none':'fade'}
    closeOnEscape={p.closeOnEscape??true} closeOnBackdropPress={p.closeOnBackdropPress??true}
    accessibilityLabel={p.accessibilityLabel} accessibilityDescription={p.accessibilityDescription}
    onOpenChange={p.onOpenChange} onCancel={p.onCancel} onClose={p.onClose}
    android={{statusBarTranslucent:true}}
    backdropClass={dialogBackdropClass} backdropTestID={p.backdropTestID}
    style={{width:'100%',height:'100%',alignItems:'center',justifyContent:isTop()?'flex-start':'center',pointerEvents:'box-none',
      paddingTop:`calc(env(safe-area-inset-top) + ${topPad()}px)`,
      paddingBottom:`calc(env(safe-area-inset-bottom) + ${pad()}px)`,
      paddingLeft:`calc(env(safe-area-inset-left) + ${pad()}px)`,
      paddingRight:`calc(env(safe-area-inset-right) + ${pad()}px)`}}>
    <View testID={p.testID} style={{
      ...dialogSurface(p.cardStyle),
      ...(reduceMotion()?{}:{opacity,transform:[{translateY:lift},{scale}]})
    }}>
      <DesktopDialogContext.Provider value={platform.desktop}>{p.children}</DesktopDialogContext.Provider>
    </View>
  </Dialog>;
}

export type {SheetDetent};

/** Background surface role for AppSheet panels. */
export type AppSheetSurface='sidebar'|'card'|'canvas';
/** Safe-area edge policy for AppSheet and MobileEdgeDrawer frames. */
export type AppSheetSafeArea='all'|'horizontal'|'none';

/** Fixed-reference single-detent height presets for bottom AppSheets. */
export const APP_SHEET_DETENTS:{
  readonly compact:SheetDetent[];
  readonly medium:SheetDetent[];
  readonly tall:SheetDetent[];
}={
  compact:[{fraction:0.62}],
  medium:[{fraction:0.72}],
  tall:[{fraction:0.78}]
};

/** Retains the last non-nullish value through native close animations until clear confirms closure. */
export function createRetainedValue<T>(source:()=>T|null|undefined):{value:()=>T|null;clear:()=>void}{
  const initial=untracked(source);
  let last:T|null=initial!==null && initial!==undefined?initial:null;
  const retained=linkedSignal<T|null>(()=>{
    const next=source();
    if(next!==null && next!==undefined){
      last=next;
      return next;
    }
    if(reduceMotion()){
      last=null;
      return null;
    }
    return last;
  });
  function clear(){
    const cur=untracked(source);
    if(cur===null || cur===undefined){
      last=null;
      retained.set(null);
    }
  }
  return {value:()=>retained(),clear};
}

/** Retains open visibility through native close animations until onClose confirms dismissal. */
export function createRetainedOpen(open:()=>boolean):{visible:()=>boolean;onClose:()=>void}{
  let last=!!untracked(open);
  const retained=linkedSignal<boolean>(()=>{
    if(open()){
      last=true;
      return true;
    }
    if(reduceMotion()){
      last=false;
      return false;
    }
    return last;
  });
  function onClose(){
    if(!untracked(open)){
      last=false;
      retained.set(false);
    }
  }
  return {visible:()=>retained(),onClose};
}

/** Props for edge-anchored modal sheets. */
export type AppSheetProps={
  /** Controls whether the sheet is open. */
  open:boolean;
  /** Fired when the sheet opens or closes. */
  onOpenChange:(e:{open:boolean;reason:OpenChangeReason})=>void;
  /** Accessible title announced for the sheet. */
  accessibilityLabel:string;
  /** Screen edge the sheet slides from (default "left"). */
  side?:Placement;
  /** Expands side sheets to fill the full viewport width. */
  fullScreen?:boolean;
  /** Allows downward swipe dismissal on bottom sheets (default true). */
  closeOnSwipe?:boolean;
  /** Whether Escape or Android back closes the sheet natively (default true). */
  closeOnEscape?:boolean;
  /** Whether pressing the backdrop closes the sheet natively (default true). */
  closeOnBackdropPress?:boolean;
  /** Surface background role. */
  surface?:AppSheetSurface;
  /** Enables frosted glass panel styling for full-screen side sheets. */
  glass?:boolean;
  /** Controls which safe-area edges are padded on the sheet frame; set "none" for edge-to-edge scroll views. */
  safeAreaEdges?:AppSheetSafeArea;
  /** Adds bottom inset for the software keyboard when vertical safe-area padding is active (defaults to false for mobile bottom sheets, true otherwise). */
  avoidKeyboard?:boolean;
  detents?:SheetDetent[];
  detent?:SheetDetent|null;
  defaultDetent?:SheetDetent|null;
  onDetentChange?:(e:{detent:SheetDetent})=>void;
  footer?:JSX.Element;
  footerClass?:string|null;
  footerStyle?:ViewStyle;
  onOpen?:()=>void;
  onClose?:()=>void;
  onCancel?:()=>void;
  grabberAccessibilityLabel?:string;
  popupStyle?:ViewStyle;
  backdropStyle?:ViewStyle;
  children:JSX.Element;
};

function resolveSheetBottomInset(avoidKeyboard:boolean):number|`env(${string})`|`calc(${string})`{
  if(avoidKeyboard){
    const kb=keyboardFrame().height;
    if(kb>0)return Math.max(safeArea().bottom,kb);
  }
  return 'env(safe-area-inset-bottom)';
}

function resolveSheetTopInset():number|`env(${string})`{
  if(desktopAvailable){
    const titleBarHeight=titleBar()?.height??0;
    if(titleBarHeight>0)return titleBarHeight;
  }
  return 'env(safe-area-inset-top)';
}

/** Styled bottom or side sheet with configurable safe-area and keyboard inset handling. */
export function AppSheet(p:AppSheetProps){
  const [footerProps]=split(p,['footer','footerClass','footerStyle']);
  const side=()=>p.side??'left';
  const isBottom=()=>side()==='bottom';
  const bottomBg=()=>p.surface==='sidebar'?'bg-sidebar':p.surface==='canvas'?'bg-background':'bg-card';
  const topRadius=isMobilePlatform()?'rounded-t-[24px]':'rounded-t-[18px]';
  const bottomSafeAreaMode=():AppSheetSafeArea=>p.safeAreaEdges??'all';
  const bottomApplyVertical=()=>bottomSafeAreaMode()==='all';
  const bottomApplyHorizontal=()=>bottomSafeAreaMode()!=='none';
  const bottomAvoidKb=()=>p.avoidKeyboard??!isMobilePlatform();
  const hasDetents=()=>!!p.detents?.length;

  const isGlass=()=>!!p.glass && !!p.fullScreen;
  const sideSafeAreaMode=():AppSheetSafeArea=>p.safeAreaEdges??(isGlass()?'horizontal':'all');
  const sideApplyVertical=()=>sideSafeAreaMode()==='all';
  const sideApplyHorizontal=()=>sideSafeAreaMode()!=='none';
  const sideAvoidKb=()=>p.avoidKeyboard!==false;
  const sideBg=()=>p.surface==='card'?'bg-card':p.surface==='canvas'?'bg-background':'bg-sidebar';
  const glassVariant=():MobileGlassSurfaceVariant=>p.surface==='card' || p.surface==='canvas'?'card':'sidebar';
  const sideClass=()=>isGlass()
    ? 'h-full overflow-hidden'
    : p.fullScreen
      ? 'h-full '+sideBg()
      : side()==='right'
        ? 'h-full '+sideBg()+' rounded-l-[18px] overflow-hidden'
        : 'h-full '+sideBg()+' rounded-r-[18px] overflow-hidden';

  return <If when={isBottom()} else={
    <Sheet side={side()} open={p.open} onOpenChange={p.onOpenChange}
      onOpen={p.onOpen} onClose={p.onClose} onCancel={p.onCancel}
      closeOnEscape={p.closeOnEscape??true} closeOnBackdropPress={p.closeOnBackdropPress??true}
      accessibilityLabel={p.accessibilityLabel}
      backdropClass={isGlass()?undefined:'bg-scrim'}
      backdropStyle={isGlass()
        ? (p.backdropStyle?{...mobileGlassBackdropSurface(),...p.backdropStyle}:mobileGlassBackdropSurface())
        : p.backdropStyle}
      popupClass={sideClass()}
      popupStyle={{
        width:p.fullScreen?'100%':'86%',
        maxWidth:p.fullScreen?undefined:340,
        ...(isGlass()
          ? mobileGlassPanelSurface({variant:glassVariant()})
          : !p.fullScreen?{boxShadow:elevatedShadow()}:{}),
        ...(sideApplyVertical()?{
          paddingTop:resolveSheetTopInset(),
          paddingBottom:resolveSheetBottomInset(sideAvoidKb())
        }:{}),
        ...(sideApplyHorizontal() && (p.fullScreen || side()!=='right')?{paddingLeft:'env(safe-area-inset-left)'}:{}),
        ...(sideApplyHorizontal() && (p.fullScreen || side()!=='left')?{paddingRight:'env(safe-area-inset-right)'}:{}),
        ...p.popupStyle
      }}>
      {p.children}
    </Sheet>
  }>
    <Sheet side="bottom" open={p.open} onOpenChange={p.onOpenChange}
      onOpen={p.onOpen} onClose={p.onClose} onCancel={p.onCancel}
      detents={p.detents} detent={p.detent} defaultDetent={p.defaultDetent}
      onDetentChange={p.onDetentChange}
      closeOnEscape={p.closeOnEscape??true} closeOnBackdropPress={p.closeOnBackdropPress??true}
      closeOnSwipe={p.closeOnSwipe??true}
      grabber grabberClass="w-full h-6 items-center justify-center"
      grabberContent={<View accessible={false} class="w-9 h-1 rounded-full bg-muted-foreground/35"/>}
      grabberAccessibilityLabel={p.grabberAccessibilityLabel??'下滑关闭'}
      {...footerProps}
      accessibilityLabel={p.accessibilityLabel} backdropClass="bg-scrim"
      backdropStyle={p.backdropStyle}
      popupClass={'w-full '+bottomBg()+' '+topRadius+' overflow-hidden'}
      popupStyle={{
        ...(hasDetents()?{}:{maxHeight:'86%'}),
        flexDirection:'column',
        boxShadow:elevatedShadow(),
        ...(bottomApplyVertical()?{paddingBottom:resolveSheetBottomInset(bottomAvoidKb())}:{}),
        ...(bottomApplyHorizontal()?{paddingLeft:'env(safe-area-inset-left)',paddingRight:'env(safe-area-inset-right)'}:{}),
        ...p.popupStyle
      }}>
      {p.children}
    </Sheet>
  </If>;
}

/** Props for the unified bottom AppSheet header bar. */
export interface AppSheetHeaderProps{
  /** Visible title rendered with heading semantics. */
  title:string;
  /** Optional element rendered immediately before the title (e.g. a semantic StatusDot). */
  titleLeading?:JSX.Element;
  /** Optional leading auxiliary action rendered on the start side. */
  leading?:JSX.Element;
  /** Optional trailing auxiliary action rendered on the end side (before close on desktop). */
  trailing?:JSX.Element;
  /** Accessible label for the close icon button (default "关闭"). */
  closeLabel?:string;
  /** Close handler invoked by the close icon button. */
  onClose?:()=>void;
  /** Whether to show the lightweight close icon button (defaults to platform.desktop). */
  showClose?:boolean;
  closeDisabled?:boolean;
}

/** Bottom sheet headers center the title on mobile and align it to the start on desktop. */
export function AppSheetHeader(p:AppSheetHeaderProps){
  const showClose=()=>p.showClose??platform.desktop;

  if(platform.desktop){
    const renderLeading=()=>{
      const node=p.leading;
      return node?<View style={{flexShrink:0}}>{node}</View>:undefined;
    };
    const renderTitleLeading=()=>{
      const node=p.titleLeading;
      return node?<View style={{flexShrink:0}}>{node}</View>:undefined;
    };
    const renderActions=()=>{
      const trailing=p.trailing;
      const close=showClose();
      if(!trailing && !close)return undefined;
      return <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
        {trailing}
        <If when={close}>
          <IconButton size="sm" touch={false} icon="close" label={p.closeLabel??'关闭'} disabled={p.closeDisabled} onPress={p.onClose}/>
        </If>
      </View>;
    };
    return <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap} px-4 pt-1 pb-2`}
      style={{flexShrink:0,minHeight:chatLayout.inspectorHeader}}>
      <View class={`flex-1 flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
        {renderLeading()}
        {renderTitleLeading()}
        <Text role="header" accessibilityLevel={2} class="text-foreground"
          style={{...chatType.title,minWidth:0,flexShrink:1}}>
          {p.title}
        </Text>
      </View>
      {renderActions()}
    </View>;
  }

  const renderMobile=()=>{
    const leading=p.leading;
    const trailing=p.trailing;
    const titleLeading=p.titleLeading;
    const close=showClose();
    const hasActions=!!leading || !!trailing || close;
    const title=<View class={`flex-row items-center justify-center ${layoutSpace.inlineGap}`}
      style={{minWidth:0,flexShrink:1,...(hasActions?{paddingHorizontal:space.sm}:{})}}>
      {titleLeading?<View style={{flexShrink:0}}>{titleLeading}</View>:undefined}
      <Text role="header" accessibilityLevel={2} class="text-foreground text-center"
        style={{...chatType.title,minWidth:0,flexShrink:1}}>
        {p.title}
      </Text>
    </View>;
    if(!hasActions){
      return <View class="flex-row items-center justify-center px-4 pt-1 pb-2"
        style={{flexShrink:0,minHeight:chatLayout.inspectorHeader}}>
        {title}
      </View>;
    }
    const sideStyle={flexBasis:0,flexGrow:1,flexShrink:0,minWidth:mobileControlMetrics.md.iconSize};
    return <View class="flex-row items-center px-4 pt-1 pb-2"
      style={{flexShrink:0,minHeight:chatLayout.toolbar}}>
      <View class="flex-row items-center justify-start gap-1" style={sideStyle}>
        {leading}
      </View>
      {title}
      <View class="flex-row items-center justify-end gap-1" style={sideStyle}>
        {trailing}
        <If when={close}>
          <IconButton size="md" round touch icon="close" label={p.closeLabel??'关闭'} disabled={p.closeDisabled} onPress={p.onClose}/>
        </If>
      </View>
    </View>;
  };
  return <View style={{flexShrink:0}}>{renderMobile()}</View>;
}

/** Props for the receded background stage depth wrapper on mobile. */
export type MobileStageDepthProps={
  receded?:()=>boolean;
  drawerProgress?:()=>number;
  depth?:AnimatedValue;
  active?:()=>boolean;
  covered?:()=>boolean;
  children:JSX.Element;
};

/** Scales down the underlying mobile stage when an edge drawer is open or dragged. */
export function MobileStageDepth(p:MobileStageDepthProps){
  const receded=computed(()=>!!p.receded?.());
  const inBackground=computed(()=>lifecycle()==='background');
  const externalDepth=p.depth;
  const initialDepth=untracked(()=>receded() && !reduceMotion() && !inBackground());
  const stageDepth=externalDepth??createAnimatedValue(initialDepth?1:0);
  const stageScale=stageDepth.interpolate({inputRange:[0,1],outputRange:[1,0.97],extrapolate:'clamp'});
  if(!externalDepth){
    let depthActive=initialDepth;
    let depthDirty=initialDepth;
    let depthSeq=0;
    let disposed=false;
    cleanup(()=>{disposed=true;depthSeq++;});
    effect(()=>{
      const isReceded=receded();
      const reduced=reduceMotion();
      const bg=inBackground();
      if(reduced){
        depthActive=false;
        if(depthDirty){
          const seq=++depthSeq;
          queueMicrotask(()=>{
            if(disposed || seq!==depthSeq)return;
            depthDirty=false;
            stageDepth.set(0);
          });
        }
        return;
      }
      if(bg){
        depthActive=isReceded;
        const target=isReceded?1:0;
        if(depthDirty || target!==0){
          const seq=++depthSeq;
          queueMicrotask(()=>{
            if(disposed || seq!==depthSeq)return;
            depthDirty=target!==0;
            stageDepth.set(target);
          });
        }
        return;
      }
      if(!isReceded && !depthActive){
        if(depthDirty){
          const seq=++depthSeq;
          queueMicrotask(()=>{
            if(disposed || seq!==depthSeq)return;
            depthDirty=false;
            stageDepth.set(0);
          });
        }
        return;
      }
      if(isReceded){
        depthActive=true;
      }
      const seq=++depthSeq;
      let anim:CompositeAnimation|null=null;
      let cancelled=false;
      queueMicrotask(()=>{
        if(disposed || cancelled || seq!==depthSeq)return;
        depthDirty=true;
        anim=Animated.spring(stageDepth,{toValue:isReceded?1:0,...spring.fluid});
        void anim.start(res=>{
          if(!cancelled && !isReceded && res.finished){
            depthActive=false;
            depthDirty=false;
          }
        });
      });
      return ()=>{
        cancelled=true;
        if(seq===depthSeq)depthSeq++;
        anim?.stop();
      };
    });
  }
  const isCovered=()=>p.covered?!!p.covered():receded();
  return <View testID="mobile-stage-depth-wrapper" class="flex-1"
    importantForAccessibility={isCovered()?'no-hide-descendants':'auto'}
    accessibilityElementsHidden={isCovered()}
    style={{
      minWidth:0,
      minHeight:0,
      flexDirection:'column',
      overflow:'hidden',
      ...(reduceMotion()?{}:{transform:[{scale:stageScale}]})
    }}>
    {p.children}
  </View>;
}

const MOBILE_DRAWER_OPEN_DISTANCE_RATIO=0.28;
const MOBILE_DRAWER_CLOSE_DISTANCE_RATIO=0.25;
const MOBILE_DRAWER_VELOCITY_THRESHOLD=450;
const MOBILE_DRAWER_MIN_PAN_DX=8;
const MOBILE_DRAWER_AXIS_RATIO=1.25;
const MOBILE_DRAWER_DEFAULT_EDGE_OPEN_WIDTH=32;
const MOBILE_DRAWER_DEFAULT_EDGE_CLOSE_WIDTH=36;
const MOBILE_DRAWER_MAX_SPRING_VELOCITY=12;
const MOBILE_DRAWER_STEP_BACK_MAX_SHIFT=44;
const MOBILE_DRAWER_STEP_BACK_DAMPING=0.22;

const MOBILE_DRAWER_BLUR_STEP=0.5;
const MOBILE_DRAWER_STAGE_BLUR_MAX=40;
const MOBILE_DRAWER_CONTENT_BLUR_MAX=10;
const MOBILE_DRAWER_CONTENT_BLUR_CLEAR_PROGRESS=0.75;

export function drawerEaseOut(progress:number):number{
  const p=clampUnit(progress);
  return 1-(1-p)*(1-p);
}

export function drawerBlur(radius:number):string{
  if(!Number.isFinite(radius) || radius<=0)return 'none';
  const stepped=Math.round(radius/MOBILE_DRAWER_BLUR_STEP)*MOBILE_DRAWER_BLUR_STEP;
  return !Number.isFinite(stepped) || stepped<MOBILE_DRAWER_BLUR_STEP?'none':`blur(${stepped}px)`;
}

export function drawerStageBlur(progress:number):string{
  return drawerBlur(MOBILE_DRAWER_STAGE_BLUR_MAX*drawerEaseOut(progress));
}

export function drawerContentBlur(progress:number,reduced=false):string{
  if(reduced || !Number.isFinite(progress))return 'none';
  const p=clampUnit(progress);
  if(p>=MOBILE_DRAWER_CONTENT_BLUR_CLEAR_PROGRESS)return 'none';
  return drawerBlur(MOBILE_DRAWER_CONTENT_BLUR_MAX*(1-p/MOBILE_DRAWER_CONTENT_BLUR_CLEAR_PROGRESS));
}

export function drawerBackdropOpacity(progress:number):number{
  const eased=drawerEaseOut(progress);
  if(eased<=0)return 0;
  if(eased>=0.995)return 1;
  return Math.round(eased*100)/100;
}

export type MobileDrawerSide='left'|'right';

export const DRAWER_PROGRESSIVE_BLUR_RADII=[8,20,40] as const;

const DRAWER_PROGRESSIVE_BLUR_FEATHER=40;
const DRAWER_PROGRESSIVE_BLUR_REACH=[170,155,140] as const;
const DRAWER_BACKDROP_MASK_REACH=160;
const DRAWER_BACKDROP_MASK_FEATHER=45;
const DRAWER_CURTAIN_SAMPLES=4;

export function drawerQuantizeProgress(progress:number):number{
  if(!Number.isFinite(progress) || progress<=0.005)return 0;
  if(progress>=0.995)return 1;
  return Math.round(progress*100)/100;
}

function drawerDirectionAngle(side:MobileDrawerSide):'90deg'|'270deg'{
  return side==='left'?'90deg':'270deg';
}

function smoothstep(t:number):number{
  const c=clampUnit(t);
  return c*c*(3-2*c);
}

function formatStopValue(value:number,decimals:number):string{
  const factor=10**decimals;
  const rounded=Math.round(value*factor)/factor;
  return Object.is(rounded,-0)?'0':String(rounded);
}

// Alpha-only CSS mask stops; RGB channels are ignored by NSH maskImage.
function drawerCurtainMask(side:MobileDrawerSide,solidEnd:number,fadeEnd:number):string|null{
  if(!Number.isFinite(solidEnd) || !Number.isFinite(fadeEnd) || fadeEnd<=0)return null;
  const angle=drawerDirectionAngle(side);
  if(solidEnd>=100){
    return `linear-gradient(${angle}, rgba(0, 0, 0, 1) 0%, rgba(0, 0, 0, 1) 100%)`;
  }
  const span=fadeEnd-solidEnd;
  if(span<=0){
    const edge=formatStopValue(Math.max(0,Math.min(100,fadeEnd)),2);
    return `linear-gradient(${angle}, rgba(0, 0, 0, 1) 0%, rgba(0, 0, 0, 1) ${edge}%, rgba(0, 0, 0, 0) ${edge}%, rgba(0, 0, 0, 0) 100%)`;
  }
  const visStart=Math.max(0,solidEnd);
  const visEnd=Math.min(100,fadeEnd);
  const stops:string[]=[];
  if(visStart>0){
    stops.push('rgba(0, 0, 0, 1) 0%');
  }
  for(let i=0;i<=DRAWER_CURTAIN_SAMPLES;i++){
    const pos=visStart+(visEnd-visStart)*(i/DRAWER_CURTAIN_SAMPLES);
    const alpha=smoothstep((fadeEnd-pos)/span);
    stops.push(`rgba(0, 0, 0, ${formatStopValue(alpha,3)}) ${formatStopValue(pos,2)}%`);
  }
  if(visEnd<100){
    stops.push('rgba(0, 0, 0, 0) 100%');
  }
  return `linear-gradient(${angle}, ${stops.join(', ')})`;
}

export function drawerProgressiveBlurMask(side:MobileDrawerSide,layerIndex:number,progress:number):string|null{
  if(!Number.isInteger(layerIndex) || layerIndex<0 || layerIndex>=DRAWER_PROGRESSIVE_BLUR_RADII.length)return null;
  const q=drawerQuantizeProgress(progress);
  if(q===0)return null;
  if(q===1){
    if(layerIndex!==DRAWER_PROGRESSIVE_BLUR_RADII.length-1)return null;
    const angle=drawerDirectionAngle(side);
    return `linear-gradient(${angle}, rgba(0, 0, 0, 1) 0%, rgba(0, 0, 0, 1) 100%)`;
  }
  const fadeEnd=DRAWER_PROGRESSIVE_BLUR_REACH[layerIndex]*q;
  const solidEnd=fadeEnd-DRAWER_PROGRESSIVE_BLUR_FEATHER;
  return drawerCurtainMask(side,solidEnd,fadeEnd);
}

export function drawerBackdropMask(side:MobileDrawerSide,progress:number):string|undefined{
  const q=drawerQuantizeProgress(progress);
  if(q===0 || q===1)return undefined;
  const fadeEnd=DRAWER_BACKDROP_MASK_REACH*q;
  const solidEnd=fadeEnd-DRAWER_BACKDROP_MASK_FEATHER;
  return drawerCurtainMask(side,solidEnd,fadeEnd)??undefined;
}

export type MobileEdgeDrawerDriver={
  beginExternalOpen:(dx:number)=>void;
  moveExternalOpen:(dx:number)=>void;
  endExternalOpen:(dx:number,vx:number,cancelled:boolean)=>void;
};

export type MobileStageDepthController={
  readonly depth:AnimatedValue;
  readonly active:()=>boolean;
  readonly covered:()=>boolean;
  readonly dragging:()=>boolean;
  isAnyOpen:()=>boolean;
  registerOpen:(owner:string,open:boolean)=>void;
  markMounted:(owner:string,mounted:boolean)=>void;
  beginGesture:(owner:string,progress:number)=>void;
  updateGesture:(owner:string,progress:number)=>void;
  endGesture:(owner:string)=>void;
  createSettleAnimation:(owner:string,targetOpen:boolean,velocity:number)=>CompositeAnimation|null;
  markSettled:(owner:string,mounted:boolean)=>void;
  syncReducedMotion:()=>void;
  attachDrawer:(owner:string,driver:MobileEdgeDrawerDriver)=>void;
  detachDrawer:(owner:string,driver:MobileEdgeDrawerDriver)=>void;
  getDrawer:(owner:string)=>MobileEdgeDrawerDriver|undefined;
};

function setOwnerFlag(sig:Signal<Record<string,true>>,owner:string,value:boolean){
  const cur=untracked(sig);
  if(value){
    if(cur[owner])return;
    sig.set({...cur,[owner]:true});
  }else{
    if(!cur[owner])return;
    const next={...cur};
    delete next[owner];
    sig.set(next);
  }
}

function hasAnyOwner(record:Record<string,true>):boolean{
  for(const _ in record)return true;
  return false;
}

export function createMobileStageDepth():MobileStageDepthController{
  const depth=createAnimatedValue(0);
  const openOwners=signal<Record<string,true>>({});
  const mountedOwners=signal<Record<string,true>>({});
  const draggingOwner=signal<string|null>(null);
  const drivers=new Map<string,MobileEdgeDrawerDriver>();

  const covered=computed(()=>hasAnyOwner(openOwners()));
  const dragging=computed(()=>draggingOwner()!==null);
  const active=computed(()=>hasAnyOwner(mountedOwners()) || draggingOwner()!==null);

  return {
    depth,
    active,
    covered,
    dragging,
    isAnyOpen:()=>hasAnyOwner(untracked(openOwners)),
    registerOpen(owner:string,open:boolean){
      setOwnerFlag(openOwners,owner,open);
      if(open)setOwnerFlag(mountedOwners,owner,true);
    },
    markMounted(owner:string,mounted:boolean){
      setOwnerFlag(mountedOwners,owner,mounted);
    },
    beginGesture(owner:string,progress:number){
      draggingOwner.set(owner);
      setOwnerFlag(mountedOwners,owner,true);
      depth.set(reduceMotion()?0:Math.max(0,Math.min(1,progress)));
    },
    updateGesture(owner:string,progress:number){
      if(untracked(draggingOwner)!==owner)return;
      if(!reduceMotion())depth.set(Math.max(0,Math.min(1,progress)));
    },
    endGesture(owner:string){
      if(untracked(draggingOwner)===owner)draggingOwner.set(null);
    },
    createSettleAnimation(owner:string,targetOpen:boolean,velocity:number){
      if(reduceMotion()){
        depth.set(0);
        return null;
      }
      if(!targetOpen){
        const othersOpen=Object.keys(untracked(openOwners)).some(k=>k!==owner);
        const otherDrag=untracked(draggingOwner);
        if(othersOpen || (otherDrag!==null && otherDrag!==owner))return null;
      }
      return Animated.spring(depth,{toValue:targetOpen?1:0,velocity,...spring.fluid});
    },
    markSettled(owner:string,mounted:boolean){
      setOwnerFlag(mountedOwners,owner,mounted);
      if(!mounted && !hasAnyOwner(untracked(openOwners)) && !hasAnyOwner(untracked(mountedOwners)) && untracked(draggingOwner)===null){
        depth.set(0);
      }
    },
    syncReducedMotion(){
      if(reduceMotion())depth.set(0);
    },
    attachDrawer(owner:string,driver:MobileEdgeDrawerDriver){
      drivers.set(owner,driver);
    },
    detachDrawer(owner:string,driver:MobileEdgeDrawerDriver){
      if(drivers.get(owner)===driver)drivers.delete(owner);
    },
    getDrawer(owner:string){
      return drivers.get(owner);
    }
  };
}

function clampUnit(value:number):number{
  if(!Number.isFinite(value))return 0;
  return Math.max(0,Math.min(1,value));
}

function clampSpringVelocity(value:number):number{
  if(!Number.isFinite(value))return 0;
  return Math.max(-MOBILE_DRAWER_MAX_SPRING_VELOCITY,Math.min(MOBILE_DRAWER_MAX_SPRING_VELOCITY,value));
}

function resolveTouchStartX(e:GestureResponderEvent,gs:PanResponderGestureState):number{
  if(Number.isFinite(gs.x0) && (gs.x0!==0 || gs.y0!==0))return gs.x0;
  if(Number.isFinite(e.pageX) && Number.isFinite(gs.dx))return e.pageX-gs.dx;
  return Number.isFinite(gs.x0)?gs.x0:0;
}

function resolveTouchX(e:GestureResponderEvent,gs:PanResponderGestureState,startX:number,fallback:number):number{
  if(Number.isFinite(e.pageX))return e.pageX;
  const changed=e.changedTouches?.[0];
  if(changed && Number.isFinite(changed.pageX))return changed.pageX;
  if(Number.isFinite(gs.moveX) && (gs.moveX!==0 || gs.moveY!==0))return gs.moveX;
  if(Number.isFinite(gs.dx) && gs.dx!==0)return startX+gs.dx;
  return fallback;
}

function isHorizontalDominant(gs:PanResponderGestureState):boolean{
  const absDx=Math.abs(gs.dx);
  const absDy=Math.abs(gs.dy);
  return absDx>=MOBILE_DRAWER_MIN_PAN_DX && absDx>absDy*MOBILE_DRAWER_AXIS_RATIO;
}

export type MobileEdgeOpenResponderOptions={
  side:'left'|'right';
  enabled:()=>boolean;
  stageDepth:MobileStageDepthController;
  ownerId?:string;
  edgeWidth?:number;
};

export function createMobileEdgeOpenResponder(options:MobileEdgeOpenResponderOptions):PanResponderInstance{
  const owner=options.ownerId??options.side;
  let active=false;
  let startX=0;
  let lastX=0;

  return PanResponder.create({
    onStartShouldSetPanResponder:()=>false,
    onStartShouldSetPanResponderCapture:()=>false,
    onMoveShouldSetPanResponder:()=>false,
    onMoveShouldSetPanResponderCapture:(e,gs)=>{
      if(active || !options.enabled())return false;
      if(options.stageDepth.isAnyOpen() || options.stageDepth.dragging())return false;
      if(gs.numberActiveTouches>1)return false;
      if(!isHorizontalDominant(gs))return false;
      if(options.side==='left' && gs.dx<=0)return false;
      if(options.side==='right' && gs.dx>=0)return false;

      const x0=resolveTouchStartX(e,gs);
      const insets=safeArea();
      const baseEdge=options.edgeWidth??MOBILE_DRAWER_DEFAULT_EDGE_OPEN_WIDTH;
      if(options.side==='left'){
        if(x0>baseEdge+insets.left)return false;
      }else{
        const surfaceW=windowSize().width;
        if(surfaceW<=0 || x0<surfaceW-(baseEdge+insets.right))return false;
      }
      if(!options.stageDepth.getDrawer(owner))return false;
      startX=x0;
      lastX=resolveTouchX(e,gs,x0,x0+gs.dx);
      return true;
    },
    onShouldBlockNativeResponder:()=>true,
    onPanResponderTerminationRequest:()=>false,
    onPanResponderGrant:(e,gs)=>{
      const driver=options.stageDepth.getDrawer(owner);
      if(!driver)return;
      active=true;
      const curX=resolveTouchX(e,gs,startX,lastX);
      lastX=curX;
      driver.beginExternalOpen(curX-startX);
    },
    onPanResponderMove:(e,gs)=>{
      if(!active)return;
      const curX=resolveTouchX(e,gs,startX,lastX);
      lastX=curX;
      options.stageDepth.getDrawer(owner)?.moveExternalOpen(curX-startX);
    },
    onPanResponderRelease:(e,gs)=>{
      if(!active)return;
      active=false;
      const curX=resolveTouchX(e,gs,startX,lastX);
      lastX=curX;
      const vx=Number.isFinite(gs.vx)?gs.vx:0;
      options.stageDepth.getDrawer(owner)?.endExternalOpen(curX-startX,vx,false);
    },
    onPanResponderTerminate:(e,gs)=>{
      if(!active)return;
      active=false;
      const curX=resolveTouchX(e,gs,startX,lastX);
      lastX=curX;
      options.stageDepth.getDrawer(owner)?.endExternalOpen(curX-startX,0,true);
    }
  });
}

/** Props for the interactive swipe-enabled mobile edge drawer. */
export type MobileEdgeDrawerProps={
  side:'left'|'right';
  progress?:Signal<number>;
  open:boolean;
  onOpenChange:(e:{open:boolean;reason:OpenChangeReason})=>void;
  accessibilityLabel:string;
  safeAreaEdges?:AppSheetSafeArea;
  stageDepth?:MobileStageDepthController;
  ownerId?:string;
  testID?:string;
  panelTestID?:string;
  backdropTestID?:string;
  closeOnEscape?:boolean;
  closeOnBackdropPress?:boolean;
  escapeBlocked?:()=>boolean;
  closeEdgeOnly?:boolean;
  closeEdgeWidth?:number;
  canStepBack?:()=>boolean;
  onStepBack?:()=>void;
  popupStyle?:ViewStyle;
  backdropStyle?:ViewStyle;
  children:JSX.Element;
};

/** Interactive full-height mobile edge drawer driven by UI-thread Animated.spring physics. */
export function MobileEdgeDrawer(p:MobileEdgeDrawerProps){
  const isOpen=computed(()=>!!p.open);
  const owner=p.ownerId??p.side;
  const initialOpen=untracked(isOpen);
  let gestureMode:'open'|'close'|'stepBack'|null=null;
  let lastMounted=initialOpen;
  let panelReady=initialOpen;
  const mounted=linkedSignal<boolean>(()=>{
    const open=isOpen();
    if(open){
      lastMounted=true;
      return true;
    }
    if(reduceMotion() && gestureMode===null){
      lastMounted=false;
      return false;
    }
    return lastMounted;
  });
  function setMounted(next:boolean){
    lastMounted=next;
    if(untracked(mounted)!==next)mounted.set(next);
  }
  const resolveWidth=(w:number)=>w>0?w:390;
  const width=linkedSignal(()=>resolveWidth(windowSize().width));
  const initialProgress=initialOpen?1:0;
  let currentProgress=initialProgress;
  let disposed=false;
  const initialWidth=untracked(width);
  const progressAnim=createAnimatedValue(initialProgress);
  const widthAnim=createAnimatedValue(initialWidth);
  let lastWidthAnim=initialWidth;
  effect(()=>{
    const nextWidth=width();
    if(nextWidth===lastWidthAnim)return;
    lastWidthAnim=nextWidth;
    let active=true;
    queueMicrotask(()=>{
      if(active && !disposed)widthAnim.set(nextWidth);
    });
    return ()=>{active=false;};
  });
  const direction=p.side==='left'?-1:1;
  const panelTranslateX=progressAnim.interpolate({
    inputRange:[0,1],
    outputRange:[direction,0],
    extrapolate:'clamp'
  }).mul(widthAnim);
  const backdropOpacityAnim=progressAnim.interpolate({
    inputRange:[0,0.25,0.5,0.75,1],
    outputRange:[0,0.44,0.75,0.94,1],
    extrapolate:'clamp'
  });
  const staticBlurMask=supportsBackdropMask()?(drawerProgressiveBlurMask(p.side,2,1)??undefined):undefined;
  const stepBackShift=createAnimatedValue(0);
  const panelTransformX=p.side==='right'?panelTranslateX.add(stepBackShift):panelTranslateX;

  let animSeq=0;
  let drawerAnim:CompositeAnimation|null=null;
  let depthAnim:CompositeAnimation|null=null;
  let stepBackAnim:CompositeAnimation|null=null;
  let pendingOpenFrame:number|null=null;
  let pendingOpenTarget:{seq:number;velocity:number}|null=null;
  let gestureStartProgress=0;
  let lastOpen=initialOpen;
  let handledOpenSync:boolean|null=null;
  let syncSeq=0;

  if(p.progress && untracked(p.progress)!==initialProgress){
    queueMicrotask(()=>{
      if(!disposed && currentProgress===initialProgress)syncProgress(initialProgress);
    });
  }
  if(initialOpen){
    queueMicrotask(()=>{
      if(!disposed && lastOpen && gestureMode===null){
        if(p.stageDepth)p.stageDepth.depth.set(reduceMotion()?0:1);
        p.stageDepth?.registerOpen(owner,true);
        p.stageDepth?.markMounted(owner,true);
      }
    });
  }

  function cancelPendingOpen(){
    if(pendingOpenFrame!==null){
      cancelAnimationFrame(pendingOpenFrame);
      pendingOpenFrame=null;
    }
    pendingOpenTarget=null;
  }

  function stopActiveAnim(){
    cancelPendingOpen();
    drawerAnim?.stop();
    drawerAnim=null;
    depthAnim?.stop();
    depthAnim=null;
  }

  function stopStepBackAnim(){
    if(stepBackAnim){
      stepBackAnim.stop();
      stepBackAnim=null;
    }
  }

  function resetStepBackShift(){
    if(reduceMotion()){
      stepBackShift.set(0);
      return;
    }
    stopStepBackAnim();
    const anim=Animated.spring(stepBackShift,{toValue:0,...spring.fluid});
    stepBackAnim=anim;
    void anim.start(()=>{if(stepBackAnim===anim)stepBackAnim=null;});
  }

  function gestureProgressFromDx(dx:number):number{
    return clampUnit(gestureStartProgress-direction*dx/untracked(width));
  }

  function dampedStepBackShift(dx:number):number{
    if(dx<=0)return 0;
    return Math.min(MOBILE_DRAWER_STEP_BACK_MAX_SHIFT,dx*MOBILE_DRAWER_STEP_BACK_DAMPING);
  }

  function syncProgress(value:number){
    currentProgress=value;
    if(p.progress && untracked(p.progress)!==value)p.progress.set(value);
  }

  function runDrawerSpring(seq:number,open:boolean,velocity:number,onRest?:()=>void){
    const target=open?1:0;
    currentProgress=target;
    const anim=Animated.spring(progressAnim,{toValue:target,velocity,...spring.fluid});
    drawerAnim=anim;
    depthAnim=p.stageDepth?.createSettleAnimation(owner,open,velocity)??null;
    void depthAnim?.start();
    void anim.start(res=>{
      if(drawerAnim===anim)drawerAnim=null;
      if(!res.finished || seq!==animSeq || gestureMode!==null)return;
      if(open?!untracked(isOpen):untracked(isOpen))return;
      if(onRest){
        onRest();
      }else{
        syncProgress(target);
      }
    });
  }

  function startOpenSpring(seq:number,velocity:number){
    if(seq!==animSeq || !untracked(isOpen) || gestureMode!==null || !untracked(mounted))return;
    if(reduceMotion()){
      syncProgress(1);
      progressAnim.set(1);
      p.stageDepth?.markSettled(owner,true);
      if(p.stageDepth)p.stageDepth.depth.set(0);
      return;
    }
    runDrawerSpring(seq,true,velocity);
  }

  function scheduleColdOpenSpring(seq:number,velocity:number){
    pendingOpenTarget={seq,velocity};
    pendingOpenFrame=requestAnimationFrame(()=>{
      pendingOpenFrame=null;
      if(!pendingOpenTarget || pendingOpenTarget.seq!==seq)return;
      if(seq!==animSeq || !untracked(isOpen) || gestureMode!==null || !untracked(mounted)){
        pendingOpenTarget=null;
        return;
      }
      // Fallback if onLayout has not fired before the first frame.
      pendingOpenFrame=requestAnimationFrame(()=>{
        pendingOpenFrame=null;
        const target=pendingOpenTarget;
        pendingOpenTarget=null;
        if(!target || target.seq!==seq)return;
        startOpenSpring(target.seq,target.velocity);
      });
    });
  }

  function animateTo(targetOpen:boolean,velocityPxPerSec:number){
    const wasPendingColdOpen=pendingOpenTarget!==null || pendingOpenFrame!==null;
    stopActiveAnim();
    const seq=++animSeq;
    const reduced=reduceMotion();
    const w=untracked(width);
    const signedVel=p.side==='left'?velocityPxPerSec/w:-velocityPxPerSec/w;
    const clampedVel=clampSpringVelocity(signedVel);

    if(reduced){
      const target=targetOpen?1:0;
      panelReady=targetOpen;
      batch(()=>{
        syncProgress(target);
        setMounted(targetOpen);
      });
      progressAnim.set(target);
      p.stageDepth?.markSettled(owner,targetOpen);
      if(p.stageDepth)p.stageDepth.depth.set(0);
      return;
    }

    if(targetOpen){
      const wasMounted=panelReady;
      panelReady=true;
      if(!wasMounted){
        currentProgress=0;
        progressAnim.set(0);
      }
      setMounted(true);
      p.stageDepth?.markMounted(owner,true);
      if(!wasMounted){
        scheduleColdOpenSpring(seq,clampedVel);
        return;
      }
      startOpenSpring(seq,clampedVel);
      return;
    }

    if(!panelReady || wasPendingColdOpen){
      panelReady=false;
      batch(()=>{
        syncProgress(0);
        setMounted(false);
      });
      progressAnim.set(0);
      p.stageDepth?.markSettled(owner,false);
      return;
    }

    runDrawerSpring(seq,false,clampedVel,()=>{
      panelReady=false;
      batch(()=>{
        syncProgress(0);
        setMounted(false);
      });
      p.stageDepth?.markSettled(owner,false);
    });
  }

  function finishGesture(targetOpen:boolean,velocityPxPerSec:number){
    const wasOpen=untracked(isOpen);
    const changed=targetOpen!==wasOpen;
    if(changed){
      hapticSelection();
      handledOpenSync=targetOpen;
      p.onOpenChange({open:targetOpen,reason:'swipe'});
    }
    const actualOpen=untracked(isOpen);
    handledOpenSync=null;
    lastOpen=actualOpen;
    syncSeq++;
    p.stageDepth?.endGesture(owner);
    p.stageDepth?.registerOpen(owner,actualOpen);
    animateTo(actualOpen,velocityPxPerSec);
  }

  const externalDriver:MobileEdgeDrawerDriver={
    beginExternalOpen(dx:number){
      if(untracked(isOpen) || gestureMode!==null)return;
      gestureMode='open';
      syncSeq++;
      stopActiveAnim();
      stopStepBackAnim();
      stepBackShift.set(0);
      animSeq++;
      gestureStartProgress=currentProgress;
      const nextProgress=gestureProgressFromDx(dx);
      if(reduceMotion()){
        p.stageDepth?.beginGesture(owner,0);
        return;
      }
      currentProgress=nextProgress;
      progressAnim.set(nextProgress);
      panelReady=true;
      setMounted(true);
      p.stageDepth?.beginGesture(owner,nextProgress);
    },
    moveExternalOpen(dx:number){
      if(gestureMode!=='open')return;
      if(reduceMotion())return;
      const nextProgress=gestureProgressFromDx(dx);
      currentProgress=nextProgress;
      progressAnim.set(nextProgress);
      p.stageDepth?.updateGesture(owner,nextProgress);
    },
    endExternalOpen(dx:number,vx:number,cancelled:boolean){
      if(gestureMode!=='open')return;
      gestureMode=null;
      if(cancelled){
        finishGesture(false,0);
        return;
      }
      const openProgress=gestureProgressFromDx(dx);
      const openVx=p.side==='left'?vx:-vx;
      const shouldOpen=openVx>=MOBILE_DRAWER_VELOCITY_THRESHOLD
        || (openProgress>=MOBILE_DRAWER_OPEN_DISTANCE_RATIO && openVx>-MOBILE_DRAWER_VELOCITY_THRESHOLD);
      finishGesture(shouldOpen,vx);
    }
  };

  p.stageDepth?.attachDrawer(owner,externalDriver);

  effect(()=>{
    const open=isOpen();
    const reduced=reduceMotion();
    if(handledOpenSync!==null && open===handledOpenSync){
      handledOpenSync=null;
      lastOpen=open;
      return;
    }
    const seq=++syncSeq;
    queueMicrotask(()=>{
      if(disposed || seq!==syncSeq)return;
      if(open===lastOpen){
        if(reduced && (open || untracked(mounted))){
          stopActiveAnim();
          const target=open?1:0;
          panelReady=open;
          batch(()=>{
            syncProgress(target);
            setMounted(open);
          });
          progressAnim.set(target);
          p.stageDepth?.markSettled(owner,open);
          p.stageDepth?.syncReducedMotion();
        }
        return;
      }
      lastOpen=open;
      if(gestureMode!==null){
        gestureMode=null;
        p.stageDepth?.endGesture(owner);
      }
      stopStepBackAnim();
      stepBackShift.set(0);
      p.stageDepth?.registerOpen(owner,open);
      animateTo(open,0);
    });
  });

  cleanup(()=>{
    disposed=true;
    syncSeq++;
    animSeq++;
    stopActiveAnim();
    stopStepBackAnim();
    const depth=p.stageDepth;
    const progress=p.progress;
    const hadProgress=currentProgress!==0;
    depth?.detachDrawer(owner,externalDriver);
    queueMicrotask(()=>{
      if(hadProgress)progressAnim.set(0);
      if(depth && !depth.getDrawer(owner)){
        depth.endGesture(owner);
        depth.registerOpen(owner,false);
        depth.markSettled(owner,false);
      }
      if(progress && (!depth || !depth.getDrawer(owner)) && untracked(progress)!==0){
        progress.set(0);
      }
    });
  });

  let closeStartX=0;
  let closeLastX=0;
  let pendingCloseMode:'close'|'stepBack'='close';

  const closePanResponder=PanResponder.create({
    onStartShouldSetPanResponder:()=>false,
    onStartShouldSetPanResponderCapture:()=>false,
    onMoveShouldSetPanResponder:()=>false,
    onMoveShouldSetPanResponderCapture:(e,gs)=>{
      if(!untracked(isOpen) || gestureMode!==null)return false;
      if(p.escapeBlocked?.())return false;
      if(gs.numberActiveTouches>1)return false;
      if(!isHorizontalDominant(gs))return false;
      if(p.side==='left' && gs.dx>=0)return false;
      if(p.side==='right' && gs.dx<=0)return false;

      const x0=resolveTouchStartX(e,gs);
      if(p.closeEdgeOnly){
        const insets=safeArea();
        const edgeBase=p.closeEdgeWidth??MOBILE_DRAWER_DEFAULT_EDGE_CLOSE_WIDTH;
        if(p.side==='right'){
          if(x0>edgeBase+insets.left)return false;
        }else{
          const surfaceW=windowSize().width;
          if(surfaceW<=0 || x0<surfaceW-(edgeBase+insets.right))return false;
        }
      }
      pendingCloseMode=p.side==='right' && !!p.canStepBack?.()?'stepBack':'close';
      closeStartX=x0;
      closeLastX=resolveTouchX(e,gs,x0,x0+gs.dx);
      return true;
    },
    onShouldBlockNativeResponder:()=>true,
    onPanResponderTerminationRequest:()=>false,
    onPanResponderGrant:(e,gs)=>{
      const curX=resolveTouchX(e,gs,closeStartX,closeLastX);
      closeLastX=curX;
      const dx=curX-closeStartX;
      if(pendingCloseMode==='stepBack'){
        gestureMode='stepBack';
        stopStepBackAnim();
        if(!reduceMotion())stepBackShift.set(dampedStepBackShift(dx));
        return;
      }
      gestureMode='close';
      stopActiveAnim();
      animSeq++;
      gestureStartProgress=currentProgress;
      const nextProgress=gestureProgressFromDx(dx);
      if(reduceMotion()){
        p.stageDepth?.beginGesture(owner,0);
        return;
      }
      currentProgress=nextProgress;
      progressAnim.set(nextProgress);
      p.stageDepth?.beginGesture(owner,nextProgress);
    },
    onPanResponderMove:(e,gs)=>{
      if(gestureMode!=='close' && gestureMode!=='stepBack')return;
      const curX=resolveTouchX(e,gs,closeStartX,closeLastX);
      closeLastX=curX;
      const dx=curX-closeStartX;
      if(gestureMode==='stepBack'){
        if(!reduceMotion())stepBackShift.set(dampedStepBackShift(dx));
        return;
      }
      if(reduceMotion())return;
      const nextProgress=gestureProgressFromDx(dx);
      currentProgress=nextProgress;
      progressAnim.set(nextProgress);
      p.stageDepth?.updateGesture(owner,nextProgress);
    },
    onPanResponderRelease:(e,gs)=>{
      if(gestureMode==='stepBack'){
        gestureMode=null;
        const curX=resolveTouchX(e,gs,closeStartX,closeLastX);
        closeLastX=curX;
        const dx=curX-closeStartX;
        const vx=Number.isFinite(gs.vx)?gs.vx:0;
        const w=untracked(width);
        const closeFraction=clampUnit(dx/w);
        const shouldStepBack=vx>=MOBILE_DRAWER_VELOCITY_THRESHOLD
          || (closeFraction>=MOBILE_DRAWER_CLOSE_DISTANCE_RATIO && vx>-MOBILE_DRAWER_VELOCITY_THRESHOLD);
        resetStepBackShift();
        if(shouldStepBack){
          hapticSelection();
          p.onStepBack?.();
        }
        return;
      }
      if(gestureMode!=='close')return;
      gestureMode=null;
      const curX=resolveTouchX(e,gs,closeStartX,closeLastX);
      closeLastX=curX;
      const dx=curX-closeStartX;
      const vx=Number.isFinite(gs.vx)?gs.vx:0;
      const closeVx=p.side==='left'?-vx:vx;
      const closeFraction=1-gestureProgressFromDx(dx);
      const shouldClose=closeVx>=MOBILE_DRAWER_VELOCITY_THRESHOLD
        || (closeFraction>=MOBILE_DRAWER_CLOSE_DISTANCE_RATIO && closeVx>-MOBILE_DRAWER_VELOCITY_THRESHOLD);
      finishGesture(!shouldClose,vx);
    },
    onPanResponderTerminate:()=>{
      if(gestureMode==='stepBack'){
        gestureMode=null;
        resetStepBackShift();
        return;
      }
      if(gestureMode!=='close')return;
      gestureMode=null;
      finishGesture(true,0);
    }
  });

  const safeAreaMode=():AppSheetSafeArea=>p.safeAreaEdges??'horizontal';
  const applyVertical=()=>safeAreaMode()==='all';
  const applyHorizontal=()=>safeAreaMode()!=='none';

  return <If when={mounted()}>
    <Overlay
      testID={p.testID??('mobile-edge-drawer-'+p.side)}
      onCancel={isOpen() && (p.closeOnEscape??true) && !p.escapeBlocked?.()?()=>p.onOpenChange({open:false,reason:'cancel'}):undefined}
      onLayout={e=>{
        const w=e.bounds.size.width;
        if(w>0 && Math.abs(w-untracked(width))>0.5)width.set(w);
        if(pendingOpenTarget!==null){
          const target=pendingOpenTarget;
          pendingOpenTarget=null;
          if(pendingOpenFrame!==null){
            cancelAnimationFrame(pendingOpenFrame);
            pendingOpenFrame=null;
          }
          pendingOpenFrame=requestAnimationFrame(()=>{
            pendingOpenFrame=null;
            startOpenSpring(target.seq,target.velocity);
          });
        }
      }}
      style={{
        top:0,right:0,bottom:0,left:0,
        zIndex:40,
        pointerEvents:isOpen()?'auto':'none'
      }}>
      <View
        testID={`mobile-edge-drawer-blur-${p.side}-2`}
        accessible={false}
        focusable={false}
        style={{
          position:'absolute',top:0,right:0,bottom:0,left:0,
          pointerEvents:'none',
          backdropFilter:`blur(${MOBILE_DRAWER_STAGE_BLUR_MAX}px)`,
          ...(staticBlurMask?{maskImage:staticBlurMask}:{}),
          opacity:backdropOpacityAnim
        }}/>
      <View testID={p.backdropTestID??('mobile-edge-drawer-backdrop-'+p.side)}
        accessible={false}
        focusable={false}
        onPress={isOpen() && (p.closeOnBackdropPress??true)?()=>p.onOpenChange({open:false,reason:'backdropPress'}):undefined}
        style={{
          position:'absolute',top:0,right:0,bottom:0,left:0,
          ...mobileDrawerBackdropSurface(),
          ...p.backdropStyle,
          opacity:backdropOpacityAnim
        }}/>
      <View
        testID={p.panelTestID??('mobile-edge-drawer-panel-'+p.side)}
        role="dialog"
        accessibilityLabel={p.accessibilityLabel}
        {...closePanResponder.panHandlers}
        style={{
          flex:1,
          width:'100%',
          height:'100%',
          overflow:'hidden',
          ...(applyVertical()?{
            paddingTop:'env(safe-area-inset-top)',
            paddingBottom:resolveSheetBottomInset(true)
          }:{}),
          ...(applyHorizontal()?{
            paddingLeft:'env(safe-area-inset-left)',
            paddingRight:'env(safe-area-inset-right)'
          }:{}),
          ...p.popupStyle,
          ...(reduceMotion()?{}:{transform:[{translateX:panelTransformX}]})
        }}>
        <View class="flex-1" style={{minHeight:0}}>
          {p.children}
        </View>
      </View>
    </Overlay>
  </If>;
}
