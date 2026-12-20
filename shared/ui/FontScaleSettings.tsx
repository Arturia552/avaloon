import {setFontScale,signal,Storage,Text,View} from 'nsh';
import {Action,IconButton} from './Button';
import {AppSwitch} from './Primitives';
import {pushToast} from './Toast';
import {fontScalePercent,isMobilePlatform,layoutSpace,mobileMinimalCardSurface,tabular,typeClass} from './tokens';

const key='app-font-scale';
const min=80,max=150,step=10;
const followSystem=signal(true);
let pendingWrite:Promise<void>|undefined;

function apply(percent:number|null){
  setFontScale(percent===null?'system':percent/100);
  followSystem.set(percent===null);
}

export async function restoreAppFontScale(){
  const raw=await Storage.getItem(key).catch(()=>null);
  if(pendingWrite)return;
  const percent=Number(raw);
  apply(Number.isInteger(percent) && percent>=min && percent<=max?percent:null);
}

function save(percent:number|null){
  apply(percent);
  pendingWrite=(pendingWrite??Promise.resolve()).then(()=>
    percent===null?Storage.removeItem(key):Storage.setItem(key,String(percent))
  ).catch(()=>{pushToast('无法保存应用字号，重启后可能恢复原设置','warning');});
}

export function FontScaleSettings(){
  const touch=isMobilePlatform();
  const adjust=(delta:number)=>save(Math.max(min,Math.min(max,fontScalePercent()+delta)));
  return <View testID="app-font-scale" class={touch?layoutSpace.cardPadMobile:'rounded-[10px] border border-border bg-card p-3'}
    style={touch?mobileMinimalCardSurface():undefined}>
    <View class="flex-row flex-wrap items-center justify-between gap-2">
      <Text role="header" accessibilityLevel={3} class={typeClass.heading+' text-foreground'}>应用字号</Text>
      <AppSwitch label="跟随系统" checked={followSystem()} onChange={e=>e.checked?save(null):adjust(0)}/>
    </View>
    <View class="flex-row flex-wrap items-center justify-between gap-2 pt-2">
      <View class="flex-row items-center gap-2">
        <IconButton touch={touch} icon="minus" label="减小应用字号" disabled={fontScalePercent()<=min} onPress={()=>adjust(-step)}/>
        <Text accessibilityLiveRegion="polite" class={typeClass.body+' text-foreground'} style={tabular}>{fontScalePercent()+'%'}</Text>
        <IconButton touch={touch} icon="plus" label="增大应用字号" disabled={fontScalePercent()>=max} onPress={()=>adjust(step)}/>
      </View>
      <Action touch={touch} centered variant="ghost" label="恢复默认" disabled={followSystem()} onPress={()=>save(null)}/>
    </View>
  </View>;
}
