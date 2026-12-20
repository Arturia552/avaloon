import {colorScheme,Text,View} from 'nsh';
import {color,tabular,typeClass,withAlpha,type SemanticTone} from '../shared/ui';

/** Props for {@link PillBadge}. */
export interface PillBadgeProps{
  /** Text displayed inside the badge. */
  label:string;
  /** Semantic color tone; defaults to `'muted'`. */
  tone?:SemanticTone;
  /** Visual size preset; defaults to `'sm'`. */
  size?:'sm'|'md';
  /** Whether screen readers announce label changes politely. */
  live?:boolean;
  /** Whether to apply tabular figures; defaults to `true`. */
  tabularNums?:boolean;
}

/** Compact pill-shaped status badge using restrained low-saturation semantic tints. */
export function PillBadge(p:PillBadgeProps){
  const tone=()=>p.tone??'muted';
  const surfaceBg=()=>{
    const dark=colorScheme()==='dark';
    switch(tone()){
      case 'success':return withAlpha(color.success,dark?0.12:0.08);
      case 'warning':return withAlpha(color.waiting,dark?0.12:0.09);
      case 'danger':return withAlpha(color.error,dark?0.12:0.09);
      case 'primary':
      case 'lead':return withAlpha(color.accent,dark?0.12:0.07);
      default:return withAlpha(color.muted,dark?0.16:0.08);
    }
  };
  return <View class="px-2 py-0.5 rounded-full"
    style={{flexShrink:0,backgroundColor:surfaceBg()}}>
    <Text accessibilityLiveRegion={p.live?'polite':undefined}
      class={`${p.size==='md'?typeClass.caption:typeClass.micro} font-medium`}
      classList={{
        'text-success':tone()==='success',
        'text-warning':tone()==='warning',
        'text-destructive':tone()==='danger',
        'text-foreground':tone()==='primary' || tone()==='lead',
        'text-muted-foreground':tone()==='muted' || tone()==='default'
      }}
      style={p.tabularNums===false?undefined:tabular}>
      {p.label}
    </Text>
  </View>;
}
