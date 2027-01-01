import {Animated,Canvas,cleanup,computed,context,createAnimatedValue,createMotion,effect,lifecycle,linkedSignal,motions,Path2D,platform,reduceMotion,Scroll,signal,split,Text,untracked,View,windowSize,type CompositeAnimation,type JSX,type ViewStyle} from 'nsh';
import {
  Button,Checkbox,Collapsible,Command,DiffView,Editor,Input,Link,NumberInput,Progress,Radio,RadioGroup,
  ResizablePanel,ResizablePanelGroup,Select,Switch,Tab,Tabs,TextView,TitleBar,Toast,ToastManager,ToastStack,
  Toolbar,Tree,
  type CheckboxProps,type CommandRef,type DiffLineRange,type EditorProps,type InputProps,type MarkdownExtension,
  type NumberInputProps,type ResizablePanelGroupProps,type SelectItem,type SelectProps,
  type TabProps,type TabsProps,type TextViewStyles,type ToastEntry,type TreeEntry,type TreeItem
} from 'nsh/base';
import {isAvailable as desktopAvailable,windowState} from 'nsh/desktop';
import {auroraIntensity,auroraMotion,type AuroraIntensity} from './auroraMotion';
import {Action} from './Button';
import {DesktopDialogContext} from './Dialog';
import {Glyph,type SymbolName} from './Icon';
import {iconDefs} from './icons.generated';
import {
  captionClass,codeFontFamily,color,dialogStyles,dotToneColor,focusRingClass,hapticSelection,headingClass,layoutSpace,menuSurface,mobileGlassIslandSurface,mobileGlassTabIndicatorSurface,mobileTouchSize,mono,popupEdgeStyle,pressScale,pressTransition,radius,softShadow,space,spring,statusToneColor,tabular,textScale,toneBgClass,toneColor,typeClass,typeScale,withAlpha,type IconTone,type SemanticTone
} from './tokens';

export {
  Checkbox,Collapsible,Command,DiffView,Editor,Input,Link,NumberInput,Progress,Radio,RadioGroup,
  ResizablePanel,Select,Switch,TextView,TitleBar,Toast,ToastManager,ToastStack,Toolbar,Tree,
  type CheckboxProps,type CommandRef,type DiffLineRange,type EditorProps,type InputProps,type MarkdownExtension,
  type NumberInputProps,type SelectItem,type SelectProps,type TabProps,type TabsProps,type TextViewStyles,
  type ToastEntry,type TreeEntry,type TreeItem
};

const MotionActive=context<()=>boolean>(()=>true);

/** Returns whether continuous animations in the current MotionScope subtree should run. */
export function isMotionActive():boolean{
  return MotionActive()();
}

/** Returns whether the app/window lifecycle allows continuous visual motion. */
export function isMotionLifecycleActive():boolean{
  const state=lifecycle();
  if(!platform.desktop)return state==='active';
  if(state==='background')return false;
  if(desktopAvailable){
    const win=windowState();
    if(win && (win.minimized || !win.visible))return false;
  }
  return true;
}

/** Props for MotionScope. */
export interface MotionScopeProps{
  active?:boolean|(()=>boolean);
  children:JSX.Element;
}

/** Scopes ambient looping animations so hidden or inactive panes pause all frames. */
export function MotionScope(p:MotionScopeProps){
  const parent=MotionActive();
  const active=computed(()=>{
    if(!parent())return false;
    const own=p.active;
    return own===undefined?true:typeof own==='function'?!!own():!!own;
  });
  return <MotionActive.Provider value={active}>{p.children}</MotionActive.Provider>;
}

/** Props for SplitGroup. */
export type SplitGroupProps=Omit<ResizablePanelGroupProps,'handleClass'|'handleThumbClass'|'renderHandle'> & {
  showThumb?:boolean;
  subtleHandle?:boolean;
  onReset:()=>void;
};

/** Styled resizable panel group with subtle hover drag handles. */
export function SplitGroup(p:SplitGroupProps){
  const [local,rest]=split(p,['showThumb','subtleHandle','onReset']);
  const trans=()=>reduceMotion()?'':' transition';
  const line=()=>(local.subtleHandle??true)
    ? 'bg-transparent group-hover:bg-input/80 group-focus-visible:bg-ring group-active:bg-ring'+trans()
    : 'bg-border group-hover:bg-input group-focus-visible:bg-ring group-active:bg-ring';
  const handles=new Map<string,JSX.Element>();
  cleanup(()=>{handles.clear();});
  // NSH resets to the controlled size without emitting onResize.
  return <ResizablePanelGroup {...rest}
    renderHandle={({index,axis})=>{
      const label=p.handleAccessibilityLabel;
      const key=`${index}:${axis}:${label??''}`;
      let view=handles.get(key);
      if(!view){
        const testID=label?'reset-'+label:undefined;
        const cls=axis==='vertical'?'w-full h-[1px]':'w-[1px] h-full';
        // Keep the same View across ResizeHandleState changes so double-click targets one NodeId.
        let resetOnDown=false;
        view=<View focusable={false} testID={testID} class={cls} hitSlop={4}
          onPressDown={e=>{
            resetOnDown=!p.disabled && e.clickCount===2;
            if(resetOnDown)local.onReset();
          }}
          onPress={e=>{if(!p.disabled && !resetOnDown && e.clickCount===2)local.onReset();}}/>;
        handles.set(key,view);
      }
      return view;
    }}
    handleClass={(p.axis==='vertical'?'flex-col ':'flex-row ')+line()}
    handleThumbClass={(local.showThumb??true)
      ? 'h-6 w-[3px] rounded-full bg-muted-foreground opacity-0 group-hover:opacity-40 group-focus-visible:opacity-100 group-active:opacity-70'+trans()
      : undefined}/>;
}

/** Props for AppScroll. */
export type AppScrollProps=NonNullable<Parameters<typeof Scroll>[0]>;

/** Platform-aware Scroll wrapper enabling visible scrollbars on desktop by default. */
export function AppScroll(p:AppScrollProps){
  const [local,rest]=split(p,['scrollbar','children']);
  return <Scroll {...rest} scrollbar={local.scrollbar??platform.desktop}>{local.children}</Scroll>;
}

const dialogFieldClass='bg-card border border-dialog-field rounded-lg focus:border-ring disabled:opacity-50';

/** Props for AppInput. */
export type AppInputProps=InputProps & {variant?:'field'|'plain'};

/** Styled text input supporting framed field and bare inline variants. */
export function AppInput(p:AppInputProps){
  const [local,rest]=split(p,['variant','class','style','scrollbar']);
  const isPlain=()=>local.variant==='plain';
  const inDialog=DesktopDialogContext();
  const field=inDialog
    ? dialogFieldClass
    : 'bg-card border border-input focus:border-ring rounded-lg disabled:opacity-50 '+typeClass.body;
  const baseStyle=()=>!isPlain() && inDialog
    ? {placeholderColor:color.muted,fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight}
    : {placeholderColor:color.muted};
  return <Input {...rest}
    scrollbar={local.scrollbar??platform.desktop}
    class={isPlain()
      ? ('placeholder:text-muted-foreground '+(local.class??'bg-transparent text-foreground'))
      : (field+' '+layoutSpace.rowPad+' text-foreground placeholder:text-muted-foreground '+(local.class??''))}
    style={local.style?[baseStyle(),local.style]:baseStyle()}/>;
}

/** Visual variants for AppTabs. */
export type AppTabsVariant='underline'|'segmented';
/** Alignment modes for AppTabs. */
export type AppTabsAlign='start'|'center'|'stretch';
type TabsState={variant:()=>AppTabsVariant;compact:()=>boolean;equal:()=>boolean;glass:()=>boolean};
const TabsCtx=context<TabsState>({variant:()=>'underline',compact:()=>false,equal:()=>false,glass:()=>false});

/** Props for AppTabs. */
export type AppTabsProps=Omit<TabsProps,'indicatorClass'> & {
  variant?:AppTabsVariant;
  compact?:boolean;
  align?:AppTabsAlign;
  equal?:boolean;
  glass?:boolean;
};

/** Styled tab bar supporting underline, segmented, and mobile glass modes. */
export function AppTabs(p:AppTabsProps){
  const [local,rest]=split(p,['variant','compact','align','equal','glass','orientation','class','style','indicatorStyle','children']);
  const variant=()=>local.variant??'underline';
  const segmented=()=>variant()==='segmented';
  const compact=()=>!!local.compact;
  const equal=()=>!!local.equal;
  const glass=()=>segmented() && !!local.glass;
  const alignClass=()=>{
    if(local.class && /\bself-/.test(local.class))return '';
    if(local.align==='center')return 'self-center ';
    if(local.align==='stretch' || (!local.align && equal()))return 'self-stretch w-full ';
    return 'self-start ';
  };
  const trackStyle=():ViewStyle=>({
    minWidth:0,maxWidth:'100%',flexShrink:1,
    ...(glass()?{...mobileGlassIslandSurface(),minHeight:mobileTouchSize()??44}:{})
  });
  const resolvedIndicator=():ViewStyle=>glass()?mobileGlassTabIndicatorSurface():{
    boxShadow:[
      {x:0,y:1,blur:2,color:color.shadowSoft},
      {x:0,y:0,blur:1,color:color.surfaceHairline},
      {x:0,y:1,blur:0,color:color.surfaceHighlight,inset:true}
    ]
  };
  const tabsState:TabsState={variant,compact,equal,glass};
  return <TabsCtx.Provider value={tabsState}>
    <Tabs {...rest}
      orientation={local.orientation??'horizontal'}
      class={'flex-row items-center '+(segmented()
        ? alignClass()+layoutSpace.tightGap+' p-[3px] '+(glass()?'rounded-full overflow-hidden ':'rounded-[11px] bg-control-track/75 ')
        : layoutSpace.tightGap+' ')+(local.class??'')}
      style={segmented()
        ? (local.style?[trackStyle(),local.style]:trackStyle())
        : local.style}
      indicatorClass={glass()
        ? 'inset-y-[3px] rounded-full'
        : segmented()
          ? 'inset-y-[3px] rounded-lg bg-control-thumb'
          : 'bottom-0 mx-2 h-0.5 rounded-full bg-primary'}
      indicatorStyle={segmented()
        ? (local.indicatorStyle?[resolvedIndicator(),local.indicatorStyle]:resolvedIndicator())
        : local.indicatorStyle}>
      {local.children}
    </Tabs>
  </TabsCtx.Provider>;
}

/** Props for AppTab. */
export type AppTabProps=TabProps & {
  label:string;
  icon?:SymbolName;
  iconSize?:number;
  iconOnly?:boolean;
  leading?:JSX.Element;
  trailing?:JSX.Element;
  tabular?:boolean;
  variant?:AppTabsVariant;
  compact?:boolean;
  equal?:boolean;
  glass?:boolean;
  dot?:SemanticTone;
  dotPulse?:boolean;
  dotActivity?:StatusDotProps['activity'];
};

/** Individual tab item inheriting layout and style variant from AppTabs. */
export function AppTab(p:AppTabProps){
  const [local,rest]=split(p,['label','icon','iconSize','iconOnly','leading','trailing','tabular','selected','variant','compact','equal','glass','dot','dotPulse','dotActivity','class','style','hitSlop','accessibilityLabel']);
  const tabs=TabsCtx();
  const segmented=()=>(local.variant??tabs.variant())==='segmented';
  const compact=()=>local.compact??tabs.compact();
  const equal=()=>local.equal??tabs.equal();
  const glassSegmented=()=>segmented() && (local.glass??tabs.glass());
  const compactSegmented=()=>segmented() && compact() && !glassSegmented();
  const iconOnly=()=>!!local.iconOnly && !!local.icon;
  const touchTarget=mobileTouchSize();
  const minHeight=()=>{
    if(!segmented())return touchTarget??32;
    if(glassSegmented())return (touchTarget??44)-8;
    if(compactSegmented())return touchTarget?26:22;
    return touchTarget?32:24;
  };
  const iconMinWidth=()=>{
    if(glassSegmented())return touchTarget??44;
    if(!segmented())return touchTarget??36;
    return touchTarget??(compactSegmented()?28:34);
  };
  const resolvedIconSize=()=>local.iconSize??(iconOnly()?(glassSegmented()?18:compactSegmented()?15:16):(compactSegmented()?13:14));
  const tabHitSlop=()=>{
    if(local.hitSlop!==undefined)return local.hitSlop;
    if(!touchTarget || !segmented())return undefined;
    const y=Math.ceil((touchTarget-minHeight())/2);
    return {top:y,bottom:y,left:0,right:0};
  };
  const tabClass=()=>{
    if(iconOnly()){
      if(!segmented())return 'px-2 rounded-t-md ';
      if(glassSegmented())return 'px-2 rounded-full bg-transparent ';
      return 'px-2 rounded-lg bg-transparent ';
    }
    if(!segmented())return 'px-3 rounded-t-md ';
    if(glassSegmented())return 'px-3 rounded-full bg-transparent ';
    return (compact() || equal()?'px-2 ':'px-3 ')+'rounded-lg bg-transparent ';
  };
  const baseStyle=():ViewStyle=>{
    if(iconOnly()){
      return {minHeight:minHeight(),minWidth:equal()?0:iconMinWidth(),flexShrink:equal()?1:0};
    }
    return segmented()
      ? {minHeight:minHeight(),minWidth:0,flexShrink:1}
      : {minHeight:minHeight(),minWidth:equal()?0:undefined};
  };
  const labelType=()=>segmented() && (!touchTarget || compactSegmented())?typeScale.caption:typeScale.label;
  const labelWeight=():500|600=>local.selected?600:500;
  return <Tab {...rest} selected={local.selected} hitSlop={tabHitSlop()} accessibilityLabel={local.accessibilityLabel??local.label}
    activeStyle={pressScale(iconOnly())}
    class={'group flex-row items-center justify-center '+(iconOnly()?'':layoutSpace.tightGap+' ')+tabClass()
      +(equal()?'flex-1 ':'')+focusRingClass+' '+(local.class??'')}
    classList={{'hover:bg-muted/70 active:bg-accent/70':!segmented() && !local.selected}}
    style={local.style?[baseStyle(),pressTransition(iconOnly()),local.style]:[baseStyle(),pressTransition(iconOnly())]}>
    <If when={iconOnly()} else={
      <>
        <If when={local.leading}>{node=><View class="shrink-0">{node()}</View>}</If>
        <If when={local.icon}>{icon=><View class="shrink-0">
          <Glyph name={icon()} size={resolvedIconSize()} selected={!!local.selected} tone={local.selected?'default':'muted'} animate={false}/>
        </View>}</If>
        <Text
          style={{
            ...labelType(),
            ...(local.tabular?tabular:{}),
            fontWeight:labelWeight(),
            ...(segmented() || equal()
              ? {minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis' as const}
              : {})
          }}
          classList={{
            'text-foreground':!!local.selected,
            'text-muted-foreground group-hover:text-foreground':!local.selected
          }}>{local.label}</Text>
        <If when={local.trailing}>{node=><View class="shrink-0">{node()}</View>}</If>
        <If when={local.dot}>{dot=><View class="shrink-0"><StatusDot tone={dot()} pulse={local.dotPulse} activity={local.dotActivity}/></View>}</If>
      </>
    }>
      <View class="relative items-center justify-center shrink-0" style={{width:resolvedIconSize(),height:resolvedIconSize()}}>
        <If when={local.icon}>{icon=><Glyph name={icon()} size={resolvedIconSize()} selected={!!local.selected} tone={local.selected?'default':'muted'} animate={false}/>}</If>
        <If when={local.dot}>{dot=><View accessible={false} style={{position:'absolute',top:-2,right:-3,pointerEvents:'none'}}>
          <StatusDot tone={dot()} pulse={local.dotPulse} activity={local.dotActivity}/>
        </View>}</If>
      </View>
    </If>
  </Tab>;
}

/** Props for AppCheckbox. */
export interface AppCheckboxProps extends Omit<CheckboxProps,'indicator'|'indicatorClass'|'indicatorStyle'>{
  /** Optional text label rendered next to the indicator when children are omitted. */
  label?:string;
  /** Vertical alignment of the indicator relative to content ("center" default, "start" for multi-line cards). */
  align?:'center'|'start';
  /** Uses an enlarged 18pt indicator box for compact touch pickers. */
  compact?:boolean;
  /** Applies platform minimum touch height to the checkbox row. */
  touch?:boolean;
}

/** Styled checkbox wrapping nsh/base Checkbox with theme indicator, focus ring, and mobile haptics. */
export function AppCheckbox(p:AppCheckboxProps){
  const [local,rest]=split(p,['label','align','compact','touch','class','style','onChange','children']);
  const startAlign=()=>local.align==='start';
  const dialog=DesktopDialogContext();
  const minHeight=()=>local.touch?(mobileTouchSize()??44):dialog?dialogStyles.control.minHeight:undefined;
  const baseStyle=():ViewStyle=>({
    ...(minHeight()?{minHeight:minHeight()}:{}),
    ...pressTransition()
  });
  return <Checkbox {...rest}
    accessibilityLabel={rest.accessibilityLabel??local.label}
    onChange={e=>{hapticSelection();local.onChange?.(e);}}
    activeStyle={rest.disabled?undefined:pressScale()}
    class={'flex-row '+(startAlign()?'items-start ':'items-center ')+layoutSpace.inlineGap+' px-2 py-2 rounded-lg hover:bg-muted/70 checked:bg-accent/75 disabled:opacity-45 '+focusRingClass+(local.class?' '+local.class:'')}
    style={local.style?[baseStyle(),local.style]:baseStyle()}
    indicatorClass={(startAlign()?'mt-0.5 ':'')+(local.compact?'w-[18px] h-[18px] ':'w-4 h-4 ')+'rounded items-center justify-center border border-muted-foreground checked:border-primary checked:bg-primary indeterminate:border-primary indeterminate:bg-primary'}
    indicator={rest.indeterminate
      ? <Glyph name="minus" size={12} tone="primary"/>
      : <If when={!!rest.checked}><Glyph name="check" size={12} tone="primary"/></If>}>
    {local.children??(local.label?<Text class={`${typeClass.label} text-foreground`} style={{minWidth:0,flexShrink:1}}>{local.label}</Text>:undefined)}
  </Checkbox>;
}

/** Props for RadioOption. */
export interface RadioOptionProps{
  checked:boolean;
  disabled?:boolean;
  label:string;
  onSelect:()=>void;
}

/** Styled selectable radio pill option with focus ring and mobile haptics. */
export function RadioOption(p:RadioOptionProps){
  const dialog=DesktopDialogContext();
  return <Radio checked={p.checked} disabled={p.disabled} accessibilityLabel={p.label}
    onChange={e=>{if(!p.disabled && e.checked){hapticSelection();p.onSelect();}}}
    activeStyle={p.disabled?undefined:pressScale()}
    class={'group flex-row items-center '+layoutSpace.inlineGap+' px-3 py-1 '
      +(dialog?dialogFieldClass+' checked:border-primary ':'rounded-(--radius) bg-muted/80 disabled:opacity-50 ')+'hover:bg-muted checked:bg-accent '+focusRingClass}
    style={{minHeight:dialog?dialogStyles.control.minHeight:mobileTouchSize()??32,...pressTransition()}}>
    <View accessible={false} class="w-3.5 h-3.5 shrink-0 rounded-full items-center justify-center"
      classList={{'border-primary':p.checked,'border-muted-foreground':!p.checked}}
      style={{borderWidth:1.5}}>
      <If when={p.checked}><View class="w-[7px] h-[7px] rounded-full bg-primary"/></If>
    </View>
    <Text class="text-foreground" style={{...typeScale.label,minWidth:0,flexShrink:1,fontWeight:p.checked?600:500}}>{p.label}</Text>
  </Radio>;
}

/** Props for AppSwitch. */
export interface AppSwitchProps{
  disabled?:boolean;
  checked:boolean;
  compact?:boolean;
  accessibilityLabel?:string;
  /** Optional text label rendered after the switch track when children are omitted. */
  label?:string;
  /** Optional content rendered after the switch track. */
  children?:JSX.Element;
  onChange:(e:{checked:boolean})=>void;
}

/** Styled toggle switch honoring reduceMotion() and platform touch targets. */
export function AppSwitch(p:AppSwitchProps){
  const touch=!platform.desktop;
  const compactTouch=()=>touch && !!p.compact;
  const hasLabel=()=>p.children!=null || !!p.label;
  const switchHitSlop=()=>{
    if(!touch)return {top:2,bottom:2,left:0,right:0};
    const target=mobileTouchSize()??44;
    const trackH=compactTouch()?20:24;
    const trackW=compactTouch()?36:44;
    const y=Math.max(6,Math.ceil((target-trackH)/2));
    const x=hasLabel()?0:Math.max(2,Math.ceil((target-trackW)/2));
    return {top:y,bottom:y,left:x,right:x};
  };
  const thumbMotion=()=>reduceMotion()?'':' transition-transform';
  return <Switch disabled={p.disabled} checked={p.checked} accessibilityLabel={p.accessibilityLabel??p.label}
    hitSlop={switchHitSlop()}
    onChange={e=>{hapticSelection();p.onChange(e);}}
    class={'flex-row items-center '+layoutSpace.inlineGap+' disabled:opacity-50 '+focusRingClass}
    trackClass={compactTouch()
      ? 'w-9 h-5 rounded-full p-0.5 bg-switch-track checked:bg-primary justify-center'
      : touch
        ? 'w-11 h-6 rounded-full p-[3px] bg-switch-track checked:bg-primary justify-center'
        : 'w-8 h-[18px] rounded-full p-0.5 bg-switch-track checked:bg-primary justify-center'}
    thumbClass={(compactTouch()
      ? 'w-4 h-4 rounded-full bg-switch-thumb checked:bg-primary-foreground checked:translate-x-4'
      : touch
        ? 'w-[18px] h-[18px] rounded-full bg-switch-thumb checked:bg-primary-foreground checked:translate-x-5'
        : 'w-3.5 h-3.5 rounded-full bg-switch-thumb checked:bg-primary-foreground checked:translate-x-3.5')+thumbMotion()}
    style={pressTransition()}>
    {p.children??(p.label?<Text class={`${typeClass.label} text-foreground`} style={{minWidth:0,flexShrink:1}}>{p.label}</Text>:undefined)}
  </Switch>;
}

function createAuroraPhase(
  duration:()=>number,
  options?:{initial?:number;frameRate?:number;enabled?:()=>boolean}
){
  const initial=options?.initial??0.25;
  const frameRate=options?.frameRate;
  const enabled=options?.enabled;
  const phase=createAnimatedValue(initial);
  const running=computed(()=>(!enabled || enabled()) && !reduceMotion() && isMotionLifecycleActive() && isMotionActive());
  let disposed=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    if(!running())return;
    const dur=duration();
    let active=true;
    let started=false;
    let loop:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      started=true;
      phase.set(0);
      loop=Animated.loop(Animated.sequence([
        Animated.timing(phase,{toValue:1,duration:dur,easing:'linear',...(frameRate!==undefined?{frameRate}:{})}),
        Animated.timing(phase,{toValue:0,duration:0})
      ]));
      void loop.start();
    });
    return ()=>{
      active=false;
      loop?.stop();
      if(started)queueMicrotask(()=>{if(!disposed)phase.set(initial);});
    };
  });
  return phase;
}

export interface StatusDotProps{
  tone:SemanticTone;
  pulse?:boolean;
  activity?:'static'|'running'|'waiting';
  intensity?:AuroraIntensity;
}

function StatusLight(p:{tone:SemanticTone;waiting:boolean;intensity:AuroraIntensity}){
  const phase=createAuroraPhase(()=>p.waiting?auroraMotion.waiting:auroraMotion.running,{frameRate:30});
  const breath=phase.interpolate({inputRange:[0,0.42,1],outputRange:[0,1,0],easing:'easeInOut'});
  const ripple=phase.interpolate({inputRange:[0,0.22,0.86,1],outputRange:[0,1,0,0],easing:'easeInOut'});
  const target=computed(()=>p.intensity==='strong'?1:0);
  const motionActive=computed(()=>!reduceMotion() && isMotionLifecycleActive() && isMotionActive());
  let previous=untracked(target);
  const emphasis=createAnimatedValue(previous);
  let animating=false;
  let disposed=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    const toValue=target();
    const changed=toValue!==previous;
    previous=toValue;
    if(!motionActive() || !changed){
      if(!changed && !animating)return;
      animating=false;
      let active=true;
      queueMicrotask(()=>{
        if(active && !disposed)emphasis.set(toValue);
      });
      return ()=>{active=false;};
    }
    let active=true;
    let animation:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      animating=true;
      animation=Animated.spring(emphasis,{toValue,...spring.fluid});
      void animation.start(res=>{
        if(active && res.finished)animating=false;
      });
    });
    return ()=>{
      active=false;
      animation?.stop();
    };
  });
  const strength=(key:keyof typeof auroraIntensity.subtle)=>emphasis.interpolate({
    inputRange:[0,1],outputRange:[auroraIntensity.subtle[key],auroraIntensity.strong[key]],extrapolate:'clamp'
  });
  const glow=strength('glow');
  const spread=strength('ripple').add(-1);
  const scale=strength('scale').add(-1.1);
  const haloColor=()=>dotToneColor(p.tone);
  return <View accessible={false} class="relative w-[7px] h-[7px] shrink-0" style={{pointerEvents:'none'}}>
    <View class="absolute inset-0 rounded-full" style={{
      ...(p.waiting
        ? {backgroundColor:'transparent',borderWidth:0.8,borderColor:withAlpha(haloColor(),0.72),opacity:ripple.mul(glow.mul(0.6).add(0.14)),
          transform:[{scale:phase.mul(spread.mul(0.58)).add(1)}]}
        : {borderWidth:0,backgroundColor:haloColor(),opacity:breath.mul(glow.mul(0.5)).add(0.05),
          transform:[{scale:breath.mul(scale.mul(0.55)).add(1.05)}]})
    }}/>
    <View class={'w-[7px] h-[7px] rounded-full '+toneBgClass(p.tone)}
      style={p.waiting?{}:{transform:[{scale:breath.mul(0.08).add(0.96)}]}}/>
  </View>;
}

export function StatusDot(p:StatusDotProps){
  const activity=()=>p.activity??(p.pulse?'running':'static');
  return <If when={activity()!=='static' && !reduceMotion()} else={<View accessible={false} class={'w-[7px] h-[7px] shrink-0 rounded-full '+toneBgClass(p.tone)}/>}>
    <StatusLight tone={p.tone} waiting={activity()==='waiting'} intensity={p.intensity??'subtle'}/>
  </If>;
}

/** Props for AppSelect. */
export type AppSelectProps=Omit<SelectProps,'popupStyle'|'popupStartingStyle'|'popupEndingStyle'|'itemClass'> & {
  minWidth?:number;
  maxWidth?:number;
  compact?:boolean;
};

/** Styled dropdown select control with themed popup surface and spring motion. */
export function AppSelect(p:AppSelectProps){
  const [local,rest]=split(p,['minWidth','maxWidth','compact','class','style','placement','trigger','backdropClass','itemStyle','searchStyle']);
  const touch=mobileTouchSize();
  const dialog=DesktopDialogContext();
  const field=dialog?dialogFieldClass:'rounded-lg border border-input bg-card disabled:opacity-50';
  const searchField=dialog?dialogFieldClass:'bg-card border border-input focus:border-ring rounded-md';
  const minHeight=()=>local.compact?(touch?34:28):dialog?dialogStyles.control.minHeight:touch??32;
  const baseStyle=():ViewStyle=>({minHeight:minHeight(),...pressTransition()});
  const triggerHitSlop=()=>{
    if(!local.compact || !touch)return undefined;
    const y=Math.max(4,Math.ceil((touch-34)/2));
    return {top:y,bottom:y,left:0,right:0};
  };
  const clipTrigger=()=>!!triggerHitSlop() && /\boverflow-hidden\b/.test(local.class??'');
  const hostExtraClass=()=>{
    const cls=local.class??'';
    return clipTrigger()?cls.replace(/\boverflow-hidden\b/g,' ').replace(/\s+/g,' ').trim():cls;
  };
  const renderTrigger=()=>{
    const custom=local.trigger;
    const slop=triggerHitSlop();
    if(custom!=null){
      return slop
        ? <View hitSlop={slop} class={'flex-row items-center self-stretch'+(clipTrigger()?' overflow-hidden':'')}
            style={{minWidth:0,flexShrink:1,flexGrow:1}}>
            {custom}
          </View>
        : custom;
    }
    return <View hitSlop={slop}
      class={`flex-row items-center justify-between ${local.compact?layoutSpace.tightGap:layoutSpace.inlineGap}${slop?' self-stretch':''}${clipTrigger()?' overflow-hidden':''}`}
      style={{minWidth:0,flexShrink:1,flexGrow:1}}>
      <Text class={`${typeClass.label} text-foreground`}
        style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
        {rest.items?.find(i=>i.value===rest.value)?.title ?? rest.placeholder ?? '请选择'}
      </Text>
      <View class="shrink-0">
        <Glyph name="chevronDown" size={14} tone="muted"/>
      </View>
    </View>;
  };
  const popupStyle=():ViewStyle=>{
    const desiredMin=local.minWidth??184;
    if(!platform.desktop)return menuSurface(desiredMin);
    const desiredMax=Math.max(desiredMin,local.maxWidth??360);
    const viewport=windowSize().width-space.xxl;
    const maxWidth=viewport>0?Math.min(desiredMax,viewport):desiredMax;
    const minWidth=Math.min(desiredMin,maxWidth);
    return {...menuSurface(minWidth),maxWidth};
  };
  const edgeForPlacement=():'top'|'bottom'|'left'|'right'=>{
    const pl=local.placement??'bottom';
    if(pl==='top')return 'bottom';
    if(pl==='left')return 'right';
    if(pl==='right')return 'left';
    return 'top';
  };
  const edgeStyle=()=>popupEdgeStyle(edgeForPlacement());
  const baseSearchStyle=()=>({placeholderColor:color.muted,...(touch?{minHeight:touch}:{})});
  return <Select {...rest} placement={local.placement??'bottom'}
    backdropClass={local.backdropClass??'bg-scrim'}
    class={`flex-row items-center ${local.compact?layoutSpace.tightGap:layoutSpace.inlineGap} `+(local.compact?'px-2 py-1 ':'px-3 py-1 ')+field+' hover:bg-muted active:bg-accent '+focusRingClass+(hostExtraClass()?' '+hostExtraClass():'')}
    style={local.style?[baseStyle(),local.style]:baseStyle()}
    popupStyle={popupStyle()}
    popupStartingStyle={edgeStyle()}
    popupEndingStyle={edgeStyle()}
    searchClass={`${searchField} px-2 py-1 ${typeClass.label} text-foreground placeholder:text-muted-foreground mb-1`}
    searchStyle={local.searchStyle?[baseSearchStyle(),local.searchStyle]:baseSearchStyle()}
    itemClass={`flex-row items-center justify-between ${layoutSpace.inlineGap} ${layoutSpace.rowPad} rounded-md ${typeClass.label} text-foreground hover:bg-muted focus:bg-muted selected:bg-accent selected:font-semibold`}
    itemStyle={local.itemStyle?(touch?[{minHeight:touch},local.itemStyle]:local.itemStyle):(touch?{minHeight:touch}:undefined)}
    trigger={renderTrigger()}/>;
}

/** Props for AppNumberInput. */
export type AppNumberInputProps=Omit<NumberInputProps,'inputClass'|'decrementButtonClass'|'incrementButtonClass'>;

/** Styled numeric stepper input with decrement and increment buttons. */
export function AppNumberInput(p:AppNumberInputProps){
  const [local,rest]=split(p,['class','style','inputStyle']);
  const dialog=DesktopDialogContext();
  const touch=mobileTouchSize();
  const field=dialog
    ? dialogFieldClass+' focus-within:border-ring'
    : 'bg-card border border-input rounded-lg focus-within:border-ring disabled:opacity-50';
  const stepBtnWidth=touch?(touch>=48?'w-12':'w-11'):'w-8';
  const stepBtnClass=stepBtnWidth+' self-stretch items-center justify-center text-foreground hover:bg-muted active:bg-accent disabled:text-muted-foreground disabled:opacity-40';
  const baseStyle=():ViewStyle=>({minHeight:dialog?dialogStyles.control.minHeight:touch??36});
  const baseInputStyle=()=>({...tabular,placeholderColor:color.muted});
  return <NumberInput {...rest}
    class={'flex-row items-center '+field+' overflow-hidden '+(local.class??'')}
    style={local.style?[baseStyle(),local.style]:baseStyle()}
    inputClass={`flex-1 min-w-0 bg-transparent ${layoutSpace.rowPad} ${dialog?typeClass.label:typeClass.body} text-foreground placeholder:text-muted-foreground tabular-nums`}
    inputStyle={local.inputStyle?[baseInputStyle(),local.inputStyle]:baseInputStyle()}
    decrementButtonClass={stepBtnClass}
    incrementButtonClass={stepBtnClass}
    decrementButton={rest.decrementButton??<Glyph name="minus" size={14} tone="default"/>}
    incrementButton={rest.incrementButton??<Glyph name="plus" size={14} tone="default"/>}/>;
}

/** Styled monospace code editor wrapper. */
export function AppCodeEditor(p:EditorProps){
  const [local,rest]=split(p,['class','fontFamily','fontSize','lineNumbers','softWrap']);
  return <Editor {...rest}
    fontFamily={local.fontFamily??codeFontFamily}
    fontSize={local.fontSize??mono.fontSize}
    lineNumbers={local.lineNumbers??true}
    softWrap={local.softWrap??true}
    class={'bg-card border border-input focus-within:border-ring rounded-lg overflow-hidden '+(local.class??'')}/>;
}

/** Props for Spinner. */
export interface SpinnerProps{
  size?:number;
  intensity?:AuroraIntensity;
  /** Semantic icon tone backed by shared/theme.json. */
  tone?:IconTone;
  /** @deprecated Prefer semantic tone over raw color strings. */
  ink?:string;
}

const spinnerArc=new Path2D(iconDefs.loader.d+' '+iconDefs.loader.detail);

export function Spinner(p:SpinnerProps){
  const size=()=>p.size??14;
  const phase=createAuroraPhase(()=>auroraMotion.spin);
  const angle=phase.mul(2*Math.PI);
  return <Canvas accessible={false} style={{width:size(),height:size(),pointerEvents:'none',flexShrink:0}} draw={cx=>{
    const ink=p.ink??toneColor(p.tone??'muted');
    const strong=p.intensity==='strong';
    const unit=size()/24;
    cx.translate(size()/2,size()/2);
    cx.scale(unit,unit);
    cx.lineCap='round';
    cx.lineWidth=2.2;
    cx.beginPath();
    cx.arc(0,0,9,0,2*Math.PI);
    cx.strokeStyle=withAlpha(ink,strong?0.22:0.16);
    cx.stroke();
    cx.save();
    cx.rotate(angle);
    cx.translate(-12,-12);
    cx.strokeStyle=withAlpha(ink,strong?0.92:0.78);
    cx.stroke(spinnerArc);
    cx.restore();
  }}/>;
}

/** Semantic bar tones for AppProgress. */
export type AppProgressTone=SemanticTone;

/** Props for AppProgress. */
export interface AppProgressProps{
  value?:number;
  indeterminate?:boolean;
  tone?:AppProgressTone;
  accessibilityLabel:string;
  class?:string;
}

function progressSolidColor(tone:AppProgressTone):string{
  return tone==='default'?color.accent:dotToneColor(tone);
}

function ProgressRibbon(p:Omit<AppProgressProps,'accessibilityLabel'> & {accessibilityLabel?:string;thin?:boolean;decorative?:boolean}){
  const trackW=signal(0);
  const percent=computed(()=>{
    const value=p.value??0;
    return Number.isFinite(value)?Math.max(0,Math.min(100,value)):0;
  });
  const beamW=()=>Math.min(160,trackW()*0.3);
  const measured=computed(()=>trackW()>0);
  const phase=createAuroraPhase(()=>p.thin?1150:1200,{
    initial:0.5,
    frameRate:30,
    enabled:()=>!!p.indeterminate && measured()
  });
  const slide=computed(()=>phase.interpolate({inputRange:[0,1],outputRange:[-beamW(),trackW()]}));
  const indicatorStyle=():ViewStyle=>{
    const fill=progressSolidColor(p.tone??'default');
    if(!p.indeterminate)return {
      width:`${percent()}%`,
      backgroundColor:fill
    };
    if(reduceMotion())return p.thin
      ? {width:'100%',backgroundColor:withAlpha(fill,0.8)}
      : {width:'35%',backgroundColor:fill};
    return {
      width:beamW(),
      transform:[{translateX:slide()}],
      backgroundColor:fill
    };
  };
  const trackClass=()=>p.thin
    ? 'h-0.5 w-full bg-transparent overflow-hidden'
    : 'h-1 w-full rounded-full bg-muted-foreground/15 overflow-hidden';
  if(p.decorative){
    return <View accessible={false} importantForAccessibility="no-hide-descendants" accessibilityElementsHidden
      onLayout={e=>trackW.set(Math.max(0,e.bounds.size.width))}
      class={p.class}>
      <View accessible={false} class={trackClass()}>
        <View accessible={false} class="h-full rounded-full" style={indicatorStyle()}/>
      </View>
    </View>;
  }
  return <Progress value={p.indeterminate?undefined:percent()} indeterminate={p.indeterminate} accessibilityLabel={p.accessibilityLabel??''}
    onLayout={e=>trackW.set(Math.max(0,e.bounds.size.width))}
    class={p.class}
    trackClass={trackClass()}
    indicatorClass="h-full rounded-full"
    indicatorStyle={indicatorStyle()}/>;
}

/** Determinate or indeterminate progress bar honoring lifecycle and reduced motion. */
export function AppProgress(p:AppProgressProps){
  const widthClass=()=>p.class && /\bw-/.test(p.class)?p.class:('w-24 '+(p.class??'')).trim();
  return <ProgressRibbon value={p.value} indeterminate={p.indeterminate} tone={p.tone}
    accessibilityLabel={p.accessibilityLabel} class={widthClass()}/>;
}

/** Returns an onLayout handler that writes layout height to a signal when it changes by >0.5pt. */
export function syncLayoutHeight(target:{():number;set(v:number):void}){
  return (e:{bounds:{size:{height:number}}})=>{
    const h=e.bounds.size.height;
    if(h>0 && Math.abs(h-target())>0.5)target.set(h);
  };
}

/** Props for TopProgressBar. */
export type TopProgressBarProps={
  active:boolean;
  top?:number;
  zIndex?:number;
} & ({decorative:true;accessibilityLabel?:string}|{decorative?:false;accessibilityLabel:string});

/** Thin full-width indeterminate activity indicator pinned to the top edge of a pane. */
export function TopProgressBar(p:TopProgressBarProps){
  return <If when={p.active}>
    <View importantForAccessibility={p.decorative?'no-hide-descendants':'auto'}
      accessibilityElementsHidden={!!p.decorative}
      class="absolute left-0 right-0"
      style={{top:p.top??0,pointerEvents:'none',zIndex:p.zIndex??20}}>
      <ProgressRibbon thin indeterminate tone="primary" class="w-full" decorative={p.decorative} accessibilityLabel={p.accessibilityLabel}/>
    </View>
  </If>;
}

/** Props for FloatingStatusPill. */
export interface FloatingStatusPillProps{
  label:string;
  tone?:SemanticTone;
}

/** Non-interactive floating activity badge anchored at the top center of a pane. */
export function FloatingStatusPill(p:FloatingStatusPillProps){
  const enter=createMotion(reduceMotion()?{}:{enter:{...motions.fadeInDown,spring:spring.snappy}});
  return <View class="absolute top-3 left-0 right-0 items-center" style={{pointerEvents:'none',zIndex:20}}>
    <View style={{maxWidth:'95%',...enter.style}}>
      <View accessibilityLiveRegion="polite" accessibilityLabel={p.label}
        class={`flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} rounded-full bg-popover`}
        style={{boxShadow:softShadow()}}>
        <Spinner size={14} intensity="strong" ink={statusToneColor(p.tone??'muted')}/>
        <Text class={`${typeClass.caption} font-medium text-foreground`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{p.label}</Text>
      </View>
    </View>
  </View>;
}

/** Tracks visibility transitions for RemoteStatusPill and fires onEnter when shown. */
export function bindRemoteStatusEnter(
  remote:(()=>({name:string;status:string;tone:SemanticTone}|undefined))|undefined,
  onEnter:()=>void
){
  const info=()=>remote?.();
  const visible=()=>!!info() && info()!.status!=='已加密连接';
  const connecting=()=>!!info()?.status.startsWith('正在');
  let wasVisible=false;
  effect(()=>{
    const shown=visible();
    const entered=shown && !wasVisible;
    wasVisible=shown;
    if(entered)onEnter();
  });
  return {info,visible,connecting};
}

/** Props for RemoteStatusPill. */
export interface RemoteStatusPillProps{
  remote?:()=>{name:string;status:string;tone:SemanticTone};
  onPress?:()=>void;
}

/** Compact header pill reporting degraded or connecting remote PC status. */
export function RemoteStatusPill(p:RemoteStatusPillProps){
  const enter=createMotion();
  const {info,visible,connecting}=bindRemoteStatusEnter(
    ()=>p.remote?.(),
    ()=>{if(!reduceMotion())void enter.play({...motions.fadeInDown,spring:spring.snappy});}
  );
  const touch=mobileTouchSize();
  const pillHitSlop=()=>{
    if(!touch)return {top:6,bottom:6,left:2,right:2};
    const y=Math.max(6,Math.ceil((touch-28)/2));
    return {top:y,bottom:y,left:2,right:2};
  };
  const label=()=>(info()?.name?info()!.name+' · ':'')+(info()?.status??'');
  const pill=()=><View accessibilityLiveRegion="polite" accessibilityLabel={p.onPress?undefined:label()}
    class={`flex-row items-center ${layoutSpace.tightGap} px-3 rounded-full bg-secondary/90`}
    style={{minHeight:28,maxWidth:Math.round(132*textScale())}}>
    <If when={connecting()} else={<StatusDot tone={info()?.tone??'muted'}/>}>
      <Spinner size={13} ink={statusToneColor(info()?.tone??'primary')}/>
    </If>
    <Text class={`${typeClass.caption} font-medium`}
      classList={{'text-foreground':connecting(),'text-muted-foreground':!connecting()}}
      style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
      {info()?.status==='正在连接'?'连接中':info()?.status==='正在重连'?'重连中':info()?.status??''}
    </Text>
  </View>;
  return <If when={visible()}>
    <View class="shrink-0" style={enter.style}>
      <If when={!!p.onPress} else={pill()}>
        <Button accessibilityLabel={label()} accessibilityHint="打开远程访问设置" hitSlop={pillHitSlop()}
          onPress={p.onPress}
          class={'rounded-full hover:opacity-85 active:opacity-75 '+focusRingClass}
          activeStyle={pressScale()}
          style={pressTransition()}>
          {pill()}
        </Button>
      </If>
    </View>
  </If>;
}

/** Delays revealing a loading state until active stays true for delayMs, resetting immediately when inactive or disposed. */
export function createDelayedReveal(active:()=>boolean,delayMs=150):()=>boolean{
  const delay=Number.isFinite(delayMs)?Math.max(0,delayMs):150;
  const isActive=computed(()=>!!active());
  const revealed=linkedSignal(()=>isActive() && delay===0);
  let timer:ReturnType<typeof setTimeout>|undefined;
  let disposed=false;
  function clearTimer(){
    if(timer!==undefined){
      clearTimeout(timer);
      timer=undefined;
    }
  }
  cleanup(()=>{
    disposed=true;
    clearTimer();
  });
  if(delay>0){
    effect(()=>{
      const on=isActive();
      clearTimer();
      if(!on)return;
      timer=setTimeout(()=>{
        timer=undefined;
        if(!disposed && untracked(isActive)){
          revealed.set(true);
        }
      },delay);
      return clearTimer;
    });
  }
  return ()=>{
    const shown=revealed();
    return !disposed && isActive() && shown;
  };
}

/** Props for SkeletonBlock. */
export interface SkeletonBlockProps{
  class?:string;
  width?:number|`${number}%`;
  height:number;
  radius?:number;
  style?:ViewStyle;
  testID?:string;
}

function skeletonBlockClass(p:SkeletonBlockProps):string{
  const autoFullWidth=p.width===undefined
    && p.style?.width===undefined
    && p.style?.flex===undefined
    && p.style?.flexGrow===undefined
    && !/\b(w-|flex-1\b|flex-auto\b|grow\b|flex-grow\b)/.test(p.class??'');
  return 'bg-muted/65'+(autoFullWidth?' w-full':'')+(p.class?' '+p.class:'');
}

function skeletonBlockStyle(p:SkeletonBlockProps):ViewStyle{
  return {
    ...(p.width!==undefined?{width:p.width}:{}),
    height:p.height,
    borderRadius:p.radius??radius.sm
  };
}

function SkeletonPulse(p:SkeletonBlockProps){
  const phase=createAuroraPhase(()=>auroraMotion.running,{initial:0,frameRate:30});
  const opacity=phase.interpolate({inputRange:[0,0.5,1],outputRange:[1,0.5,1],easing:'easeInOut'});
  return <View testID={p.testID} accessible={false} importantForAccessibility="no-hide-descendants" accessibilityElementsHidden
    class={skeletonBlockClass(p)}
    style={{...skeletonBlockStyle(p),opacity,...p.style}}/>;
}

/** Theme-aligned placeholder block that stays static under reduceMotion() and gently pulses while active. */
export function SkeletonBlock(p:SkeletonBlockProps){
  return <If when={!reduceMotion()} else={
    <View testID={p.testID} accessible={false} importantForAccessibility="no-hide-descendants" accessibilityElementsHidden
      class={skeletonBlockClass(p)}
      style={{...skeletonBlockStyle(p),...p.style}}/>
  }>
    <SkeletonPulse class={p.class} width={p.width} height={p.height} radius={p.radius} style={p.style} testID={p.testID}/>
  </If>;
}

/** Supported action button variants for EmptyState. */
export type EmptyStateActionVariant='primary'|'secondary'|'tonal'|'ghost';

/** Props for EmptyState. */
export interface EmptyStateProps{
  title:string;
  headingLevel?:number;
  description?:string;
  icon?:SymbolName;
  actionLabel?:string;
  onAction?:()=>void;
  actionVariant?:EmptyStateActionVariant;
  actionBusy?:boolean;
  actionDisabled?:boolean;
  compact?:boolean;
  align?:'center'|'start';
  class?:string;
  style?:ViewStyle;
  testID?:string;
}

/** Structured empty state with short heading, optional guidance caption, icon, and nearby action. */
export function EmptyState(p:EmptyStateProps){
  const centered=()=>(p.align??'center')==='center';
  const containerClass=()=>{
    const hasPx=!!p.class && /\b(p-|px-)/.test(p.class);
    const hasPy=!!p.class && /\b(p-|py-)/.test(p.class);
    const px=hasPx?'':(p.compact?'px-4':'px-6');
    const py=hasPy?'':(p.compact?'py-4':'py-6');
    const gap=p.compact?layoutSpace.inlineGap:layoutSpace.cardGap;
    const align=centered()?'items-center justify-center':'items-start';
    return [px,py,gap,align,p.class].filter(Boolean).join(' ');
  };
  return <View testID={p.testID} class={containerClass()} style={{minWidth:0,...p.style}}>
    <If when={p.icon}>{icon=><View accessible={false} class="shrink-0">
      <Glyph name={icon()} size={p.compact?20:24} tone="muted" animate={false}/>
    </View>}</If>
    <View class={layoutSpace.tightGap+(centered()?' items-center':' items-start')}
      style={{maxWidth:'100%',minWidth:0}}>
      <Text role="header" accessibilityLevel={p.headingLevel??3} class={headingClass+(centered()?' text-center':'')}
        style={{minWidth:0,maxWidth:centered()?360:'100%'}}>
        {p.title}
      </Text>
      <If when={p.description}>{desc=><Text class={captionClass+(centered()?' text-center':'')}
        style={{minWidth:0,maxWidth:centered()?360:'100%'}}>
        {desc()}
      </Text>}</If>
    </View>
    <If when={!!p.actionLabel && !!p.onAction}>
      <View style={p.compact?undefined:{paddingTop:space.xs}}>
        <Action
          label={p.actionLabel??''}
          variant={p.actionVariant??'secondary'}
          size={p.compact && platform.desktop?'sm':'md'}
          touch={!platform.desktop}
          centered={centered()}
          busy={p.actionBusy}
          disabled={p.actionDisabled}
          onPress={()=>p.onAction?.()}/>
      </View>
    </If>
  </View>;
}
