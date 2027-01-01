import {appInfo,batch,cleanup,computed,effect,linkedSignal,openUrl,reduceMotion,signal,Storage,Text,View,windowSize} from 'nsh';
import {MobileNative,TextEngine,type ApkRelease} from 'avaloon-mobile-native';
import {
  APP_SHEET_DETENTS,Action,AppProgress,AppScroll,AppSheet,AppSheetHeader,Collapsible,StatusDot,StatusHint,TextView,
  captionClass,chatType,codeFont,color,createDelayedReveal,createRetainedValue,hapticNotify,hapticSelection,headingClass,
  layoutSpace,mobileMinimalCardSurface,mobileControlMetrics,pushToast,radius,space,spring,tabular,textScale,typeClass,typeScale,
  type SemanticTone,type TextViewStyles
} from '../shared/ui';
import {formatAccessError,isAbortError} from '../shared/request';
import {PillBadge} from './PillBadge';

const dismissedKey='android-update-dismissed-version';
const confirmInstall='请在系统中确认安装';
const cancelledMessage='已取消下载';
const markdownOptions={math:false,html:false} as const;
const releaseNotesBody={fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight} as const;
const releaseNotesStyleCache=new Map<string,TextViewStyles>();

const KB=1024;
const MB=1024*1024;
const GB=1024*1024*1024;

export type ApkUpdatePhase='idle'|'checking'|'downloading'|'installing';

export type ApkStatusDot={
  label:string;
  tone:SemanticTone;
  activity:'static'|'running'|'waiting';
  pulse?:boolean;
};

export type ApkUpdateOptions={
  currentVersion?:string|null;
  checkUpdate?:typeof MobileNative.checkApkUpdate;
  downloadApk?:typeof MobileNative.downloadApk;
  installApk?:typeof MobileNative.installApk;
  compareVersions?:typeof TextEngine.compareVersions;
  storage?:Pick<typeof Storage,'getItem'|'setItem'>;
  autoCheck?:boolean;
};

export function compareApkVersions(
  a:string,
  b:string,
  compare:typeof TextEngine.compareVersions=TextEngine.compareVersions
):number|null{
  return compare(a,b);
}

export function isNewerApkVersion(
  candidate:string,
  current:string,
  compare:typeof TextEngine.compareVersions=TextEngine.compareVersions
):boolean{
  const cmp=compare(candidate,current);
  return cmp!==null && cmp>0;
}

export function shouldPromptApkUpdate(
  candidate:string,
  dismissed:string|null,
  compare:typeof TextEngine.compareVersions=TextEngine.compareVersions
):boolean{
  if(!dismissed)return true;
  const cmp=compare(candidate,dismissed);
  return cmp===null || cmp>0;
}

export function formatApkBytes(bytes:number):string{
  if(!Number.isFinite(bytes) || bytes<=0)return '0 B';
  const n=Math.floor(bytes);
  if(n<KB)return `${n} B`;
  const kb=n/KB;
  if(n<MB && Math.round(kb)<KB){
    return `${kb<10?kb.toFixed(1):Math.round(kb)} KB`;
  }
  const mb=n/MB;
  if(n<GB && Math.round(mb)<KB){
    return `${mb<100?mb.toFixed(1):Math.round(mb)} MB`;
  }
  return `${(n/GB).toFixed(2)} GB`;
}

export function formatApkDownloadProgress(received:number,total:number|null):string{
  if(total!==null && Number.isFinite(total) && total>0){
    return `已下载 ${formatApkBytes(Math.max(0,received))} / ${formatApkBytes(total)}`;
  }
  if(Number.isFinite(received) && received>0){
    return `已下载 ${formatApkBytes(received)}`;
  }
  return '正在下载安装包';
}

export function isAllowedReleaseUrl(raw:string):boolean{
  const target=raw.trim();
  if(!/^https?:\/\//i.test(target))return false;
  try{
    const parsed=new URL(target);
    return (parsed.protocol==='http:' || parsed.protocol==='https:') && !!parsed.hostname;
  }catch{
    return false;
  }
}

async function openReleaseLink(raw:string){
  const target=raw.trim();
  if(!isAllowedReleaseUrl(target)){
    hapticNotify('warning');
    pushToast('仅支持 HTTP 和 HTTPS 链接','warning');
    return;
  }
  try{
    const result=await openUrl(target);
    if(result && result.opened===false){
      hapticNotify('error');
      pushToast('无法打开链接，请检查默认浏览器后重试','danger');
    }
  }catch(e){
    hapticNotify('error');
    pushToast('打开链接失败：'+formatAccessError(e),'danger');
  }
}

function releaseNotesMarkdownStyles():TextViewStyles{
  const ink=color.ink;
  const muted=color.muted;
  const codeBg=color.source;
  const border=color.line;
  const key=ink+'\0'+muted+'\0'+codeBg+'\0'+border;
  const cached=releaseNotesStyleCache.get(key);
  if(cached)return cached;
  if(releaseNotesStyleCache.size>=16)releaseNotesStyleCache.clear();
  const monoStyle={...codeFont,...typeScale.caption,color:ink};
  const built:TextViewStyles={
    root:{...releaseNotesBody,color:ink},
    paragraph:{...releaseNotesBody,color:ink,marginTop:0,marginBottom:space.xs},
    heading:{...releaseNotesBody,fontWeight:600,color:ink,marginTop:space.sm,marginBottom:space.xs},
    heading1:{...typeScale.heading,color:ink},
    heading2:{...chatType.role,color:ink},
    heading3:{...chatType.role,color:ink},
    blockquote:{borderColor:border,color:muted},
    codeBlock:{backgroundColor:codeBg,borderRadius:radius.control,borderWidth:1,borderColor:border,padding:space.md},
    codeBlockCode:monoStyle,
    code:{...monoStyle,backgroundColor:codeBg,borderRadius:space.xs,paddingHorizontal:space.xs},
    rule:{borderColor:border}
  };
  releaseNotesStyleCache.set(key,built);
  return built;
}

function ReleaseNotes(p:{notes?:string|null;embedded?:boolean}){
  const text=computed(()=>(p.notes??'').trim());
  const open=linkedSignal(()=>{void text();return false;});
  const notes=()=><View testID="apk-update-notes" class={`p-3 ${layoutSpace.inlineGap}`}
    style={mobileMinimalCardSurface({level:'inset'})}>
    <If when={!p.embedded}><Text class={captionClass}>更新说明</Text></If>
    <TextView selectable markdown={text()} options={markdownOptions}
      styles={releaseNotesMarkdownStyles()}
      codeBlockScrollbar={false} tableScrollbar={false}
      onLinkPress={e=>{void openReleaseLink(e.url);}}/>
  </View>;
  return <If when={text()}>
    <If when={p.embedded} else={notes()}>
      <Collapsible open={open()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={notes()}>
        <Action variant="ghost" size="md" touch label="更新说明" expanded={open()}
          trailingIcon={open()?'chevronUp':'chevronDown'} onPress={()=>open.update(v=>!v)}/>
      </Collapsible>
    </If>
  </If>;
}

export function createApkUpdate(options?:ApkUpdateOptions){
  const current=options && 'currentVersion' in options?options.currentVersion:appInfo().version;
  const checkUpdate=options?.checkUpdate??MobileNative.checkApkUpdate;
  const downloadApk=options?.downloadApk??MobileNative.downloadApk;
  const installApk=options?.installApk??MobileNative.installApk;
  const compareVersions=options?.compareVersions??TextEngine.compareVersions;
  const storage=options?.storage??Storage;

  const release=signal<ApkRelease|null>(null),prompt=signal(false);
  const phase=signal<ApkUpdatePhase>('idle');
  const received=signal(0),total=signal<number|null>(null);
  const percent=computed(()=>{
    const size=total();
    return size===null || size<=0?undefined:Math.max(0,Math.min(100,Math.floor(100*received()/size)));
  });
  const message=signal(''),error=signal('');
  const downloaded=signal('');
  const promptRelease=computed<ApkRelease|null>(()=>(prompt()?release():null));
  const retainedPrompt=createRetainedValue(promptRelease);
  const lifetime=new AbortController();
  let activeDownload:AbortController|null=null;
  let downloadSeq=0;
  cleanup(()=>{
    downloadSeq++;
    activeDownload?.abort();
    activeDownload=null;
    lifetime.abort();
  });
  const busy=()=>phase()!=='idle';
  const showCheckingProgress=createDelayedReveal(()=>phase()==='checking');

  async function check(origin:'startup'|'settings'){
    if(busy() || lifetime.signal.aborted)return;
    if(origin==='settings')hapticSelection();
    batch(()=>{phase.set('checking');message.set('');error.set('');});
    try{
      if(!current || compareApkVersions(current,current,compareVersions)===null)throw Error('无法读取当前版本');
      const next:ApkRelease|null=await checkUpdate(lifetime.signal);
      const dismissed=origin==='startup'?await storage.getItem(dismissedKey):null;
      lifetime.signal.throwIfAborted();
      const update=next && isNewerApkVersion(next.version,current,compareVersions)?next:null;
      batch(()=>{
        release.set(update);
        prompt.set(!!update && origin==='startup' && shouldPromptApkUpdate(update.version,dismissed,compareVersions));
        if(!update)message.set(next?'已是最新版本':'暂无正式版本');
      });
      if(origin==='settings')hapticNotify('success');
    }catch(e){
      if(!lifetime.signal.aborted){
        error.set(formatAccessError(e));
        if(origin==='settings')hapticNotify('error');
      }
    }finally{
      if(!lifetime.signal.aborted)phase.set('idle');
    }
  }

  async function dismiss(){
    const next=release();
    if(!prompt() || !next || phase()==='installing')return;
    hapticSelection();
    prompt.set(false);
    if(phase()==='downloading')return;
    try{
      await storage.setItem(dismissedKey,next.version);
    }catch(e){
      if(!lifetime.signal.aborted && release()===next){
        batch(()=>{error.set(formatAccessError(e));prompt.set(true);});
        hapticNotify('error');
      }
    }
  }

  function cancelDownload():boolean{
    const transfer=activeDownload;
    if(!transfer || phase()!=='downloading')return false;
    downloadSeq++;
    activeDownload=null;
    transfer.abort();
    hapticSelection();
    batch(()=>{
      phase.set('idle');
      received.set(0);
      total.set(null);
      error.set('');
      message.set(cancelledMessage);
    });
    return true;
  }

  async function download(){
    const next=release();
    if(!next || busy() || lifetime.signal.aborted)return;
    hapticSelection();
    const seq=++downloadSeq;

    if(downloaded()===next.url){
      batch(()=>{phase.set('installing');message.set('');error.set('');});
      try{
        await installApk();
        if(lifetime.signal.aborted || seq!==downloadSeq)return;
        batch(()=>{message.set(confirmInstall);prompt.set(false);});
        hapticNotify('success');
      }catch(e){
        if(!lifetime.signal.aborted && seq===downloadSeq){
          error.set(formatAccessError(e));
          hapticNotify('error');
        }
      }finally{
        if(!lifetime.signal.aborted && seq===downloadSeq)phase.set('idle');
      }
      return;
    }

    const transfer=new AbortController();
    activeDownload=transfer;
    const downloadSignal=AbortSignal.any([lifetime.signal,transfer.signal]);
    batch(()=>{phase.set('downloading');received.set(0);total.set(null);message.set('');error.set('');});
    try{
      await downloadApk(
        next.url,
        progress=>{
          if(downloadSignal.aborted || seq!==downloadSeq)return;
          batch(()=>{
            received.set(progress.received);
            total.set(progress.total??null);
          });
        },
        downloadSignal
      );
      downloadSignal.throwIfAborted();
      if(seq!==downloadSeq)return;
      downloaded.set(next.url);
      if(activeDownload===transfer)activeDownload=null;
      phase.set('installing');
      await installApk();
      if(lifetime.signal.aborted || seq!==downloadSeq)return;
      batch(()=>{message.set(confirmInstall);prompt.set(false);});
      hapticNotify('success');
    }catch(e){
      if(lifetime.signal.aborted || seq!==downloadSeq)return;
      if(transfer.signal.aborted || isAbortError(e)){
        batch(()=>{
          received.set(0);
          total.set(null);
          error.set('');
          message.set(cancelledMessage);
        });
      }else{
        error.set(formatAccessError(e));
        hapticNotify('error');
      }
    }finally{
      if(activeDownload===transfer)activeDownload=null;
      transfer.abort();
      if(!lifetime.signal.aborted && seq===downloadSeq)phase.set('idle');
    }
  }

  const statusDot=():ApkStatusDot|undefined=>{
    const currentPhase=phase();
    if(currentPhase==='checking' || currentPhase==='downloading'){
      return {tone:'primary',activity:'running',pulse:true,label:currentPhase==='checking'?'正在检查更新':'正在下载安装包'};
    }
    if(currentPhase==='installing' || message()===confirmInstall){
      return {tone:'warning',activity:'waiting',pulse:true,label:currentPhase==='installing'?'正在打开安装界面':confirmInstall};
    }
    const next=release();
    if(!next)return undefined;
    if(error())return {tone:'danger',activity:'static',label:'更新出错'};
    return {tone:'success',activity:'static',label:downloaded()===next.url?'安装包已下载':'有新版本'};
  };

  const renderFeedback=(showChecking=true,embedded=false)=><>
    <If when={showChecking && showCheckingProgress()}>
      <View class={layoutSpace.inlineGap}>
        <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
          <View class="shrink-0"><StatusDot tone="primary" activity="running"/></View>
          <Text accessibilityLiveRegion="polite" class={captionClass} style={{minWidth:0,flexShrink:1}}>正在检查更新</Text>
        </View>
        <AppProgress indeterminate tone="primary" accessibilityLabel="检查更新进度" class="w-full"/>
      </View>
    </If>
    <If when={phase()==='downloading'}>
      <View class={layoutSpace.inlineGap}>
        <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap} flex-1`} style={{minWidth:0}}>
            <View class="shrink-0"><StatusDot tone="primary" activity="running"/></View>
            <Text class={captionClass}
              style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {formatApkDownloadProgress(received(),total())}
            </Text>
          </View>
          <If when={percent()!==undefined}>
            <Text class={`${typeClass.caption} font-semibold text-foreground`} style={{...tabular,flexShrink:0}}>
              {percent()+'%'}
            </Text>
          </If>
        </View>
        <AppProgress value={percent()} indeterminate={percent()===undefined} tone="primary"
          accessibilityLabel="APK 下载进度" class="w-full"/>
      </View>
    </If>
    <If when={error()}>{reason=>
      <View testID="apk-update-error"
        class={`${layoutSpace.rowPad} flex-row items-center ${layoutSpace.inlineGap}`}
        style={mobileMinimalCardSurface({tone:'danger',radius:embedded?radius.bubble:radius.dialog})}>
        <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
        <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>
          {reason()}
        </Text>
      </View>
    }</If>
    <If when={!busy() && !error() && message()===confirmInstall} else={
      <If when={!busy() && !error() && message() && !(embedded && !release())}>
        <Text accessibilityLiveRegion="polite" class={captionClass}>{message()}</Text>
      </If>
    }>
      <StatusHint label={confirmInstall} description="若已关闭安装界面，可再次打开确认。"
        trigger={<View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minHeight:mobileControlMetrics.sm.minHeight}}>
          <View class="shrink-0"><StatusDot tone="warning" activity="waiting" intensity="strong"/></View>
          <Text accessibilityLiveRegion="polite" class={captionClass} style={{minWidth:0,flexShrink:1}}>{confirmInstall}</Text>
        </View>}/>
    </If>
  </>;

  const render=(embedded=false)=><View testID="apk-update-card"
    class={embedded?`pt-3 border-t border-border/60 ${layoutSpace.inlineGap}`:`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`}
    style={embedded?undefined:mobileMinimalCardSurface()}>
    <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
      <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0,flexBasis:Math.round(144*textScale())}}>
        <Text role="header" accessibilityLevel={embedded?4:3} class={embedded?`${typeClass.label} text-foreground`:headingClass}>Android 更新</Text>
        <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`}>
          <Text accessibilityLiveRegion="polite" class={captionClass} style={tabular}>{'当前版本 '+(current??'未知')+(embedded && !busy() && !error() && !release() && message()?' · '+message():'')}</Text>
          <If when={release()}>{next=><PillBadge label={'新版 '+next().version} tone="success" size="sm"/>}</If>
        </View>
      </View>
      <Action size={embedded?"sm":"md"} touch centered
        variant={embedded || release()?'ghost':'secondary'}
        shape={embedded || release()?'default':'card'}
        leadingIcon="refresh" label="检查更新"
        disabled={busy()} busy={phase()==='checking'} busyLabel="正在检查"
        onPress={()=>void check('settings')}/>
    </View>
    <ReleaseNotes notes={release()?.notes} embedded={embedded}/>
    {renderFeedback(false,embedded)}
    <If when={release()}>{next=>
      <If when={phase()==='downloading'} else={
        <Action size="md" touch fullWidth centered variant="primary"
          disabled={busy()} busy={phase()==='installing'}
          busyLabel="正在打开安装"
          label={downloaded()===next().url?'打开安装界面':'下载并安装'}
          onPress={()=>void download()}/>
      }>
        <Action size="md" touch fullWidth centered variant="secondary" shape="card"
          label="取消下载" onPress={()=>cancelDownload()}/>
      </If>
    }</If>
  </View>;

  const renderPrompt=()=><AppSheet
    side="bottom"
    surface="canvas"
    open={Boolean(promptRelease())}
    detents={APP_SHEET_DETENTS.compact}
    closeOnEscape={phase()!=='installing'}
    closeOnBackdropPress={phase()!=='installing'}
    closeOnSwipe={phase()!=='installing'}
    accessibilityLabel={retainedPrompt.value()?'发现新版 Avaloon '+retainedPrompt.value()!.version:'发现新版'}
    onOpenChange={e=>{if(!e.open)void dismiss();}}
    onClose={retainedPrompt.clear}
    footerClass="w-full"
    footerStyle={{flexShrink:0}}
    footer={<If when={retainedPrompt.value()}>{rel=>
      <View testID="apk-prompt-footer" class={`border-t border-border/60 bg-background px-4 py-2 ${layoutSpace.inlineGap}`}
        style={windowSize().width>windowSize().height?{display:'grid',gridTemplateColumns:'minmax(0, 1fr) minmax(0, 1fr)'}:undefined}>
        <Action size="lg" touch fullWidth centered variant="primary"
          disabled={busy() || !prompt()} busy={phase()==='downloading' || phase()==='installing'}
          busyLabel={phase()==='downloading'?'正在下载更新':'正在打开安装'}
          label={downloaded()===rel().url?'打开安装界面':'下载并安装'}
          onPress={()=>void download()}/>
        <If when={phase()==='downloading'} else={
          <Action size="lg" touch fullWidth centered variant="ghost"
            label="忽略此版本"
            disabled={phase()==='installing' || !prompt()}
            onPress={()=>void dismiss()}/>
        }>
          <Action size="lg" touch fullWidth centered variant="secondary" shape="card"
            label="取消下载" onPress={()=>cancelDownload()}/>
        </If>
      </View>
    }</If>}>
    <If when={retainedPrompt.value()}>{rel=>{
      const dot=()=>statusDot()??{tone:'success' as SemanticTone,activity:'static' as const};
      return <View testID="apk-update-prompt" style={{flex:1,flexDirection:'column',minHeight:0}}>
        <AppSheetHeader
          title={'发现新版 Avaloon '+rel().version}
          titleLeading={<StatusDot tone={dot().tone} activity={dot().activity} intensity="strong"/>}
          closeLabel="关闭此版本提示"
          onClose={()=>void dismiss()}/>
        <AppScroll style={{flex:1,minHeight:0}}>
          <View class={`${layoutSpace.sheetPad} pt-1 ${layoutSpace.sectionGapMobile}`}>
            <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`} style={mobileMinimalCardSurface()}>
              <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
                <Text class={captionClass} style={tabular}>{'当前版本 '+(current??'未知')}</Text>
                <PillBadge label={'新版 '+rel().version} tone="success" size="sm"/>
              </View>
              <ReleaseNotes notes={rel().notes}/>
              {renderFeedback()}
            </View>
          </View>
        </AppScroll>
      </View>;
    }}</If>
  </AppSheet>;

  let startupChecked=false;
  if(options?.autoCheck!==false){
    effect(()=>{
      if(startupChecked)return;
      startupChecked=true;
      queueMicrotask(()=>{if(!lifetime.signal.aborted)void check('startup');});
    });
  }

  return {
    render,
    renderPrompt,
    statusDot,
    prompt:()=>Boolean(promptRelease()),
    release:()=>release(),
    phase:()=>phase(),
    received:()=>received(),
    total:()=>total(),
    percent:()=>percent(),
    message:()=>message(),
    error:()=>error(),
    check,
    download,
    cancelDownload,
    dismiss
  };
}
