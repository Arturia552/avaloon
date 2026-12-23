import {colorScheme,fontScale,LayoutAnimation,platform,reduceMotion,token,type BoxShadowLayer,type ViewStyle} from 'nsh';
import {Haptics,isAvailable as mobileAvailable,type HapticImpact,type HapticNotification} from 'nsh/mobile';

/** Shared motion duration tokens in milliseconds. */
export const motion={instant:120,fast:180,base:240,slow:360,dismiss:120,reveal:180,move:220,locate:600} as const;
/** Standard ease-out curve for opacity and color transitions. */
export const easeOutCurve='cubic-bezier(0.22, 1, 0.36, 1)' as const;
/** Fast ease-in curve for exit transitions. */
export const exitCurve='cubic-bezier(0.4, 0, 1, 1)' as const;
/** Spring physics presets shared across UI-thread and layout animations. */
export const spring={
  tactile:{stiffness:520,damping:32,mass:0.85},
  snappy:{stiffness:420,damping:30,mass:1},
  fluid:{stiffness:300,damping:28,mass:1},
  gentle:{stiffness:180,damping:24,mass:1.1}
} as const;
export type SpringPreset=keyof typeof spring;
/** NSH CSS spring timing function for overlays and tooltips. */
export const springCurve='spring(420, 30)' as const;
/** NSH CSS spring timing function for tactile press feedback. */
export const springSnappy='spring(520, 32)' as const;
/** NSH CSS spring timing function for fluid sheet and drawer transitions. */
export const springFluid='spring(300, 28)' as const;

const hasMobileHaptics=()=>mobileAvailable && (platform.os==='ios' || platform.os==='android');
/** Triggers light selection haptic feedback on mobile platforms. */
export function hapticSelection(){if(hasMobileHaptics())Haptics.selection();}
/** Triggers impact haptic feedback on mobile platforms. */
export function hapticImpact(weight:HapticImpact='light'){if(hasMobileHaptics())Haptics.impact(weight);}
/** Triggers notification haptic feedback on mobile platforms. */
export function hapticNotify(kind:HapticNotification='success'){if(hasMobileHaptics())Haptics.notification(kind);}

/** 4px-step spacing scale in points. */
export const space={xs:4,sm:8,md:12,lg:16,xl:20,xxl:24,gutter:32} as const;
export type SpaceKey=keyof typeof space;

/** Semantic container and layout spacing Tailwind class presets on the 4px grid. */
export const layoutSpace={
  cardPadDesktop:'p-3',
  cardPadMobile:'p-4',
  cardPad:platform.desktop?'p-3':'p-4',
  cardGap:'gap-3',
  sectionGapDesktop:'gap-3',
  sectionGapMobile:'gap-4',
  sectionGap:platform.desktop?'gap-3':'gap-4',
  rowPad:'px-3 py-2',
  sheetPad:'px-4 pb-4',
  inlineGap:'gap-2',
  tightGap:'gap-1'
} as const;
export type LayoutSpaceKey=keyof typeof layoutSpace;

/** Core chat and workbench layout constants in points. */
export const chatLayout={toolbar:52,inspectorHeader:44,column:780,gutter:space.gutter,groupGap:space.xl,avatar:28,indent:28+space.md} as const;
export const fontScalePercent=()=>Math.round(fontScale()*100);
// Reserve extra layout space for large text without shrinking touch targets.
export const textScale=()=>Math.max(1,fontScale());
/** Platform minimum touch target size on mobile, or undefined on desktop. */
export const mobileTouchSize=()=>platform.desktop?undefined:platform.os==='android'?48:44;
/** Corner radius tokens in points. */
export const radius={sm:6,md:8,control:7,sheet:10,popup:12,dialog:14,composer:18,composerPill:24,composerInner:12,bubble:16} as const;

export type ControlSize='sm'|'md'|'lg';
export type ControlMetric={minHeight:number;iconSize:number;fontSize:number;padX:number;padY:number;radius:number};
/** Semantic status tones used across badges, dots, toasts, and buttons. */
export type SemanticTone='default'|'muted'|'primary'|'lead'|'success'|'warning'|'danger';
/** Extended semantic tones accepted by icon and spinner primitives. */
export type IconTone=SemanticTone|'action'|'action-soft'|'link'|'overlay'|'overlay-muted';

/** Desktop button sizing metrics by control size. */
export const controlMetrics:Record<ControlSize,ControlMetric>={
  sm:{minHeight:26,iconSize:28,fontSize:11,padX:8,padY:3,radius:radius.sm},
  md:{minHeight:32,iconSize:32,fontSize:12,padX:12,padY:4,radius:radius.control},
  lg:{minHeight:38,iconSize:38,fontSize:13,padX:14,padY:6,radius:radius.sheet}
};

/** Mobile button sizing metrics by control size. */
export const mobileControlMetrics:Record<ControlSize,ControlMetric>={
  sm:{minHeight:28,get iconSize(){return mobileTouchSize()??44;},fontSize:12,padX:10,padY:4,radius:radius.control},
  md:{minHeight:36,get iconSize(){return mobileTouchSize()??44;},fontSize:13,padX:12,padY:6,radius:radius.md},
  lg:{get minHeight(){return mobileTouchSize()??44;},get iconSize(){return mobileTouchSize()??44;},fontSize:15,padX:16,padY:10,radius:radius.sheet}
};

const primaryHighlight:BoxShadowLayer={x:0,y:1,blur:0,inset:true,get color(){return color.controlHighlight;}};
/** Resting box shadow for desktop solid primary actions. */
export const primaryShadow:BoxShadowLayer[]=[primaryHighlight,{x:0,y:2,blur:1,get color(){return color.controlShadow;}}];
/** Pressed box shadow for desktop solid primary actions. */
export const primaryPressedShadow:BoxShadowLayer[]=[primaryHighlight];
/** Subtle inset highlight for mobile solid primary actions. */
export const primaryTouchShadow:BoxShadowLayer[]=[{x:0,y:1,blur:0,inset:true,get color(){return color.controlHighlightSubtle;}}];

export type TypeScaleKey='display'|'title'|'heading'|'body'|'label'|'caption'|'micro';
export type TypeMetric={readonly fontSize:number;readonly lineHeight:number;readonly fontWeight?:400|500|600};

// NSH scales fontSize and lineHeight. Only non-text layout needs the rendered height.
export const scaledLineHeight=(metric:TypeMetric)=>Math.round(metric.lineHeight*fontScale());

export const typeScale:Record<TypeScaleKey,TypeMetric>={
  display:platform.desktop?{fontSize:20,lineHeight:28,fontWeight:600}:{fontSize:22,lineHeight:30,fontWeight:600},
  title:platform.desktop?{fontSize:15,lineHeight:22,fontWeight:600}:{fontSize:17,lineHeight:24,fontWeight:600},
  heading:platform.desktop?{fontSize:14,lineHeight:20,fontWeight:600}:{fontSize:15,lineHeight:22,fontWeight:600},
  body:platform.desktop?{fontSize:14,lineHeight:22}:{fontSize:16,lineHeight:24},
  label:platform.desktop?{fontSize:13,lineHeight:18,fontWeight:500}:{fontSize:14,lineHeight:20,fontWeight:500},
  caption:{fontSize:12,lineHeight:16},
  micro:platform.desktop?{fontSize:11,lineHeight:16}:{fontSize:12,lineHeight:16}
};

/** Special-case typography preset for the 6-digit mobile pairing verification code. */
export const pairingCodeType={fontSize:36,lineHeight:48,fontWeight:600} as const;

/** Platform-aware Tailwind typography utility classes matching typeScale (excludes color). */
export const typeClass:Record<TypeScaleKey,string>={
  display:platform.desktop?'text-[20px] leading-[28px] font-semibold':'text-[22px] leading-[30px] font-semibold',
  title:platform.desktop?'text-[15px] leading-[22px] font-semibold':'text-[17px] leading-[24px] font-semibold',
  heading:platform.desktop?'text-sm leading-5 font-semibold':'text-[15px] leading-[22px] font-semibold',
  body:platform.desktop?'text-sm leading-[22px]':'text-base leading-6',
  label:platform.desktop?'text-[13px] leading-[18px] font-medium':'text-sm leading-5 font-medium',
  caption:'text-xs leading-4',
  micro:platform.desktop?'text-[11px] leading-4':'text-xs leading-4'
};

/** Platform-aware typography presets for conversation surfaces, derived from typeScale. */
export const chatType={
  title:typeScale.title,
  body:typeScale.body,
  role:{...typeScale.label,fontWeight:600},
  meta:typeScale.caption
} as const;

export const dialogStyles={
  title:chatType.title,
  description:chatType.meta,
  label:typeScale.label,
  form:{padding:space.xl,gap:space.lg},
  header:{flexDirection:'row',alignItems:'center',justifyContent:'space-between',gap:space.sm,minHeight:chatLayout.toolbar,paddingHorizontal:space.xl},
  body:{paddingHorizontal:space.xl,gap:space.md},
  actions:{flexDirection:'row',flexWrap:'wrap',alignItems:'center',justifyContent:'flex-end',gap:space.sm,paddingTop:space.xs},
  control:{...controlMetrics.md,minHeight:36,fontSize:13,padY:6,radius:radius.md}
} as const;

export const dialogBackdropClass=platform.desktop?'bg-dialog-scrim':'bg-scrim';

/** Configures a spring-driven layout animation unless reduced motion is enabled. */
export function springLayout(preset:SpringPreset='fluid'){
  if(reduceMotion())return;
  const cfg=spring[preset];
  LayoutAnimation.configureNext({
    duration:motion.move,
    update:{type:'spring',...cfg}
  });
}

/** Configures a spring layout transition on wide layouts when motion is enabled. */
export function transitionLayout(wide:boolean,duration:number=motion.reveal){
  if(wide && !reduceMotion()){
    const cfg=duration>=motion.move?spring.fluid:spring.snappy;
    LayoutAnimation.configureNext({
      duration,
      update:{type:'spring',...cfg}
    });
  }
}

/** Reactive accessors for semantic color tokens defined in shared/theme.json. */
export const color={
  get rail(){return token('sidebar');},
  get canvas(){return token('background');},
  get paper(){return token('card');},
  get popover(){return token('popover');},
  get ink(){return token('foreground');},
  get muted(){return token('muted-foreground');},
  get line(){return token('border');},
  get inputLine(){return token('input');},
  get focus(){return token('ring');},
  get link(){return token('link');},
  get linkHover(){return token('link-hover');},
  get source(){return token('secondary');},
  get hit(){return token('hit');},
  get accent(){return token('primary');},
  get primaryInk(){return token('primary-foreground');},
  get primaryHover(){return token('primary-hover');},
  get primaryActive(){return token('primary-active');},
  get action(){return token('action');},
  get actionInk(){return token('action-foreground');},
  get actionHover(){return token('action-hover');},
  get actionActive(){return token('action-active');},
  get actionSoft(){return token('action-soft');},
  get actionSoftInk(){return token('action-soft-foreground');},
  get actionSoftHover(){return token('action-soft-hover');},
  get actionSoftActive(){return token('action-soft-active');},
  get selected(){return token('accent');},
  get tint(){return token('muted');},
  get success(){return token('success');},
  get waiting(){return token('warning');},
  get error(){return token('destructive');},
  get dotSuccess(){return token('dot-success');},
  get dotWarning(){return token('dot-warning');},
  get dotDanger(){return token('dot-danger');},
  get userBubble(){return token('user-bubble');},
  get leadAvatar(){return token('lead-avatar');},
  get leadInk(){return token('lead-ink');},
  get taskAvatar(){return token('task-avatar');},
  get taskInk(){return token('task-ink');},
  get scrim(){return token('scrim');},
  get shadowSoft(){return token('shadow-soft');},
  get shadowElevated(){return token('shadow-elevated');},
  get shadowElevatedTight(){return token('shadow-elevated-tight');},
  get shadowDialog(){return token('shadow-dialog');},
  get controlHighlight(){return token('control-highlight');},
  get controlHighlightSubtle(){return token('control-highlight-subtle');},
  get controlShadow(){return token('control-shadow');},
  get controlTrack(){return token('control-track');},
  get controlThumb(){return token('control-thumb');},
  get surfaceHighlight(){return token('surface-highlight');},
  get surfaceHairline(){return token('surface-hairline');},
  get surfaceHairlineStrong(){return token('surface-hairline-strong');},
  get surfaceSubtle(){return token('surface-subtle');},
  get surfaceElevated(){return token('surface-elevated');},
  get glassTint(){return token('glass-tint');},
  get glassTintSelected(){return token('glass-tint-selected');},
  get glassSurface(){return token('glass-surface');},
  get glassSurfaceStrong(){return token('glass-surface-strong');},
  get glassSurfaceMuted(){return token('glass-surface-muted');},
  get glassSurfaceSelected(){return token('glass-surface-selected');},
  get glassBorder(){return token('glass-border');},
  get glassBackdrop(){return token('glass-backdrop');},
  get drawerBackdrop(){return token('drawer-backdrop');},
  get tintAccent(){return token('tint-accent');},
  get tintAccentHover(){return token('tint-accent-hover');},
  get tintAccentActive(){return token('tint-accent-active');},
  get tintAccentSubtle(){return token('tint-accent-subtle');},
  get tintAccentBorder(){return token('tint-accent-border');},
  get tintAccentBorderStrong(){return token('tint-accent-border-strong');},
  get tintInfo(){return token('tint-info');},
  get tintInfoSubtle(){return token('tint-info-subtle');},
  get tintSuccess(){return token('tint-success');},
  get tintSuccessHover(){return token('tint-success-hover');},
  get tintSuccessActive(){return token('tint-success-active');},
  get tintSuccessSubtle(){return token('tint-success-subtle');},
  get tintSuccessBorder(){return token('tint-success-border');},
  get tintSuccessBorderStrong(){return token('tint-success-border-strong');},
  get tintWarning(){return token('tint-warning');},
  get tintWarningHover(){return token('tint-warning-hover');},
  get tintWarningActive(){return token('tint-warning-active');},
  get tintWarningSubtle(){return token('tint-warning-subtle');},
  get tintWarningBorder(){return token('tint-warning-border');},
  get tintWarningBorderStrong(){return token('tint-warning-border-strong');},
  get tintDanger(){return token('tint-danger');},
  get tintDangerBorder(){return token('tint-danger-border');},
  get tintNeutral(){return token('tint-neutral');},
  get tintNeutralHover(){return token('tint-neutral-hover');},
  get tintNeutralActive(){return token('tint-neutral-active');},
  get tintNeutralSubtle(){return token('tint-neutral-subtle');},
  get tintNeutralBorder(){return token('tint-neutral-border');},
  get tintNeutralBorderStrong(){return token('tint-neutral-border-strong');},
  get bubbleSurfaceStart(){return token('bubble-surface-start');},
  get bubbleSurfaceEnd(){return token('bubble-surface-end');},
  get avatarLeadStart(){return token('avatar-lead-start');},
  get avatarLeadEnd(){return token('avatar-lead-end');},
  get avatarLeadRing(){return token('avatar-lead-ring');},
  get avatarTaskStart(){return token('avatar-task-start');},
  get avatarTaskEnd(){return token('avatar-task-end');},
  get avatarTaskRing(){return token('avatar-task-ring');},
  get prismPrimary(){return token('prism-primary');},
  get prismSecondary(){return token('prism-secondary');},
  get prismTertiary(){return token('prism-tertiary');},
  get prismHighlight(){return token('prism-highlight');},
  get prismHighlightSuccess(){return token('prism-highlight-success');},
  get mediaBackdrop(){return token('media-backdrop');},
  get mediaScrim(){return token('media-scrim');},
  get mediaOverlaySurface(){return token('media-overlay-surface');},
  get mediaOverlayControl(){return token('media-overlay-control');},
  get mediaOverlayBorder(){return token('media-overlay-border');},
  get mediaOverlayInk(){return token('media-overlay-foreground');},
  get mediaOverlayMuted(){return token('media-overlay-muted');},
  get mediaTileSurface(){return token('media-tile-surface');},
  get mediaTileBorder(){return token('media-tile-border');},
  get mediaOverflowScrim(){return token('media-overflow-scrim');},
  get codeInlineSurface(){return token('code-inline-surface');},
  get codeBlockSurface(){return token('code-block-surface');},
  get codeBlockBorder(){return token('code-block-border');},
  get brandInk(){return token('brand-ink');},
  get brandMint(){return token('brand-mint');},
  get brandMintSecondary(){return token('brand-mint-secondary');},
  get brandBackdrop(){return token('brand-backdrop');}
};

/** Applies an opacity in [0, 1] to a resolved theme token color, returning #rrggbbaa. */
export function withAlpha(colorValue:string,alpha:number):string{
  const aa=Math.round(Math.max(0,Math.min(1,alpha))*255).toString(16).padStart(2,'0');
  const s=colorValue.trim();
  if(s.startsWith('#')){
    const hex=s.slice(1);
    if(hex.length===3 || hex.length===4){
      return `#${hex[0]}${hex[0]}${hex[1]}${hex[1]}${hex[2]}${hex[2]}${aa}`;
    }
    if(hex.length===6 || hex.length===8){
      return `#${hex.slice(0,6)}${aa}`;
    }
  }
  const open=s.indexOf('('),close=s.indexOf(')',open+1);
  if(open>0 && close>open){
    const parts=s.slice(open+1,close).split(',').map(v=>Number.parseFloat(v.trim()));
    if(parts.length>=3 && parts.slice(0,3).every(Number.isFinite)){
      const ch=(n:number)=>Math.max(0,Math.min(255,Math.round(n))).toString(16).padStart(2,'0');
      return `#${ch(parts[0])}${ch(parts[1])}${ch(parts[2])}${aa}`;
    }
  }
  return colorValue;
}

/** Resolves a semantic icon or text tone to its reactive theme color string. */
export function toneColor(tone:IconTone='default'):string{
  switch(tone){
    case 'muted':return color.muted;
    case 'primary':return color.primaryInk;
    case 'action':return color.actionInk;
    case 'action-soft':return color.actionSoftInk;
    case 'lead':return color.leadInk;
    case 'link':return color.link;
    case 'success':return color.success;
    case 'warning':return color.waiting;
    case 'danger':return color.error;
    case 'overlay':return color.mediaOverlayInk;
    case 'overlay-muted':return color.mediaOverlayMuted;
    default:return color.ink;
  }
}

/** Resolves a semantic status tone on neutral surfaces to its readable foreground or stroke color. */
export function statusToneColor(tone:SemanticTone='default'):string{
  switch(tone){
    case 'muted':return color.muted;
    case 'primary':return color.accent;
    case 'lead':return color.leadInk;
    case 'success':return color.success;
    case 'warning':return color.waiting;
    case 'danger':return color.error;
    default:return color.ink;
  }
}

/** Resolves a semantic status tone to its dot core and breathing-halo color in light and dark themes. */
export function dotToneColor(tone:SemanticTone='default'):string{
  switch(tone){
    case 'muted':return color.muted;
    case 'primary':return color.accent;
    case 'lead':return color.leadInk;
    case 'success':return color.dotSuccess;
    case 'warning':return color.dotWarning;
    case 'danger':return color.dotDanger;
    default:return color.ink;
  }
}

/** Maps a semantic status tone to its text utility class on neutral surfaces. */
export function toneTextClass(tone:SemanticTone='default'):string{
  switch(tone){
    case 'muted':return 'text-muted-foreground';
    case 'primary':return 'text-primary';
    case 'lead':return 'text-lead-ink';
    case 'success':return 'text-success';
    case 'warning':return 'text-warning';
    case 'danger':return 'text-destructive';
    default:return 'text-foreground';
  }
}

/** Maps a semantic status tone to its background utility class. */
export function toneBgClass(tone:SemanticTone='default'):string{
  switch(tone){
    case 'muted':return 'bg-muted-foreground';
    case 'primary':return 'bg-primary';
    case 'lead':return 'bg-lead-ink';
    case 'success':return 'bg-dot-success';
    case 'warning':return 'bg-dot-warning';
    case 'danger':return 'bg-dot-danger';
    default:return 'bg-foreground';
  }
}

/** Standard keyboard focus-visible outline utility classes. */
export const focusRingClass='focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-ring';
/** Shared metrics and token names for text-only action controls. */
export const textAction={
  layout:{gap:6,paddingHorizontal:8,paddingVertical:2,borderRadius:radius.sm},
  minHeight:28,arrowSize:14,fontWeight:500,selectedWeight:600,
  ink:{link:'link',neutral:'muted-foreground',selected:'foreground',danger:'destructive',disabled:'muted-foreground'},
  linkHover:'group-hover:text-link-hover',
  linkSurface:'hover:bg-hit/75 active:bg-hit selected:bg-hit',
  neutralSurface:'hover:bg-accent active:bg-accent selected:bg-card'
} as const;
/** Card sheet container utility classes. */
export const sheetClass=`bg-card rounded-[10px] ${layoutSpace.cardPadMobile}`;
/** Secondary caption text utility classes. */
export const captionClass=`${typeClass.caption} text-muted-foreground`;
/** Platform-aware section heading text utility classes. */
export const headingClass=`${typeClass.heading} text-foreground`;

/** Tabular numerals text style. */
export const tabular={fontVariant:['tabular-nums' as const]};
/** Platform monospace font family name for code views and editors. */
export const codeFontFamily=platform.os==='android'?'monospace':platform.os==='ios'?'Menlo':'Consolas';
/** Monospace selectable text style. */
export const codeFont={fontFamily:codeFontFamily,userSelect:'text' as const};
/** Monospace text style with reactive foreground ink. */
export const mono={...codeFont,fontSize:13,get color(){return color.ink;}};

/** Formats a millisecond duration into a compact human-readable label. */
export function formatDuration(ms:number,live=false):string{
  if(ms<=0)return live?'0 s':'0 ms';
  if(ms<1000)return live?'0 s':Math.round(ms)+' ms';
  const sec=Math.floor(ms/1000);
  if(sec<60)return live?sec+' s':(ms/1000).toFixed(ms<10000?1:0)+' s';
  const min=Math.floor(sec/60),rem=sec%60;
  return rem?`${min}m ${rem}s`:`${min}m`;
}

type MessageTimeParts={year:string;month:string;day:string;hour:string;minute:string};
const messageTimeFormatters=new Map<string,Intl.DateTimeFormat|null>();

function getMessageTimeFormatter(timeZone:string):Intl.DateTimeFormat|null{
  if(messageTimeFormatters.has(timeZone))return messageTimeFormatters.get(timeZone)!;
  let fmt:Intl.DateTimeFormat|null=null;
  if(typeof Intl!=='undefined' && typeof Intl.DateTimeFormat==='function'){
    try{
      const candidate=new Intl.DateTimeFormat('en-US',{
        timeZone,
        year:'numeric',
        month:'2-digit',
        day:'2-digit',
        hour:'2-digit',
        minute:'2-digit',
        hourCycle:'h23'
      });
      if(typeof candidate.formatToParts==='function')fmt=candidate;
    }catch{
      fmt=null;
    }
  }
  if(messageTimeFormatters.size>=16)messageTimeFormatters.clear();
  messageTimeFormatters.set(timeZone,fmt);
  return fmt;
}

function localMessageTimeParts(ms:number):MessageTimeParts{
  const d=new Date(ms);
  return {
    year:String(d.getFullYear()).padStart(4,'0'),
    month:String(d.getMonth()+1).padStart(2,'0'),
    day:String(d.getDate()).padStart(2,'0'),
    hour:String(d.getHours()).padStart(2,'0'),
    minute:String(d.getMinutes()).padStart(2,'0')
  };
}

function zonedMessageTimeParts(ms:number,fmt:Intl.DateTimeFormat):MessageTimeParts|null{
  try{
    let year='',month='',day='',hour='',minute='';
    for(const part of fmt.formatToParts(new Date(ms))){
      if(part.type==='year')year=part.value;
      else if(part.type==='month')month=part.value;
      else if(part.type==='day')day=part.value;
      else if(part.type==='hour')hour=part.value;
      else if(part.type==='minute')minute=part.value;
    }
    if(!year || !month || !day || !hour || !minute)return null;
    if(hour==='24')hour='00';
    return {
      year:year.padStart(4,'0'),
      month:month.padStart(2,'0'),
      day:day.padStart(2,'0'),
      hour:hour.padStart(2,'0'),
      minute:minute.padStart(2,'0')
    };
  }catch{
    return null;
  }
}

/** Formats a message timestamp relative to today in the local or given time zone. */
export function formatMessageTime(ms:number,nowMs:number=Date.now(),timeZone?:string):string{
  if(!Number.isFinite(ms) || Number.isNaN(new Date(ms).getTime()))return '';
  const refMs=Number.isFinite(nowMs) && !Number.isNaN(new Date(nowMs).getTime())?nowMs:Date.now();
  const tz=typeof timeZone==='string'?timeZone.trim():'';
  const fmt=tz?getMessageTimeFormatter(tz):null;
  const zonedTarget=fmt?zonedMessageTimeParts(ms,fmt):null;
  const zonedNow=zonedTarget && fmt?zonedMessageTimeParts(refMs,fmt):null;
  const target=zonedTarget && zonedNow?zonedTarget:localMessageTimeParts(ms);
  const now=zonedTarget && zonedNow?zonedNow:localMessageTimeParts(refMs);
  if(target.year===now.year && target.month===now.month && target.day===now.day){
    return `${target.hour}:${target.minute}`;
  }
  if(target.year===now.year){
    return `${target.month}-${target.day} ${target.hour}:${target.minute}`;
  }
  return `${target.year}-${target.month}-${target.day} ${target.hour}:${target.minute}`;
}

function diffusedShadow(level:'subtle'|'card'|'island'|'elevated'='card'):BoxShadowLayer[]{
  const dark=colorScheme()==='dark';
  if(level==='subtle'){
    return [{x:0,y:1,blur:4,color:withAlpha(color.shadowSoft,dark?0.18:0.04)}];
  }
  if(level==='card'){
    return [{x:0,y:2,blur:10,color:withAlpha(color.shadowSoft,dark?0.20:0.045)}];
  }
  if(level==='elevated'){
    return [{x:0,y:4,blur:16,color:withAlpha(color.shadowElevated,dark?0.28:0.08)}];
  }
  return [{x:0,y:2,blur:12,color:withAlpha(color.shadowSoft,dark?0.22:0.055)}];
}

/** Subtle elevation shadow for inline cards and pills. */
export function softShadow():BoxShadowLayer[]{
  if(isMobilePlatform()){
    return diffusedShadow('card');
  }
  const dark=colorScheme()==='dark';
  return [
    {x:0,y:2,blur:12,color:withAlpha(color.shadowSoft,dark?0.22:0.055)},
    {x:0,y:0,blur:1,color:withAlpha(color.surfaceHairline,dark?0.12:0.09)}
  ];
}

/** Elevated shadow for popovers, menus, and sheets. */
export function elevatedShadow():BoxShadowLayer[]{
  if(isMobilePlatform()){
    return [{x:0,y:4,blur:14,color:color.shadowElevated}];
  }
  const dark=colorScheme()==='dark';
  return [
    {x:0,y:8,blur:24,color:withAlpha(color.shadowElevated,dark?0.34:0.08)},
    {x:0,y:1,blur:4,color:withAlpha(color.shadowElevatedTight,dark?0.18:0.04)}
  ];
}

/** Modal dialog elevation shadow. */
export function dialogShadow():BoxShadowLayer[]{
  if(isMobilePlatform()){
    return [{x:0,y:8,blur:20,color:color.shadowDialog}];
  }
  const dark=colorScheme()==='dark';
  return [
    {x:0,y:12,blur:32,color:withAlpha(color.shadowDialog,dark?0.42:0.11)},
    {x:0,y:2,blur:8,color:withAlpha(color.shadowElevatedTight,dark?0.20:0.045)}
  ];
}

/** Base surface style for floating popovers and overlays. */
export function popupSurface(extra?:ViewStyle):ViewStyle{
  return {
    padding:6,
    borderRadius:radius.popup,
    backgroundColor:color.popover,
    ...(!isMobilePlatform()?{borderWidth:1,borderColor:color.surfaceHairline}:{}),
    boxShadow:elevatedShadow(),
    ...(!reduceMotion()?{transitionProperty:'opacity, transform',transitionTimingFunction:springCurve}:{}),
    ...extra
  };
}

/** Surface style for desktop menus and mobile bottom action sheets. */
export function menuSurface(minWidth:number):ViewStyle{
  return popupSurface({minWidth,...(!platform.desktop && {
    backgroundColor:color.paper,
    borderTopLeftRadius:24,
    borderTopRightRadius:24,
    borderBottomLeftRadius:0,
    borderBottomRightRadius:0,
    paddingTop:8,
    paddingLeft:'calc(env(safe-area-inset-left) + 12px)',
    paddingRight:'calc(env(safe-area-inset-right) + 12px)',
    paddingBottom:'calc(env(safe-area-inset-bottom) + 14px)'
  })});
}

/** Card surface style for modal dialogs. */
export function dialogSurface(extra?:ViewStyle):ViewStyle{
  const desktop=!isMobilePlatform();
  const dark=desktop && colorScheme()==='dark';
  return {
    maxWidth:'100%',
    backgroundColor:desktop?color.surfaceSubtle:color.paper,
    borderRadius:radius.dialog,
    ...(desktop && {borderWidth:1,borderColor:color.surfaceHairlineStrong}),
    boxShadow:desktop
      ? [{x:0,y:1,blur:0,inset:true,color:withAlpha(color.surfaceHighlight,dark?0.06:0.78)},...dialogShadow()]
      : dialogShadow(),
    ...extra
  };
}

/** Entrance/exit transform style anchored to a popup edge. */
export function popupEdgeStyle(from:'top'|'bottom'|'left'|'right'='bottom'):ViewStyle|undefined{
  if(reduceMotion())return undefined;
  const shift=from==='top'?{translateY:-8}:from==='bottom'?{translateY:8}:from==='left'?{translateX:-8}:{translateX:8};
  return {opacity:0,transform:[{scale:0.95},shift]};
}

/** Interactive press transition style honoring reduced motion. */
export function pressTransition(icon=false):ViewStyle{
  return reduceMotion()?{}:{
    transitionProperty:platform.desktop?'transform, background-color, border-color, box-shadow':'transform, background-color',
    transitionDuration:icon?motion.instant:motion.fast,
    transitionTimingFunction:springSnappy
  };
}

/** Interactive press scale style honoring reduced motion. */
export function pressScale(icon=false):ViewStyle{
  return platform.desktop || reduceMotion()?{}:{transform:[{scale:icon?0.94:0.97}]};
}

/** Gradient fill style for outgoing user message bubbles. */
export function userBubbleSurface():ViewStyle{
  return {
    backgroundImage:`linear-gradient(135deg, ${color.bubbleSurfaceStart} 0%, ${color.bubbleSurfaceEnd} 100%)`
  };
}

/** Returns true when running on iOS or Android. */
export function isMobilePlatform():boolean{
  return platform.os==='ios' || platform.os==='android';
}

function parseMajorVersion(value:unknown):number|null{
  if(typeof value==='number')return Number.isFinite(value)?Math.floor(value):null;
  if(typeof value==='string'){
    const match=/(\d+)/.exec(value);
    return match?Number.parseInt(match[1],10):null;
  }
  if(value && typeof value==='object' && 'major' in value){
    return parseMajorVersion((value as {major?:unknown}).major);
  }
  return null;
}

/** Returns true on iOS versions supporting native Liquid Glass materials. */
export function supportsLiquidGlass():boolean{
  if(platform.os!=='ios')return false;
  const info=platform as unknown as Record<string,unknown>;
  if(typeof info.liquidGlass==='boolean')return info.liquidGlass;
  if(typeof info.supportsLiquidGlass==='boolean')return info.supportsLiquidGlass;
  if(typeof info.glass==='boolean')return info.glass;
  const major=
    parseMajorVersion(info.osVersion)
    ?? parseMajorVersion(info.version)
    ?? parseMajorVersion(info.systemVersion)
    ?? parseMajorVersion(info.majorVersion);
  return major===null || major>=26;
}

/** Returns true on platforms where CSS backdrop masks render cleanly. */
export function supportsBackdropMask():boolean{
  return platform.os!=='android' && platform.os!=='windows' && platform.os!=='linux';
}

/** Returns true on desktop platforms supporting masked backdrop blur. */
export function supportsDesktopBackdropBlur():boolean{
  return !isMobilePlatform() && supportsBackdropMask();
}

function nativeLiquidGlassStyle(variant:MobileGlassEffectVariant,tintColor:string):ViewStyle{
  return supportsLiquidGlass()?{glassEffect:variant,glassTintColor:tintColor}:{};
}

export const mobileFloatingHeaderPadTop=6;
export const mobileFloatingHeaderPadBottom=8;
export const mobileFloatingHeaderFadeTail=16;

/** Computes the total height of the mobile floating header bar. */
export function mobileFloatingHeaderHeight():number{
  return Math.max(chatLayout.toolbar,(mobileTouchSize()??44)+mobileFloatingHeaderPadTop+mobileFloatingHeaderPadBottom);
}

/** Computes top scroll offset below the mobile floating header bar. */
export function mobileFloatingHeaderOffset(topInset:number):number{
  return topInset+mobileFloatingHeaderHeight();
}

/** Translucent fading backdrop behind the mobile floating header. */
export function mobileHeaderBackdropSurface():ViewStyle{
  const base=color.canvas;
  if(!supportsBackdropMask()){
    return {
      backgroundImage:`linear-gradient(180deg, ${withAlpha(base,0.98)} 0%, ${withAlpha(base,0.94)} 56%, ${withAlpha(base,0.76)} 72%, ${withAlpha(base,0.38)} 85%, ${withAlpha(base,0.10)} 94%, ${withAlpha(base,0)} 100%)`
    };
  }
  const style:ViewStyle & {maskImage?:string}={
    backgroundImage:`linear-gradient(180deg, ${withAlpha(base,0.92)} 0%, ${withAlpha(base,0.80)} 56%, ${withAlpha(base,0.42)} 80%, ${withAlpha(base,0)} 100%)`,
    backdropFilter:'blur(8px)',
    // Alpha-only CSS mask; RGB channels are ignored by NSH maskImage.
    maskImage:'linear-gradient(180deg, rgba(0, 0, 0, 1) 0%, rgba(0, 0, 0, 0.96) 54%, rgba(0, 0, 0, 0.60) 76%, rgba(0, 0, 0, 0.16) 90%, rgba(0, 0, 0, 0) 100%)'
  };
  return style;
}

/** Glass pill island surface for mobile floating header controls. */
export function mobileHeaderIslandSurface():ViewStyle{
  const glass=supportsLiquidGlass();
  return {
    ...nativeLiquidGlassStyle('regular',color.glassTint),
    backgroundColor:withAlpha(color.glassSurface,glass?0.78:0.89),
    backgroundImage:`linear-gradient(180deg, ${withAlpha(color.glassSurfaceStrong,glass?0.88:0.94)} 0%, ${withAlpha(color.glassSurfaceMuted,glass?0.75:0.87)} 100%)`,
    borderWidth:1,
    borderColor:color.glassBorder,
    boxShadow:diffusedShadow('island')
  };
}

export type MobileGlassSurfaceVariant='sidebar'|'card';
export type MobileGlassEffectVariant='regular'|'clear';
export type MobileGlassCardTone='default'|'muted'|'accent'|'danger';
export type MobileMinimalCardTone='default'|'muted'|'danger';

export const mobileGlassTopFadeTail=mobileFloatingHeaderFadeTail;
export const mobileGlassBottomPadTop=8;
export const mobileGlassBottomPadBottom=10;
export const mobileGlassBottomFadeTail=20;

/** Returns the mobile glass header height. */
export function mobileGlassHeaderHeight():number{
  return mobileFloatingHeaderHeight();
}

/** Returns the mobile glass bottom bar height. */
export function mobileGlassBottomBarHeight():number{
  return Math.max(chatLayout.toolbar,(mobileTouchSize()??44)+mobileGlassBottomPadTop+mobileGlassBottomPadBottom);
}

/** Computes top scroll content inset for mobile glass drawers. */
export function mobileGlassTopOffset(topInset:number,extra=0):number{
  return mobileFloatingHeaderOffset(topInset)+extra;
}

/** Computes bottom scroll content inset for mobile glass drawers. */
export function mobileGlassBottomOffset(bottomInset:number,hasBottomBar=false,extra=0):number{
  return bottomInset+(hasBottomBar?mobileGlassBottomBarHeight():0)+extra;
}

/** Frosted full-screen panel surface for mobile glass sheets. */
export function mobileGlassPanelSurface(options?:{variant?:MobileGlassSurfaceVariant}):ViewStyle{
  const card=options?.variant==='card';
  const base=card?color.canvas:color.rail;
  const hi=card?color.surfaceElevated:color.surfaceSubtle;
  return {
    backgroundColor:withAlpha(base,card?0.75:0.73),
    backgroundImage:`linear-gradient(180deg, ${withAlpha(hi,0.80)} 0%, ${withAlpha(base,0.72)} 52%, ${withAlpha(base,0.78)} 100%)`
  };
}

/** Subtle backdrop scrim behind mobile glass sheets. */
export function mobileGlassBackdropSurface():ViewStyle{
  return {
    backgroundColor:color.glassBackdrop
  };
}

/** Translucent backdrop surface behind mobile edge drawers. */
export function mobileDrawerBackdropSurface(_scheme?:'light'|'dark'):ViewStyle{
  return {
    backgroundColor:color.drawerBackdrop
  };
}

/** Top or bottom fading glass scrim mask for mobile drawers. */
export function mobileGlassEdgeMask(edge:'top'|'bottom',options?:{variant?:MobileGlassSurfaceVariant}):ViewStyle{
  const base=options?.variant==='card'?color.canvas:color.rail;
  const angle=edge==='top'?'180deg':'0deg';
  if(!supportsBackdropMask()){
    return {
      backgroundImage:`linear-gradient(${angle}, ${withAlpha(base,0.96)} 0%, ${withAlpha(base,0.88)} 54%, ${withAlpha(base,0.58)} 74%, ${withAlpha(base,0.22)} 88%, ${withAlpha(base,0)} 100%)`
    };
  }
  return {
    backgroundImage:`linear-gradient(${angle}, ${withAlpha(base,0.88)} 0%, ${withAlpha(base,0.72)} 52%, ${withAlpha(base,0.34)} 78%, ${withAlpha(base,0)} 100%)`,
    backdropFilter:'blur(8px)',
    // Alpha-only CSS mask; RGB channels are ignored by NSH maskImage.
    maskImage:`linear-gradient(${angle}, rgba(0, 0, 0, 1) 0%, rgba(0, 0, 0, 0.96) 54%, rgba(0, 0, 0, 0.62) 76%, rgba(0, 0, 0, 0.18) 90%, rgba(0, 0, 0, 0) 100%)`
  };
}

/** Glass island surface for floating mobile pills, segmented tracks, and buttons. */
export function mobileGlassIslandSurface(options?:{variant?:MobileGlassEffectVariant;selected?:boolean;elevated?:boolean}):ViewStyle{
  const selected=!!options?.selected;
  const elevated=!!options?.elevated;
  const effectVariant:MobileGlassEffectVariant=options?.variant??'regular';
  const glass=supportsLiquidGlass();
  const base=elevated?color.glassSurfaceStrong:selected?color.glassSurfaceSelected:color.glassSurface;
  const topStop=elevated?color.surfaceElevated:selected?color.glassSurfaceSelected:color.glassSurfaceStrong;
  const bottomStop=elevated?color.surfaceSubtle:selected?color.selected:color.glassSurfaceMuted;
  return {
    ...nativeLiquidGlassStyle(effectVariant,selected?color.glassTintSelected:color.glassTint),
    backgroundColor:elevated?color.glassSurfaceStrong:withAlpha(base,glass?0.76:0.89),
    backgroundImage:`linear-gradient(180deg, ${withAlpha(topStop,elevated?0.97:glass?0.86:0.94)} 0%, ${withAlpha(bottomStop,elevated?0.93:glass?0.74:0.86)} 100%)`,
    borderWidth:1,
    borderColor:selected?color.surfaceHairline:color.glassBorder,
    boxShadow:elevated?diffusedShadow('elevated'):diffusedShadow('island')
  };
}

/** Active indicator surface for glass segmented tabs. */
export function mobileGlassTabIndicatorSurface():ViewStyle{
  return {
    backgroundColor:color.glassSurfaceSelected,
    backgroundImage:`linear-gradient(180deg, ${color.glassSurfaceStrong} 0%, ${color.glassSurfaceSelected} 100%)`,
    borderWidth:1,
    borderColor:color.surfaceHairline,
    boxShadow:diffusedShadow('subtle')
  };
}

/** Glass card surface for mobile inspector and sidebar cards. */
export function mobileGlassCardSurface(options?:{tone?:MobileGlassCardTone;variant?:MobileGlassEffectVariant}):ViewStyle{
  const tone=options?.tone??'default';
  const effectVariant:MobileGlassEffectVariant=options?.variant??'regular';
  let fill:string,border:string;
  if(tone==='danger'){
    fill=color.tintDanger;
    border=color.tintDangerBorder;
  }else if(tone==='accent'){
    fill=color.tintAccent;
    border=color.tintAccentBorder;
  }else if(tone==='muted'){
    fill=color.glassSurfaceMuted;
    border=color.glassBorder;
  }else{
    fill=color.glassSurface;
    border=color.glassBorder;
  }
  return {
    ...nativeLiquidGlassStyle(effectVariant,withAlpha(fill,0.54)),
    backgroundColor:fill,
    backgroundImage:`linear-gradient(180deg, ${withAlpha(fill,0.88)} 0%, ${withAlpha(fill,0.76)} 100%)`,
    borderWidth:1,
    borderColor:border,
    boxShadow:diffusedShadow('card')
  };
}

/** Clean minimal floating card surface for mobile sheets and panels. */
export function mobileMinimalCardSurface(options?:{tone?:MobileMinimalCardTone;radius?:number;shadow?:boolean}):ViewStyle{
  const tone=options?.tone??'default';
  const borderRadius=options?.radius??20;
  const shadow=options?.shadow!==false;
  const dark=colorScheme()==='dark';
  if(tone==='danger'){
    return {
      borderRadius,
      backgroundColor:color.tintDanger,
      borderWidth:1,
      borderColor:withAlpha(color.tintDangerBorder,dark?0.24:0.16),
      ...(shadow?{boxShadow:diffusedShadow('subtle')}:{})
    };
  }
  if(tone==='muted'){
    return {
      borderRadius,
      backgroundColor:color.surfaceSubtle,
      ...(dark || !shadow?{borderWidth:1,borderColor:withAlpha(color.surfaceHairline,dark?0.07:0.06)}:{}),
      ...(shadow?{boxShadow:diffusedShadow('subtle')}:{})
    };
  }
  return {
    borderRadius,
    backgroundColor:color.paper,
    ...(dark || !shadow?{borderWidth:1,borderColor:withAlpha(color.surfaceHairline,dark?0.09:0.08)}:{}),
    ...(shadow?{boxShadow:diffusedShadow('card')}:{})
  };
}

/** Liquid Glass circular/pill button surface for mobile sheet headers with soft Android fallback. */
export function mobileSheetActionSurface():ViewStyle{
  const glass=supportsLiquidGlass();
  const dark=colorScheme()==='dark';
  if(glass){
    return {
      ...nativeLiquidGlassStyle('regular',color.glassTint),
      borderRadius:999,
      backgroundColor:withAlpha(color.glassSurface,0.72),
      backgroundImage:`linear-gradient(180deg, ${withAlpha(color.glassSurfaceStrong,0.84)} 0%, ${withAlpha(color.glassSurfaceMuted,0.68)} 100%)`,
      borderWidth:1,
      borderColor:color.glassBorder,
      boxShadow:diffusedShadow('subtle')
    };
  }
  return {
    borderRadius:999,
    backgroundColor:withAlpha(color.surfaceElevated,dark?0.90:0.94),
    backgroundImage:`linear-gradient(180deg, ${withAlpha(color.surfaceElevated,dark?0.94:0.98)} 0%, ${withAlpha(color.surfaceSubtle,dark?0.86:0.92)} 100%)`,
    borderWidth:1,
    borderColor:dark?color.glassBorder:withAlpha(color.surfaceHairline,0.09),
    boxShadow:diffusedShadow('card')
  };
}

/** Translucent frosted card surface for mobile diff containers. */
export function mobileDiffFrostedSurface(options?:{opacity?:number}):ViewStyle{
  const alpha=Math.max(0.85,Math.min(0.90,options?.opacity??0.88));
  const topAlpha=Math.min(0.90,Number((alpha+0.02).toFixed(2)));
  const baseAlpha=Number(alpha.toFixed(2));
  return {
    backgroundColor:withAlpha(color.paper,baseAlpha),
    backgroundImage:`linear-gradient(180deg, ${withAlpha(color.surfaceElevated,topAlpha)} 0%, ${withAlpha(color.surfaceSubtle,baseAlpha)} 100%)`,
    borderWidth:1,
    borderColor:withAlpha(color.line,0.86)
  };
}

export const floatingBottomFadeTail=20;

/** Fading bottom backdrop behind the floating composer bar. */
export function floatingBottomBackdropSurface(options?:{mobile?:boolean}):ViewStyle{
  const mobile=!!options?.mobile;
  const base=color.canvas;
  const canMask=supportsBackdropMask();
  if(!canMask){
    return {
      backgroundImage:`linear-gradient(0deg, ${withAlpha(base,1)} 0%, ${withAlpha(base,0.98)} 46%, ${withAlpha(base,0.86)} 64%, ${withAlpha(base,0.48)} 79%, ${withAlpha(base,0.14)} 91%, ${withAlpha(base,0)} 100%)`
    };
  }
  return {
    backgroundImage:`linear-gradient(0deg, ${withAlpha(base,0.96)} 0%, ${withAlpha(base,0.88)} 48%, ${withAlpha(base,0.50)} 78%, ${withAlpha(base,0)} 100%)`,
    backdropFilter:mobile?'blur(8px)':'blur(10px)',
    // Alpha-only CSS mask; RGB channels are ignored by NSH maskImage.
    maskImage:mobile
      ? 'linear-gradient(0deg, rgba(0, 0, 0, 1) 0%, rgba(0, 0, 0, 1) 58%, rgba(0, 0, 0, 0.84) 76%, rgba(0, 0, 0, 0.36) 90%, rgba(0, 0, 0, 0) 100%)'
      : 'linear-gradient(0deg, rgba(0, 0, 0, 1) 0%, rgba(0, 0, 0, 1) 56%, rgba(0, 0, 0, 0.80) 76%, rgba(0, 0, 0, 0.34) 90%, rgba(0, 0, 0, 0) 100%)'
  };
}

/** Surface style for the floating desktop or mobile composer container. */
export function floatingComposerSurface(options?:{active?:boolean;busy?:boolean;dragOver?:boolean;mobile?:boolean}):ViewStyle{
  const prismLit=!!(options?.active || options?.dragOver);
  const drag=!!options?.dragOver;
  const mobile=!!options?.mobile;
  if(!mobile){
    const dark=colorScheme()==='dark';
    const insetTop:BoxShadowLayer={x:0,y:1,blur:0,inset:true,color:withAlpha(color.surfaceHighlight,dark?0.05:0.72)};
    return {
      backgroundColor:drag?color.tintInfo:color.paper,
      backgroundImage:drag
        ? `linear-gradient(180deg, ${color.tintInfo} 0%, ${withAlpha(color.paper,dark?0.94:0.96)} 100%)`
        : `linear-gradient(180deg, ${withAlpha(color.surfaceElevated,dark?0.94:0.98)} 0%, ${color.paper} 100%)`,
      borderWidth:1,
      borderColor:prismLit?'transparent':color.inputLine,
      boxShadow:[insetTop]
    };
  }
  const glass=supportsLiquidGlass();
  const base=drag?color.tintInfo:color.paper;
  const hi=drag?color.tintInfo:color.surfaceElevated;
  const lo=drag?color.source:color.surfaceSubtle;
  return {
    ...nativeLiquidGlassStyle('regular',drag?withAlpha(color.tintInfo,0.50):color.glassTint),
    backgroundColor:withAlpha(base,glass?0.88:0.95),
    backgroundImage:`linear-gradient(180deg, ${withAlpha(hi,glass?0.93:0.96)} 0%, ${withAlpha(lo,glass?0.87:0.93)} 100%)`,
    borderWidth:1,
    borderColor:prismLit?'transparent':color.inputLine
  };
}

/** Tinted top-gradient modal or sheet surface for discussion detail views. */
export function discussionModalSurface(tone:SemanticTone,sheet=false):ViewStyle{
  const accent=tone==='primary' || tone==='lead';
  const topTint=tone==='success'?color.tintSuccess:tone==='warning'?color.tintWarning:tone==='danger'?color.tintDanger:accent?color.tintAccent:color.tintNeutral;
  const borderColor=tone==='success'?color.tintSuccessBorder:tone==='warning'?color.tintWarningBorder:tone==='danger'?color.tintDangerBorder:accent?color.tintAccentBorder:color.surfaceHairline;
  if(sheet){
    const grad=`linear-gradient(180deg, ${topTint} 0%, ${withAlpha(color.paper,0.98)} 24%, ${color.paper} 100%)`;
    return {
      backgroundColor:color.paper,
      backgroundImage:grad,
      borderTopWidth:1,
      borderColor
    };
  }
  const dark=colorScheme()==='dark';
  const grad=`linear-gradient(180deg, ${withAlpha(topTint,dark?0.34:0.48)} 0%, ${withAlpha(color.paper,0.99)} 20%, ${color.paper} 100%)`;
  return {
    backgroundColor:color.paper,
    backgroundImage:grad,
    borderWidth:1,
    borderColor,
    boxShadow:[
      {x:0,y:1,blur:0,inset:true,color:withAlpha(color.surfaceHighlight,dark?0.06:0.75)},
      ...dialogShadow()
    ]
  };
}

/** Recessed semantic callout surface for discussion summaries and prompts. */
export function discussionInsetSurface(tone:SemanticTone='default'):ViewStyle{
  const desktop=!isMobilePlatform();
  const dark=desktop && colorScheme()==='dark';
  if(tone==='warning'){
    return {
      backgroundColor:color.tintWarning,
      backgroundImage:desktop
        ? `linear-gradient(180deg, ${withAlpha(color.tintWarning,dark?0.64:0.80)} 0%, ${withAlpha(color.surfaceSubtle,0.88)} 100%)`
        : `linear-gradient(155deg, ${color.tintWarning} 0%, ${withAlpha(color.surfaceSubtle,0.72)} 100%)`,
      borderWidth:1,
      borderColor:color.tintWarningBorder
    };
  }
  if(tone==='lead' || tone==='primary'){
    return {
      backgroundColor:color.tintAccent,
      backgroundImage:desktop
        ? `linear-gradient(180deg, ${withAlpha(color.tintAccent,dark?0.58:0.74)} 0%, ${withAlpha(color.surfaceSubtle,0.88)} 100%)`
        : `linear-gradient(155deg, ${color.tintAccent} 0%, ${withAlpha(color.surfaceSubtle,0.72)} 100%)`,
      borderWidth:1,
      borderColor:color.tintAccentBorder
    };
  }
  if(tone==='success'){
    return {
      backgroundColor:color.tintSuccess,
      borderWidth:1,
      borderColor:color.tintSuccessBorder
    };
  }
  if(tone==='danger'){
    return {
      backgroundColor:color.tintDanger,
      borderWidth:1,
      borderColor:color.tintDangerBorder
    };
  }
  return {
    backgroundColor:color.surfaceSubtle,
    borderWidth:1,
    borderColor:color.surfaceHairline
  };
}

/** Compact semantic status badge surface. */
export function discussionBadgeSurface(tone:SemanticTone='muted'):ViewStyle{
  if(tone==='success'){
    return {
      backgroundColor:color.tintSuccessSubtle,
      borderWidth:1,
      borderColor:color.tintSuccessBorder
    };
  }
  if(tone==='warning'){
    return {
      backgroundColor:color.tintWarningSubtle,
      borderWidth:1,
      borderColor:color.tintWarningBorder
    };
  }
  if(tone==='primary' || tone==='lead'){
    return {
      backgroundColor:color.tintAccentSubtle,
      borderWidth:1,
      borderColor:color.tintAccentBorder
    };
  }
  if(tone==='danger'){
    return {
      backgroundColor:color.tintDanger,
      borderWidth:1,
      borderColor:color.tintDangerBorder
    };
  }
  return {
    backgroundColor:color.tintNeutralSubtle,
    borderWidth:1,
    borderColor:color.tintNeutralBorder
  };
}

type TintedPillPalette={
  bg:string;
  grad:string;
  border:string;
  inset:string;
  shadow:string;
  hoverBg:string;
  hoverGrad:string;
  hoverBorder:string;
  hoverShadow:string;
  activeBg:string;
  activeGrad:string;
  activeBorder:string;
};

function discussionPillPalette(tone:SemanticTone):TintedPillPalette{
  const accent=tone==='primary' || tone==='lead';
  const bg=tone==='success'?color.tintSuccess:tone==='warning'?color.tintWarning:tone==='danger'?color.tintDanger:accent?color.tintAccent:color.tintNeutral;
  const hoverBg=tone==='success'?color.tintSuccessHover:tone==='warning'?color.tintWarningHover:tone==='danger'?color.tintDanger:accent?color.tintAccentHover:color.tintNeutralHover;
  const activeBg=tone==='success'?color.tintSuccessActive:tone==='warning'?color.tintWarningActive:tone==='danger'?color.tintDanger:accent?color.tintAccentActive:color.tintNeutralActive;
  const border=tone==='success'?color.tintSuccessBorder:tone==='warning'?color.tintWarningBorder:tone==='danger'?color.tintDangerBorder:accent?color.tintAccentBorder:color.tintNeutralBorder;
  const strongBorder=tone==='success'?color.tintSuccessBorderStrong:tone==='warning'?color.tintWarningBorderStrong:tone==='danger'?color.tintDangerBorder:accent?color.tintAccentBorderStrong:color.tintNeutralBorderStrong;
  if(!isMobilePlatform()){
    const dark=colorScheme()==='dark';
    return {
      bg,
      grad:`linear-gradient(180deg, ${withAlpha(bg,0.96)} 0%, ${withAlpha(bg,0.90)} 100%)`,
      border,
      inset:withAlpha(color.surfaceHighlight,dark?0.05:0.62),
      shadow:withAlpha(color.shadowElevatedTight,dark?0.16:0.035),
      hoverBg,
      hoverGrad:`linear-gradient(180deg, ${withAlpha(hoverBg,0.98)} 0%, ${withAlpha(hoverBg,0.92)} 100%)`,
      hoverBorder:strongBorder,
      hoverShadow:withAlpha(color.shadowSoft,dark?0.20:0.055),
      activeBg,
      activeGrad:`linear-gradient(180deg, ${withAlpha(activeBg,0.98)} 0%, ${withAlpha(activeBg,0.95)} 100%)`,
      activeBorder:strongBorder
    };
  }
  return {
    bg,
    grad:`linear-gradient(180deg, ${withAlpha(bg,0.92)} 0%, ${withAlpha(bg,0.82)} 100%)`,
    border,
    inset:color.surfaceHighlight,
    shadow:color.shadowElevatedTight,
    hoverBg,
    hoverGrad:`linear-gradient(180deg, ${withAlpha(hoverBg,0.96)} 0%, ${withAlpha(hoverBg,0.88)} 100%)`,
    hoverBorder:strongBorder,
    hoverShadow:color.shadowSoft,
    activeBg,
    activeGrad:`linear-gradient(180deg, ${withAlpha(activeBg,0.98)} 0%, ${withAlpha(activeBg,0.94)} 100%)`,
    activeBorder:strongBorder
  };
}

/** Interactive or static pill surface for discussion status chips. */
export function discussionPillSurface(options:{tone:SemanticTone;interactive?:boolean;/** @deprecated Use native hoverStyle with discussionPillHoverSurface. */hovered?:boolean;scheme?:'light'|'dark'}):ViewStyle{
  const palette=discussionPillPalette(options.tone);
  const interactive=options.interactive!==false;
  const hovered=interactive && !!options.hovered;
  return {
    backgroundColor:hovered?palette.hoverBg:palette.bg,
    backgroundImage:hovered?palette.hoverGrad:palette.grad,
    borderWidth:1,
    borderColor:hovered?palette.hoverBorder:palette.border,
    boxShadow:interactive
      ? [
        {x:0,y:1,blur:0,inset:true,color:palette.inset},
        {x:0,y:1,blur:hovered?5:3,color:hovered?palette.hoverShadow:palette.shadow}
      ]
      : [{x:0,y:1,blur:0,inset:true,color:palette.inset}]
  };
}

/** Native hover surface style for discussion status pills. */
export function discussionPillHoverSurface(tone:SemanticTone,_scheme?:'light'|'dark'):ViewStyle{
  const palette=discussionPillPalette(tone);
  return {
    backgroundColor:palette.hoverBg,
    backgroundImage:palette.hoverGrad,
    borderColor:palette.hoverBorder,
    boxShadow:[
      {x:0,y:1,blur:0,inset:true,color:palette.inset},
      {x:0,y:1,blur:5,color:palette.hoverShadow}
    ]
  };
}

/** Native active press surface style for discussion status pills. */
export function discussionPillActiveSurface(tone:SemanticTone,_scheme?:'light'|'dark'):ViewStyle{
  const palette=discussionPillPalette(tone);
  return {
    backgroundColor:palette.activeBg,
    backgroundImage:palette.activeGrad,
    borderColor:palette.activeBorder,
    ...pressScale(true)
  };
}

export type SkillBadgeSurfaceVariant='bubble'|'inline'|'composer';

/** Tinted accent pill surface for skill badges across bubbles, inline text, and composer. */
export function skillBadgeSurface(options?:{variant?:SkillBadgeSurfaceVariant;expanded?:boolean;scheme?:'light'|'dark'}):ViewStyle{
  const variant=options?.variant??'bubble';
  const expanded=!!options?.expanded;
  const desktop=!isMobilePlatform();
  const dark=desktop && colorScheme()==='dark';
  const inset=desktop?withAlpha(color.surfaceHighlight,dark?0.05:0.65):color.surfaceHighlight;
  const soft=desktop?withAlpha(color.shadowSoft,dark?0.20:0.05):color.shadowSoft;
  const tight=desktop?withAlpha(color.shadowElevatedTight,dark?0.16:0.035):color.shadowElevatedTight;
  if(expanded){
    return {
      backgroundColor:color.tintAccentHover,
      backgroundImage:`linear-gradient(180deg, ${color.tintAccentHover} 0%, ${color.tintAccentActive} 100%)`,
      borderWidth:1,
      borderColor:color.tintAccentBorderStrong,
      boxShadow:variant==='inline'
        ? [{x:0,y:1,blur:0,inset:true,color:inset}]
        : [
          {x:0,y:1,blur:0,inset:true,color:inset},
          {x:0,y:1,blur:desktop?6:4,color:soft}
        ]
    };
  }
  const topStop=variant==='composer'?color.tintAccent:color.surfaceElevated;
  const shadow:BoxShadowLayer[]=variant==='inline'
    ? [{x:0,y:1,blur:0,inset:true,color:inset}]
    : [
      {x:0,y:1,blur:0,inset:true,color:inset},
      {x:0,y:1,blur:desktop?5:3,color:tight}
    ];
  return {
    backgroundColor:color.tintAccent,
    backgroundImage:`linear-gradient(180deg, ${withAlpha(topStop,desktop?0.96:0.92)} 0%, ${color.tintAccent} 100%)`,
    borderWidth:1,
    borderColor:color.tintAccentBorder,
    boxShadow:shadow
  };
}

/** Native hover surface style for skill badges. */
export function skillBadgeHoverSurface(expanded=false,_scheme?:'light'|'dark'):ViewStyle{
  return {
    backgroundColor:expanded?color.tintAccentActive:color.tintAccentHover,
    backgroundImage:`linear-gradient(180deg, ${color.tintAccentHover} 0%, ${expanded?color.tintAccentActive:color.tintAccentHover} 100%)`,
    borderColor:expanded?color.tintAccentBorderStrong:color.tintAccentBorderStrong
  };
}

/** Native active press surface style for skill badges. */
export function skillBadgeActiveSurface(expanded=false,_scheme?:'light'|'dark'):ViewStyle{
  return {
    backgroundColor:color.tintAccentActive,
    backgroundImage:`linear-gradient(180deg, ${expanded?color.tintAccentActive:color.tintAccentHover} 0%, ${color.tintAccentActive} 100%)`,
    borderColor:color.tintAccentBorderStrong,
    ...pressScale(true)
  };
}

/** Soft tinted card surface for expanded skill detail popovers. */
export function skillDetailCardSurface(_scheme?:'light'|'dark'):ViewStyle{
  if(!isMobilePlatform()){
    const dark=colorScheme()==='dark';
    return {
      backgroundColor:color.tintAccent,
      backgroundImage:`linear-gradient(180deg, ${withAlpha(color.surfaceElevated,dark?0.88:0.96)} 0%, ${withAlpha(color.tintAccent,dark?0.74:0.84)} 100%)`,
      borderWidth:1,
      borderColor:color.tintAccentBorder,
      boxShadow:[
        {x:0,y:1,blur:0,inset:true,color:withAlpha(color.surfaceHighlight,dark?0.05:0.68)},
        {x:0,y:2,blur:10,color:withAlpha(color.shadowSoft,dark?0.20:0.05)}
      ]
    };
  }
  return {
    backgroundColor:color.tintAccent,
    backgroundImage:`linear-gradient(155deg, ${withAlpha(color.surfaceElevated,0.92)} 0%, ${color.tintAccent} 100%)`,
    borderWidth:1,
    borderColor:color.tintAccentBorder,
    boxShadow:[
      {x:0,y:1,blur:0,inset:true,color:color.surfaceHighlight},
      {x:0,y:1,blur:5,color:color.shadowSoft}
    ]
  };
}
