import {Text,View} from 'nsh';
import {AppProgress,StatusHint,captionClass,layoutSpace,mobileTouchSize} from '../shared/ui';

export function MobileActivity(p:{label:string;description:string}){
  return <StatusHint label={p.label} description={p.description} style={{maxWidth:'100%'}}
    trigger={<View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0,maxWidth:'100%',minHeight:mobileTouchSize()??44}}>
      <AppProgress indeterminate class="w-14 shrink-0" accessibilityLabel={p.label}/>
      <Text accessibilityLiveRegion="polite" class={captionClass} style={{minWidth:0,flexShrink:1}}>{p.label}</Text>
    </View>}/>;
}
