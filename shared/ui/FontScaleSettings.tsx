import {setFontScale,signal,Storage,Text,View} from 'nsh';
import {Action,IconButton} from './Button';
import {AppSwitch} from './Primitives';
import {pushToast} from './Toast';
import {chatType,fontScalePercent,headingClass,isMobilePlatform,layoutSpace,mobileMinimalCardSurface,tabular,typeClass} from './tokens';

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

export function FontScaleSettings(p:{embedded?:boolean}={}){
  const touch=isMobilePlatform();
  const rowClass=`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`;
  const cardClass=touch?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;
  const adjust=(delta:number)=>save(Math.max(min,Math.min(max,fontScalePercent()+delta)));
  return <View testID="app-font-scale" class={p.embedded?(touch?layoutSpace.inlineGap:rowClass):cardClass}
    style={touch && !p.embedded?mobileMinimalCardSurface():undefined}>
    <View class={rowClass}>
      <Text role="header" accessibilityLevel={p.embedded?4:3} class={p.embedded?`${typeClass.label} text-foreground`:headingClass}>应用字号{touch && p.embedded && followSystem()?' '+fontScalePercent()+'%':''}</Text>
      <AppSwitch label="跟随系统" checked={followSystem()} onChange={e=>e.checked?save(null):adjust(0)}/>
    </View>
    <If when={!touch || !p.embedded || !followSystem()}>
      <View class={rowClass}>
        <View class={touch?'flex-row items-center gap-1 p-1':'flex-row items-center gap-1 p-1 rounded-[10px] bg-sidebar/55 border border-border/70'}
          style={touch?mobileMinimalCardSurface({level:'inset'}):undefined}>
          <IconButton size="sm" touch={touch} icon="minus" label="减小应用字号" disabled={fontScalePercent()<=min} onPress={()=>adjust(-step)}/>
          <Text accessibilityLiveRegion="polite" class="text-foreground"
            style={{...chatType.role,...tabular,minWidth:48,textAlign:'center'}}>
            {fontScalePercent()+'%'}
          </Text>
          <IconButton size="sm" touch={touch} icon="plus" label="增大应用字号" disabled={fontScalePercent()>=max} onPress={()=>adjust(step)}/>
        </View>
        <Action size={touch?'md':'sm'} touch={touch} centered variant="ghost" label="恢复默认" disabled={followSystem()} onPress={()=>save(null)}/>
      </View>
    </If>
  </View>;
}
