import {Text,View} from 'nsh';
import {discussionBadgeSurface,tabular,toneTextClass,typeClass,type SemanticTone} from '../shared/ui';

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
  return <View class="px-2 py-0.5 rounded-full"
    style={{flexShrink:0,maxWidth:'100%',...discussionBadgeSurface(tone())}}>
    <Text accessibilityLiveRegion={p.live?'polite':undefined}
      class={`${p.size==='md'?typeClass.caption:typeClass.micro} font-medium ${toneTextClass(tone())}`}
      style={p.tabularNums===false?{minWidth:0}:{minWidth:0,...tabular}}>
      {p.label}
    </Text>
  </View>;
}
