import {appInfo,batch,computed,linkedSignal,platform,reduceMotion,signal,Storage,Text,View,windowSize} from 'nsh';
import {Button,type AlertDialogOptions} from 'nsh/base';
import {getNativeTextEngine} from '../shared/nativeEngines';
import {formatAccessError,type RequestFn} from '../shared/request';
import {
  Action,AppPopover,AppProgress,AppScroll,Glyph,Spinner,StatusDot,TextView,
  captionClass,color,confirmAlert,dialogStyles,easeOutCurve,focusRingClass,headingClass,
  layoutSpace,mono,motion,pressScale,pressTransition,pushToast,radius,space,tabular,tooltip,typeClass,typeScale,
  type SemanticTone,type TextViewStyles
} from '../shared/ui';
import {openExternalLink} from './WorkbenchUI';

export type Release={version:string;notes:string;url:string;sha256:string;signature:string;dismissed:boolean};

export type UpdateStatusDot={
  tone:SemanticTone;
  activity?:'static'|'running'|'waiting';
  pulse?:boolean;
};

export type WindowsUpdateStorage={
  getItem:(key:string)=>Promise<string|null>;
  setItem:(key:string,value:string)=>Promise<void>;
  removeItem:(key:string)=>Promise<void>;
};

export type WindowsUpdateOptions={
  current?:string;
  pollIntervalMs?:number;
  activeTasks?:()=>number;
  activeTerminals?:()=>number;
  beforeInstall?:()=>Promise<boolean>;
  quit?:()=>void;
  storage?:WindowsUpdateStorage;
  confirm?:(options:AlertDialogOptions)=>Promise<{action:string|null}>;
  notify?:(text:string,tone?:SemanticTone)=>void;
};

export const DEFAULT_POLL_INTERVAL_MS=60*60*1000;
const dismissedKey='windows-update/dismissed-version';

const releaseNotesMarkdownOptions={math:false,html:false} as const;
const releaseNotesStyleCache=new Map<string,TextViewStyles>();

function releaseNotesStyles():TextViewStyles{
  const ink=color.ink;
  const codeBg=color.source;
  const key=ink+'\0'+codeBg;
  const cached=releaseNotesStyleCache.get(key);
  if(cached)return cached;
  if(releaseNotesStyleCache.size>=16)releaseNotesStyleCache.clear();
  const base={fontSize:typeScale.label.fontSize,lineHeight:20} as const;
  const monoStyle={...mono,color:ink};
  const built:TextViewStyles={
    root:{...base,color:ink},
    paragraph:{...base,color:ink,marginTop:0,marginBottom:space.xs},
    heading:{...base,fontWeight:600,color:ink,marginTop:space.sm,marginBottom:space.xs},
    heading1:{...typeScale.heading,fontWeight:600,color:ink},
    heading2:{...typeScale.label,fontWeight:600,color:ink},
    heading3:{...typeScale.label,fontWeight:600,color:ink},
    codeBlock:{backgroundColor:codeBg,borderRadius:radius.control,borderWidth:0,padding:space.sm},
    codeBlockCode:{...monoStyle,lineHeight:typeScale.heading.lineHeight},
    code:{...monoStyle,backgroundColor:codeBg,borderRadius:space.xs,paddingHorizontal:space.xs}
  };
  releaseNotesStyleCache.set(key,built);
  return built;
}

function isVersionDismissed(version:string,dismissed:string|null):boolean{
  if(!dismissed)return false;
  const native=getNativeTextEngine();
  if(!native)throw new Error('TextEngine 原生模块未注册');
  const cmp=native.compareVersions(version,dismissed);
  if(cmp===null)return version===dismissed;
  return cmp<=0;
}

function releaseKey(r:Pick<Release,'version'|'sha256'>):string{
  return r.version+'\0'+r.sha256;
}

export function summarizeReleaseNotes(notes:string,maxLines=4,maxChars=160):string{
  const lines=notes.replace(/\r\n?/g,'\n').split('\n').map(line=>line.trim()).filter(Boolean);
  if(lines.length===0)return '';
  const selected=lines.slice(0,maxLines);
  const clippedLines=lines.length>maxLines;
  const joined=selected.join('\n');
  if(joined.length>maxChars){
    return joined.slice(0,Math.max(1,maxChars-1)).trimEnd()+'…';
  }
  return clippedLines?joined+'…':joined;
}

export function buildInstallConfirmOptions(release:Release,activeTasks:number,activeTerminals:number):AlertDialogOptions{
  const tasks=Math.max(0,Math.floor(activeTasks));
  const terminals=Math.max(0,Math.floor(activeTerminals));
  const running=[
    tasks>0?tasks+' 项任务':'',
    terminals>0?terminals+' 个终端':''
  ].filter(Boolean);
  const busy=running.length>0;
  return {
    title:busy?'仍要更新到 v'+release.version+'？':'更新到 v'+release.version+'？',
    description:busy
      ? '更新将中断运行中的 '+running.join('、')+'。Avalonz 将退出，静默安装后自动重启。'
      : 'Avalonz 将退出，静默安装后自动重启。',
    closeOnEscape:true,
    closeOnBackdropPress:true,
    actions:[
      {id:'cancel',label:'取消',role:'cancel'},
      {id:'install',label:busy?'仍要更新并重启':'更新并重启',role:busy?'destructive':'default'}
    ]
  };
}

export function createWindowsUpdate(request:RequestFn,options?:WindowsUpdateOptions){
  const current=options?.current??appInfo().version??'';
  const pollIntervalMs=options?.pollIntervalMs??DEFAULT_POLL_INTERVAL_MS;
  const storage=options?.storage??Storage;
  const confirm=options?.confirm??confirmAlert;
  const notify=options?.notify??pushToast;
  const release=signal<Release|null>(null);
  const ready=signal<Release|null>(null);
  const dismissedVersion=signal<string|null>(null);
  const manual=signal(false);
  const preparing=signal(false);
  const confirming=signal(false);
  const saving=signal(false);
  const installing=signal(false);
  const message=signal('');
  const messageTone=signal<'muted'|'danger'>('muted');

  let disposed=false;
  let started=false;
  let pollTimer:ReturnType<typeof setInterval>|undefined;
  let bgChecking=false;
  let bgSeq=0;
  let checkSeq=0;
  let preparedKey:string|null=null;
  const inFlightPrepares=new Map<string,Promise<void>>();

  function isDismissed(target?:Release|null):boolean{
    const item=target??release()??ready();
    if(!item)return false;
    return Boolean(item.dismissed || isVersionDismissed(item.version,dismissedVersion()));
  }

  const titleBarRelease=computed<Release|null>(()=>{
    const found=ready();
    if(!found || isDismissed(found))return null;
    return found;
  });

  const statusDot=computed(():UpdateStatusDot|undefined=>{
    if(manual() || preparing() || installing()){
      return {tone:'primary',activity:'running'};
    }
    if(messageTone()==='danger' && message()){
      return {tone:'danger',activity:'static'};
    }
    const found=titleBarRelease()??(release() && !isDismissed(release())?release():null);
    if(found){
      return {tone:'success',activity:'static'};
    }
    return undefined;
  });

  function isReady(target?:Release|null):boolean{
    const item=target??release();
    const currentReady=ready();
    return Boolean(item && currentReady && releaseKey(item)===releaseKey(currentReady));
  }

  async function ensurePrepared(target:Release):Promise<void>{
    const key=releaseKey(target);
    if(preparedKey===key)return;
    let pending=inFlightPrepares.get(key);
    if(!pending){
      const task=(async()=>{
        await request('/windows-update/prepare',target);
        if(!disposed)preparedKey=key;
      })();
      inFlightPrepares.set(key,task);
      const releaseEntry=()=>{if(inFlightPrepares.get(key)===task)inFlightPrepares.delete(key);};
      void task.then(releaseEntry,releaseEntry);
      pending=task;
    }
    await pending;
  }

  async function check(fromSettings:boolean){
    if(disposed || installing() || saving() || confirming())return;
    if(fromSettings){
      if(manual())return;
      const seq=++checkSeq;
      batch(()=>{
        manual.set(true);
        preparing.set(false);
        message.set('');
        messageTone.set('muted');
      });
      let found:Release|null=null;
      try{
        const savedDismissed=await storage.getItem(dismissedKey).catch(()=>dismissedVersion());
        if(disposed || seq!==checkSeq)return;
        if(!saving())dismissedVersion.set(savedDismissed);
        found=await request<Release|null>('/windows-update/check',{current,dismissed:null});
        if(disposed || seq!==checkSeq)return;
      }catch(e){
        if(!disposed && seq===checkSeq){
          batch(()=>{
            manual.set(false);
            messageTone.set('danger');
            message.set('检查更新失败：'+formatAccessError(e));
          });
        }
        return;
      }

      if(!found){
        batch(()=>{
          manual.set(false);
          release.set(null);
          ready.set(null);
          preparedKey=null;
          messageTone.set('muted');
          message.set('暂无更新');
        });
        return;
      }

      const alreadyPrepared=preparedKey===releaseKey(found);
      batch(()=>{
        manual.set(false);
        release.set(found);
        if(alreadyPrepared){
          ready.set(found);
        }else{
          ready.set(null);
          preparing.set(true);
        }
      });

      if(alreadyPrepared)return;

      try{
        await ensurePrepared(found);
        if(disposed || seq!==checkSeq)return;
        ready.set(found);
      }catch(e){
        if(!disposed && seq===checkSeq){
          batch(()=>{
            messageTone.set('danger');
            message.set('准备更新失败：'+formatAccessError(e));
          });
        }
      }finally{
        if(!disposed && seq===checkSeq)preparing.set(false);
      }
      return;
    }

    if(bgChecking || manual() || preparing())return;
    bgChecking=true;
    const myBgSeq=++bgSeq;
    const seq=++checkSeq;
    try{
      const savedDismissed=await storage.getItem(dismissedKey).catch(()=>dismissedVersion());
      if(disposed || seq!==checkSeq)return;
      if(!saving())dismissedVersion.set(savedDismissed);
      const found=await request<Release|null>('/windows-update/check',{current,dismissed:savedDismissed});
      if(disposed || seq!==checkSeq)return;
      if(!found){
        batch(()=>{
          ready.set(null);
          release.set(null);
          preparedKey=null;
        });
        return;
      }
      if(found.dismissed || isVersionDismissed(found.version,dismissedVersion()))return;

      if(preparedKey===releaseKey(found)){
        batch(()=>{
          ready.set(found);
          release.set(found);
        });
        return;
      }

      await ensurePrepared(found);
      if(disposed || seq!==checkSeq)return;
      if(isVersionDismissed(found.version,dismissedVersion()))return;
      batch(()=>{
        ready.set(found);
        release.set(found);
      });
    }catch{
      // Background checks and pre-downloads stay silent until the next poll cycle.
    }finally{
      if(myBgSeq===bgSeq)bgChecking=false;
    }
  }

  function showDetails(target?:Release|null){
    if(disposed)return;
    const found=target??titleBarRelease()??ready()??release();
    if(!found)return;
    batch(()=>{
      release.set(found);
      message.set('');
      messageTone.set('muted');
    });
  }

  async function dismiss(target?:Release|null){
    const found=target??titleBarRelease()??release()??ready();
    if(disposed || !found || saving() || installing() || confirming() || isDismissed(found))return;
    const prevDismissed=dismissedVersion();
    batch(()=>{
      saving.set(true);
      dismissedVersion.set(found.version);
      message.set('');
      messageTone.set('muted');
    });
    try{
      await storage.setItem(dismissedKey,found.version);
    }catch(e){
      if(!disposed){
        const err='无法忽略此版本：'+formatAccessError(e);
        batch(()=>{
          dismissedVersion.set(prevDismissed);
          messageTone.set('danger');
          message.set(err);
        });
        notify(err,'danger');
      }
    }finally{
      if(!disposed)saving.set(false);
    }
  }

  async function restoreReminder(){
    const curRelease=release();
    const curReady=ready();
    const hasDismissed=Boolean(dismissedVersion() || curRelease?.dismissed || curReady?.dismissed);
    if(disposed || !hasDismissed || saving() || installing() || confirming())return;
    const prevDismissed=dismissedVersion();
    const prevRelease=curRelease;
    const prevReady=curReady;
    batch(()=>{
      saving.set(true);
      dismissedVersion.set(null);
      if(curRelease?.dismissed)release.set({...curRelease,dismissed:false});
      if(curReady?.dismissed)ready.set({...curReady,dismissed:false});
      message.set('');
      messageTone.set('muted');
    });
    try{
      await storage.removeItem(dismissedKey);
    }catch(e){
      if(!disposed){
        const err='无法恢复标题栏提醒：'+formatAccessError(e);
        batch(()=>{
          dismissedVersion.set(prevDismissed);
          const latestRelease=release();
          if(prevRelease && latestRelease && releaseKey(latestRelease)===releaseKey(prevRelease)){
            release.set(prevRelease);
          }
          const latestReady=ready();
          if(prevReady && latestReady && releaseKey(latestReady)===releaseKey(prevReady)){
            ready.set(prevReady);
          }
          messageTone.set('danger');
          message.set(err);
        });
        notify(err,'danger');
      }
    }finally{
      if(!disposed)saving.set(false);
    }
  }

  async function requestInstall(target?:Release|null):Promise<boolean>{
    const found=target??titleBarRelease()??ready()??release();
    if(disposed || !found || confirming() || installing() || saving())return false;
    confirming.set(true);
    try{
      const tasks=options?.activeTasks?.()??0;
      const terminals=options?.activeTerminals?.()??0;
      const answer=await confirm(buildInstallConfirmOptions(found,tasks,terminals));
      if(disposed || answer?.action!=='install')return false;
      if(options?.beforeInstall && !await options.beforeInstall())return false;
    }catch(e){
      if(!disposed){
        const err='确认更新失败：'+formatAccessError(e);
        batch(()=>{
          messageTone.set('danger');
          message.set(err);
        });
        notify(err,'danger');
      }
      return false;
    }finally{
      if(!disposed)confirming.set(false);
    }

    if(disposed || installing() || saving())return false;

    batch(()=>{
      installing.set(true);
      message.set('');
      messageTone.set('muted');
    });
    try{
      await request('/windows-update/install',found);
      if(disposed)return false;
      batch(()=>{
        messageTone.set('muted');
        message.set('正在退出 Avalonz');
      });
      options?.quit?.();
      return true;
    }catch(e){
      if(!disposed){
        const err='启动更新失败：'+formatAccessError(e);
        batch(()=>{
          installing.set(false);
          messageTone.set('danger');
          message.set(err);
        });
        notify(err,'danger');
      }
      return false;
    }
  }

  function start(){
    if(disposed || started)return;
    started=true;
    void check(false);
    if(Number.isFinite(pollIntervalMs) && pollIntervalMs>0){
      pollTimer=setInterval(()=>{
        if(!disposed)void check(false);
      },pollIntervalMs);
    }
  }

  function dispose(){
    if(disposed)return;
    disposed=true;
    if(pollTimer!==undefined){
      clearInterval(pollTimer);
      pollTimer=undefined;
    }
  }

  return {
    current,
    release,
    ready,
    titleBarRelease,
    dismissedVersion,
    manual,
    preparing,
    confirming,
    saving,
    installing,
    message,
    messageTone,
    statusDot,
    isReady,
    isDismissed,
    check,
    showDetails,
    dismiss,
    restoreReminder,
    requestInstall,
    start,
    dispose
  };
}

export type WindowsUpdate=ReturnType<typeof createWindowsUpdate>;

function VersionCompare(p:{current:string;next:string}){
  return <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
    <Text class={`${typeClass.caption} text-muted-foreground`} style={tabular}>
      {p.current?'v'+p.current:'未知版本'}
    </Text>
    <View accessible={false} style={{flexShrink:0}}>
      <Glyph name="chevronRight" size={11} tone="muted"/>
    </View>
    <View class="px-2 py-1 rounded-md bg-action-soft">
      <Text class={`${typeClass.micro} font-semibold text-action-soft-foreground`} style={tabular}>
        {'v'+p.next}
      </Text>
    </View>
  </View>;
}

function UpdateNotesMarkdown(p:{markdown:string}){
  const content=computed(()=>p.markdown.trim());
  return <If when={content()} else={<Text class={captionClass}>暂无更新说明</Text>}>
    {md=><TextView selectable markdown={md()} options={releaseNotesMarkdownOptions}
      styles={releaseNotesStyles()}
      codeBlockScrollbar={platform.desktop}
      tableScrollbar={platform.desktop}
      onLinkPress={e=>{void openExternalLink(e.url);}}/>}
  </If>;
}

export function WindowsUpdateTitleBarButton(p:{update:WindowsUpdate;onOpenDetails:()=>void;focused?:boolean}){
  const u=p.update;
  const open=linkedSignal(()=>{
    void u.titleBarRelease();
    return false;
  });
  return <If when={u.titleBarRelease()}>{rel=>{
    const busy=()=>u.installing();
    const disabled=()=>u.installing() || u.saving() || u.confirming();
    const isFocused=()=>p.focused!==false;
    const popoverWidth=()=>Math.min(360,Math.max(280,windowSize().width-space.xxl));
    const notesMaxHeight=()=>Math.min(220,Math.max(120,Math.round(windowSize().height*0.34)));
    const tipText=()=>busy()
      ? '正在更新到 v'+rel().version
      : 'Avalonz v'+rel().version+' 已就绪，点击查看更新说明';

    return <AppPopover
      open={open()}
      onOpenChange={e=>{
        if(e.open && disabled())return;
        open.set(e.open);
      }}
      placement="bottom"
      align="end"
      offset={space.sm}
      margin={space.md}
      padding={0}
      width={popoverWidth()}
      style={{flexShrink:0}}
      popupStyle={{maxWidth:'100%'}}
      trigger={
        <Button
          testID="windows-update-button"
          accessibilityLabel={busy()?'正在更新到 v'+rel().version:'更新到 v'+rel().version}
          accessibilityHint="点击查看更新说明与操作"
          expanded={open()}
          hasPopup
          busy={busy()}
          disabled={disabled()}
          tooltip={!open()?tooltip(tipText()):undefined}
          class={'flex-row items-center justify-center gap-2 px-3 py-1 rounded-full border border-action-soft-foreground/20 bg-action-soft hover:bg-action-soft-hover active:bg-action-soft-active aria-expanded:bg-action-soft-active disabled:opacity-65 '+focusRingClass}
          activeStyle={disabled()?undefined:pressScale(true)}
          style={{
            minHeight:24,
            flexShrink:0,
            opacity:isFocused() || open()?1:0.72,
            ...(reduceMotion()?{}:{
              ...pressTransition(true),
              transitionProperty:'transform, background-color, border-color, box-shadow, opacity'
            })
          }}>
          <View accessible={false} style={{flexShrink:0}}>
            <If when={busy()} else={<Glyph name="down" size={12} tone="action-soft" strokeWidth={2.2}/>}>
              <Spinner size={12} tone="action-soft"/>
            </If>
          </View>
          <Text class={`${typeClass.micro} font-semibold text-action-soft-foreground`} style={{...tabular,numberOfLines:1}}>
            {busy()?'正在更新...':'更新到 v'+rel().version}
          </Text>
          <If when={!busy()}>
            <View accessible={false} style={{
              flexShrink:0,
              transform:[{rotate:open()?'180deg':'0deg'}],
              ...(reduceMotion()?{}:{transitionProperty:'transform',transitionDuration:motion.instant,transitionTimingFunction:easeOutCurve})
            }}>
              <Glyph name="chevronDown" size={11} tone="action-soft" strokeWidth={2.2}/>
            </View>
          </If>
        </Button>
      }>
      <View testID="windows-update-popover" class={`${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`}>
        <View class="gap-1">
          <View class="flex-row flex-wrap items-center justify-between gap-2">
            <View class="flex-row items-center gap-2" style={{minWidth:0}}>
              <View style={{flexShrink:0}}>
                <StatusDot tone={busy()?'primary':'success'} activity={busy()?'running':'static'}/>
              </View>
              <Text role="header" accessibilityLevel={3} class={headingClass}>
                {busy()?'正在启动更新':'发现新版本'}
              </Text>
            </View>
            <VersionCompare current={u.current??''} next={rel().version}/>
          </View>
          <Text class={captionClass}>
            {busy()?'Avalonz 将退出，静默安装后自动重启。':'安装包已就绪，确认后将静默安装并自动重启。'}
          </Text>
        </View>
        <View class="rounded-[10px] bg-sidebar/55 border border-border/70 overflow-hidden">
          <AppScroll style={{maxHeight:notesMaxHeight()}} contentClass={layoutSpace.rowPad}>
            <UpdateNotesMarkdown markdown={rel().notes}/>
          </AppScroll>
        </View>
        <View class="flex-row flex-wrap items-center justify-between gap-2 pt-2 border-t border-border/60">
          <View class="flex-row flex-wrap items-center gap-1">
            <Action size="sm" variant="ghost" leadingIcon="file" label="完整说明"
              onPress={()=>{open.set(false);u.showDetails(rel());p.onOpenDetails();}}/>
            <Action size="sm" variant="ghost" label="忽略此版本"
              disabled={disabled()}
              onPress={()=>{open.set(false);void u.dismiss(rel());}}/>
          </View>
          <Action variant="primary" label="更新并重启"
            busy={busy()} busyLabel="更新中"
            disabled={disabled()}
            onPress={()=>{open.set(false);void u.requestInstall(rel());}}/>
        </View>
      </View>
    </AppPopover>;
  }}</If>;
}

const cardClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;

export function WindowsUpdateSettings(p:{update:WindowsUpdate;compact?:boolean}){
  const u=p.update;
  const compact=()=>!!p.compact;
  const isChecking=()=>u.manual();
  const isPreparing=()=>u.preparing();
  const isInstalling=()=>u.installing();
  const isBusy=()=>isChecking() || isPreparing() || isInstalling();
  const actionDisabled=()=>isBusy() || u.saving() || u.confirming();
  const errorMessage=()=>u.messageTone()==='danger'?u.message():'';
  const showOverviewProgress=()=>isChecking() || ((isPreparing() || isInstalling()) && !u.release());

  const overviewDot=computed(():UpdateStatusDot|undefined=>{
    if(isBusy())return {tone:'primary',activity:'running'};
    if(errorMessage())return {tone:'danger',activity:'static'};
    const rel=u.release();
    if(!rel)return undefined;
    return u.isDismissed(rel)
      ? {tone:'muted',activity:'static'}
      : {tone:'success',activity:'static'};
  });

  const overviewSummary=computed(()=>{
    const rel=u.release();
    if(isChecking())return '正在检查更新...';
    if(isInstalling())return u.message() || (rel?'正在更新到 v'+rel.version:'正在启动更新');
    if(isPreparing())return rel?'发现 v'+rel.version+'，正在准备安装包':'正在准备更新安装包';
    if(errorMessage())return rel?'v'+rel.version+' 更新未完成':'上次检查更新失败';
    if(rel){
      if(u.isDismissed(rel)){
        return u.isReady(rel)?'v'+rel.version+' 已就绪（已忽略标题栏提醒）':'已忽略 v'+rel.version+' 的标题栏提醒';
      }
      return u.isReady(rel)?'新版本 v'+rel.version+' 已就绪':'发现新版本 v'+rel.version;
    }
    return u.message() || '后台会自动检查更新，也可随时手动检查。';
  });

  return <View testID="windows-update-settings" class={layoutSpace.sectionGapDesktop}>
    <View testID="windows-update-overview-card" class={cardClass}>
      <View class={compact()?'gap-3':'flex-row items-center justify-between gap-3'}>
        <View class="gap-1 flex-1" style={{minWidth:0}}>
          <View class="flex-row flex-wrap items-center gap-2">
            <Text role="header" accessibilityLevel={3} class={headingClass}>Avalonz Windows 版</Text>
            <View class="px-2 py-1 rounded-md bg-muted/75" style={{flexShrink:0}}>
              <Text class={`${typeClass.micro} font-medium text-muted-foreground`} style={tabular}>
                {u.current?'当前 v'+u.current:'当前版本未知'}
              </Text>
            </View>
          </View>
          <View class="flex-row items-center gap-2" style={{minWidth:0}}>
            <If when={overviewDot()}>
              {dot=><View style={{flexShrink:0}}><StatusDot tone={dot().tone} activity={dot().activity}/></View>}
            </If>
            <Text accessibilityLiveRegion="polite"
              class={`flex-1 ${errorMessage()?`${typeClass.caption} text-destructive`:captionClass}`}
              style={{minWidth:0}}>
              {overviewSummary()}
            </Text>
          </View>
        </View>
        <Action centered fullWidth={compact()} label="检查更新"
          busy={isChecking()} busyLabel="检查中"
          disabled={actionDisabled()}
          onPress={()=>void u.check(true)}/>
      </View>
      <If when={showOverviewProgress()}>
        <AppProgress indeterminate tone="primary" class="w-full"
          accessibilityLabel={isChecking()?'正在检查更新':isInstalling()?'正在启动更新':'正在准备更新安装包'}/>
      </If>
    </View>

    <If when={errorMessage()}>{err=>
      <View testID="windows-update-error-card"
        class={`rounded-[10px] bg-destructive/10 ${layoutSpace.cardPadDesktop} ${layoutSpace.inlineGap}`}
        style={{borderWidth:1,borderColor:color.tintDangerBorder}}>
        <View class="flex-row items-start gap-2" style={{minWidth:0}}>
          <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="danger" activity="static"/></View>
          <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>
            {err()}
          </Text>
        </View>
        <View style={compact()?undefined:dialogStyles.actions}>
          <Action size="sm" centered fullWidth={compact()} label="重新检查"
            disabled={actionDisabled()}
            onPress={()=>void u.check(true)}/>
        </View>
      </View>
    }</If>

    <If when={u.release()}>{rel=>{
      const readyForRelease=()=>u.isReady(rel());
      const dismissed=()=>u.isDismissed(rel());
      const releaseDot=():UpdateStatusDot=>{
        if(isPreparing() || isInstalling())return {tone:'primary',activity:'running'};
        if(errorMessage() && !readyForRelease())return {tone:'danger',activity:'static'};
        if(readyForRelease())return {tone:'success',activity:'static'};
        return {tone:'muted',activity:'static'};
      };
      const statusText=()=>isInstalling()
        ? (u.message() || 'Avalonz 将退出，静默安装后自动重启。')
        : isPreparing()
          ? '正在后台下载并校验安装包，完成后即可安装。'
          : readyForRelease()
            ? (dismissed()?'安装包已就绪，已隐藏标题栏提醒，仍可在此随时安装。':'安装包已就绪，确认后将静默安装并自动重启。')
            : '预下载未完成，可点击「下载并安装」重试。';

      return <View testID="windows-update-release-card" class={cardClass}>
        <View class="gap-1">
          <View class="flex-row flex-wrap items-center justify-between gap-2">
            <View class="flex-row items-center gap-2" style={{minWidth:0}}>
              <View style={{flexShrink:0}}>
                <StatusDot tone={releaseDot().tone} activity={releaseDot().activity}/>
              </View>
              <Text role="header" accessibilityLevel={3} class={headingClass}>{'v'+rel().version+' 更新说明'}</Text>
            </View>
            <View class="flex-row flex-wrap items-center gap-2" style={{flexShrink:0}}>
              <VersionCompare current={u.current??''} next={rel().version}/>
              <If when={dismissed()}>
                <View class="px-2 py-1 rounded-full bg-muted/80" style={{flexShrink:0}}>
                  <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>已忽略标题栏提醒</Text>
                </View>
              </If>
            </View>
          </View>
          <Text class={captionClass}>{statusText()}</Text>
        </View>

        <If when={isPreparing() || isInstalling()}>
          <AppProgress indeterminate tone="primary" class="w-full"
            accessibilityLabel={isInstalling()?'正在启动更新':'后台下载并校验安装包'}/>
        </If>

        <View testID="windows-update-notes" class={`rounded-[10px] bg-sidebar/55 border border-border/70 ${layoutSpace.rowPad}`}>
          <UpdateNotesMarkdown markdown={rel().notes}/>
        </View>

        <If when={compact()} else={
          <View class="flex-row flex-wrap items-center justify-between gap-2 pt-1">
            <Action variant="ghost"
              label={dismissed()?'恢复标题栏提醒':'忽略此版本'}
              busy={u.saving()}
              busyLabel={dismissed()?'恢复中':'保存中'}
              disabled={isInstalling() || u.saving() || u.confirming()}
              onPress={()=>void (dismissed()?u.restoreReminder():u.dismiss(rel()))}/>
            <Action variant="primary"
              label={readyForRelease()?'更新并重启':'下载并安装'}
              busy={isPreparing() || isInstalling()}
              busyLabel={isInstalling()?'更新中':'准备中'}
              disabled={isPreparing() || isInstalling() || u.saving() || u.confirming()}
              onPress={()=>void u.requestInstall(rel())}/>
          </View>
        }>
          <View class="gap-2 pt-1">
            <Action variant="primary" centered fullWidth
              label={readyForRelease()?'更新并重启':'下载并安装'}
              busy={isPreparing() || isInstalling()}
              busyLabel={isInstalling()?'更新中':'准备中'}
              disabled={isPreparing() || isInstalling() || u.saving() || u.confirming()}
              onPress={()=>void u.requestInstall(rel())}/>
            <Action variant="ghost" centered fullWidth
              label={dismissed()?'恢复标题栏提醒':'忽略此版本'}
              busy={u.saving()}
              busyLabel={dismissed()?'恢复中':'保存中'}
              disabled={isInstalling() || u.saving() || u.confirming()}
              onPress={()=>void (dismissed()?u.restoreReminder():u.dismiss(rel()))}/>
          </View>
        </If>
      </View>;
    }}</If>
  </View>;
}
