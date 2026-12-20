import {appInfo,batch,cleanup,computed,effect,signal,Storage,Text,View} from 'nsh';
import {MobileNative,TextEngine,type ApkRelease} from 'workbench-mobile-native';
import {Action,AppDialog,AppProgress,AppScroll,StatusDot,StatusHint,captionClass,headingClass,layoutSpace,mobileMinimalCardSurface,mobileTouchSize,typeClass,typeScale,type SemanticTone} from '../shared/ui';
import {formatAccessError} from '../shared/request';

const dismissedKey='android-update-dismissed-version';
const confirmInstall='请在系统中确认安装';

export function createApkUpdate(options?:{checkUpdate?:typeof MobileNative.checkApkUpdate}){
  const current=appInfo().version;
  const release=signal<ApkRelease|null>(null),prompt=signal(false);
  const phase=signal<'idle'|'checking'|'downloading'|'installing'>('idle');
  const received=signal(0),total=signal<number|null>(null);
  const percent=computed(()=>{
    const size=total();
    return size===null || size<=0?undefined:Math.min(100,Math.floor(100*received()/size));
  });
  const message=signal(''),error=signal('');
  const downloaded=signal('');
  const lifetime=new AbortController();
  cleanup(()=>lifetime.abort());
  const busy=()=>phase()!=='idle';

  async function check(origin:'startup'|'settings'){
    if(busy())return;
    batch(()=>{phase.set('checking');message.set('');error.set('');});
    try{
      if(!current || TextEngine.compareVersions(current,current)===null)throw Error('无法读取当前版本');
      const next:ApkRelease|null=await (options?.checkUpdate??MobileNative.checkApkUpdate)(lifetime.signal);
      const dismissed=origin==='startup'?await Storage.getItem(dismissedKey):null;
      lifetime.signal.throwIfAborted();
      const nextCmp=next?TextEngine.compareVersions(next.version,current):null;
      const update=next && nextCmp!==null && nextCmp>0?next:null;
      const dismissedCmp=update && dismissed?TextEngine.compareVersions(update.version,dismissed):null;
      batch(()=>{
        release.set(update);
        prompt.set(!!update && origin==='startup' && (!dismissed || dismissedCmp===null || dismissedCmp>0));
        if(!update)message.set(next?'已是最新版本':'暂无正式版本');
      });
    }catch(e){
      if(!lifetime.signal.aborted)error.set(formatAccessError(e));
    }finally{phase.set('idle');}
  }

  async function dismiss(){
    const next=release();
    if(!prompt() || !next)return;
    prompt.set(false);
    try{await Storage.setItem(dismissedKey,next.version);}
    catch(e){
      if(!lifetime.signal.aborted && release()===next){
        batch(()=>{error.set(formatAccessError(e));prompt.set(true);});
      }
    }
  }

  async function download(){
    const next=release();
    if(!next || busy())return;
    const transfer=new AbortController();
    const signal=AbortSignal.any([lifetime.signal,transfer.signal]);
    batch(()=>{phase.set('downloading');received.set(0);total.set(null);message.set('');error.set('');});
    try{
      if(downloaded()!==next.url){
        await MobileNative.downloadApk(
          next.url,
          progress=>{
            if(signal.aborted)return;
            batch(()=>{
              received.set(progress.received);
              total.set(progress.total??null);
            });
          },
          signal
        );
        signal.throwIfAborted();
        downloaded.set(next.url);
      }
      signal.throwIfAborted();
      phase.set('installing');
      await MobileNative.installApk();
      batch(()=>{message.set(confirmInstall);prompt.set(false);});
    }catch(e){
      if(!lifetime.signal.aborted)error.set(formatAccessError(e));
    }finally{
      transfer.abort();
      phase.set('idle');
    }
  }

  const downloadAction=()=><Action size="lg" touch fullWidth centered variant="primary"
    disabled={busy()} busy={phase()==='downloading' || phase()==='installing'}
    busyLabel={phase()==='installing'?'正在打开安装界面':percent()===undefined?'正在下载':'正在下载 '+percent()+'%'}
    label={downloaded()===release()?.url?'打开系统安装界面':'下载并安装'} onPress={()=>void download()}/>;
  const progressLabel=()=>phase()==='checking'?'检查更新进度':phase()==='installing'?'系统安装确认':'APK 下载进度';
  const progressDetail=()=>phase()==='checking'?'正在获取最新的 Android 版本信息。':
    phase()==='installing'?'安装包已下载，请在 Android 系统界面确认安装。':
    '已接收 '+received()+' 字节，'+(total()===null?'总大小未知。':'共 '+total()+' 字节。');
  const progressValue=()=>phase()==='downloading'?percent():undefined;
  const feedback=()=><>
    <If when={busy() && !error() && !message()}>
      <StatusHint label={progressLabel()} description={progressDetail()} progress={progressValue()} style={{width:'100%'}}
        trigger={<View class="justify-center" style={{minHeight:mobileTouchSize()??44}}>
          <AppProgress value={progressValue()} indeterminate={progressValue()===undefined} accessibilityLabel={progressLabel()} class="w-full"/>
        </View>}/>
    </If>
    <If when={error()}>{reason=><Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>{reason()}</Text>}</If>
    <If when={message()===confirmInstall} else={
      <If when={message()}><Text accessibilityLiveRegion="polite" class={captionClass}>{message()}</Text></If>
    }>
      <StatusHint label={confirmInstall} description="如果已关闭安装界面，可再次打开并在 Android 系统中确认。"
        trigger={<View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minHeight:mobileTouchSize()??44}}>
          <StatusDot tone="warning" activity="waiting" intensity="strong"/>
          <Text accessibilityLiveRegion="polite" class={captionClass} style={{flexShrink:1}}>{confirmInstall}</Text>
        </View>}/>
    </If>
  </>;
  const notes=computed(()=>release()?.notes?.trim()??'');
  const renderNotes=(scrollable:boolean)=><If when={notes()}>{text=><View class={`${layoutSpace.rowPad} ${layoutSpace.tightGap}`} style={mobileMinimalCardSurface({tone:'muted',radius:14,shadow:false})}>
    <Text class={captionClass}>更新说明</Text>
    {scrollable
      ? <AppScroll style={{maxHeight:200}}>
          <Text class="text-foreground" style={{...typeScale.label,fontWeight:400}}>{text()}</Text>
        </AppScroll>
      : <Text class="text-foreground" style={{...typeScale.label,fontWeight:400}}>{text()}</Text>}
  </View>}</If>;
  const render=()=><View class={layoutSpace.cardGap}>
    <Text role="header" accessibilityLevel={3} class={headingClass}>Android 更新包</Text>
    <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`}>
      <Text class={captionClass}>{'当前版本 '+(current??'未知')}</Text>
      <If when={release()}>{next=><Text class={headingClass}>{'新版 '+next().version}</Text>}</If>
    </View>
    {renderNotes(false)}
    {feedback()}
    <If when={release()}>{downloadAction()}</If>
    <Action size="lg" touch fullWidth centered label="检查更新" disabled={busy()} busy={phase()==='checking'}
      busyLabel="正在检查更新" onPress={()=>void check('settings')}/>
  </View>;
  const renderPrompt=()=><AppDialog open={prompt()} accessibilityLabel="发现新版" onOpenChange={e=>{if(!e.open)void dismiss();}}>
    <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`}>
      <Text role="header" accessibilityLevel={2} class={`${typeClass.title} text-foreground`}>{'发现新版 Avalonz '+(release()?.version??'')}</Text>
      {renderNotes(true)}
      {feedback()}
      {downloadAction()}
      <Action size="lg" touch fullWidth centered variant="ghost" label="关闭此版本提示" onPress={()=>void dismiss()}/>
    </View>
  </AppDialog>;
  const statusDot=():{tone:SemanticTone;pulse?:boolean}|undefined=>busy()?{tone:'warning',pulse:true}:release()?{tone:'success'}:undefined;

  let startupChecked=false;
  effect(()=>{
    if(startupChecked)return;
    startupChecked=true;
    queueMicrotask(()=>{if(!lifetime.signal.aborted)void check('startup');});
  });
  return {render,renderPrompt,statusDot,prompt:()=>prompt(),dismiss};
}
