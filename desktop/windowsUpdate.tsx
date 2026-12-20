import {appInfo,batch,computed,reduceMotion,signal,Storage,Text,View} from 'nsh';
import {Button,Tooltip,type AlertDialogOptions} from 'nsh/base';
import {getNativeTextEngine} from '../shared/nativeEngines';
import {formatAccessError,type RequestFn} from '../shared/request';
import {
  Action,AppContextMenu,AppMenuItem,AppMenuSeparator,Glyph,Spinner,
  captionClass,color,confirmAlert,dialogStyles,elevatedShadow,focusRingClass,
  layoutSpace,motion,pressScale,pressTransition,pushToast,springCurve,tabular,typeClass,typeScale
} from '../shared/ui';

export type Release={version:string;notes:string;url:string;sha256:string;signature:string;dismissed:boolean};

export type WindowsUpdateOptions={
  pollIntervalMs?:number;
  activeTasks?:()=>number;
  activeTerminals?:()=>number;
  beforeInstall?:()=>Promise<boolean>;
  quit?:()=>void;
};

export const DEFAULT_POLL_INTERVAL_MS=60*60*1000;
const dismissedKey='windows-update/dismissed-version';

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
  const current=appInfo().version;
  const pollIntervalMs=options?.pollIntervalMs??DEFAULT_POLL_INTERVAL_MS;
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

  const titleBarRelease=computed<Release|null>(()=>{
    const found=ready();
    if(!found || found.dismissed || isVersionDismissed(found.version,dismissedVersion()))return null;
    return found;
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
        const savedDismissed=await Storage.getItem(dismissedKey).catch(()=>dismissedVersion());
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

      batch(()=>{
        manual.set(false);
        release.set(found);
      });

      if(preparedKey===releaseKey(found)){
        ready.set(found);
        return;
      }

      preparing.set(true);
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
      const savedDismissed=await Storage.getItem(dismissedKey).catch(()=>dismissedVersion());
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

  async function dismiss(){
    const found=titleBarRelease();
    if(disposed || !found || saving() || installing() || confirming())return;
    const prevDismissed=dismissedVersion();
    const prevRelease=release();
    batch(()=>{
      saving.set(true);
      dismissedVersion.set(found.version);
      if(prevRelease && releaseKey(prevRelease)===releaseKey(found))release.set(null);
      message.set('');
      messageTone.set('muted');
    });
    try{
      await Storage.setItem(dismissedKey,found.version);
    }catch(e){
      if(!disposed){
        const err='无法忽略此版本：'+formatAccessError(e);
        batch(()=>{
          dismissedVersion.set(prevDismissed);
          if(!release() && prevRelease)release.set(prevRelease);
          messageTone.set('danger');
          message.set(err);
        });
        pushToast(err,'danger');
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
      const answer=await confirmAlert(buildInstallConfirmOptions(found,tasks,terminals));
      if(disposed || answer?.action!=='install')return false;
      if(options?.beforeInstall && !await options.beforeInstall())return false;
    }catch(e){
      if(!disposed){
        const err='确认更新失败：'+formatAccessError(e);
        batch(()=>{
          messageTone.set('danger');
          message.set(err);
        });
        pushToast(err,'danger');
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
        pushToast(err,'danger');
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
    isReady,
    check,
    showDetails,
    dismiss,
    requestInstall,
    start,
    dispose
  };
}

export type WindowsUpdate=ReturnType<typeof createWindowsUpdate>;

export function WindowsUpdateTitleBarButton(p:{update:WindowsUpdate;onOpenDetails:()=>void}){
  const u=p.update;
  return <If when={u.titleBarRelease()}>{rel=>{
    const summary=()=>summarizeReleaseNotes(rel().notes);
    const busy=()=>u.installing();
    const disabled=()=>u.installing() || u.saving() || u.confirming();
    const button=()=><Button
      testID="windows-update-button"
      accessibilityLabel={busy()?'正在更新到 v'+rel().version:'更新到 v'+rel().version}
      accessibilityHint="点击安装并重启，右键打开菜单"
      busy={busy()}
      disabled={disabled()}
      tooltip={<Tooltip
        class={`max-w-[300px] bg-popover border border-border rounded-[10px] ${layoutSpace.rowPad}`+(reduceMotion()?'':' transition')}
        startingClass={reduceMotion()?'opacity-0':'opacity-0 scale-95'}
        endingClass={reduceMotion()?'opacity-0':'opacity-0 scale-95'}
        style={{boxShadow:elevatedShadow(),...(reduceMotion()?{}:{transitionDuration:motion.instant,transitionTimingFunction:springCurve})}}>
        <View class="gap-1">
          <Text class={`${typeClass.caption} font-semibold text-foreground`}>{'Avalonz v'+rel().version+' 更新说明'}</Text>
          <If when={summary()}>{text=><Text class={captionClass}>{text()}</Text>}</If>
          <Text class={`${typeClass.micro} text-muted-foreground`}>点击安装并重启，右键打开菜单</Text>
        </View>
      </Tooltip>}
      onPress={()=>void u.requestInstall(rel())}
      class={'flex-row items-center justify-center gap-2 px-3 py-1 rounded-full border border-action-soft-foreground/20 bg-action-soft hover:bg-action-soft-hover active:bg-action-soft-active disabled:opacity-65 '+focusRingClass}
      activeStyle={disabled()?undefined:pressScale(true)}
      style={{
        minHeight:24,
        flexShrink:0,
        ...pressTransition(true)
      }}>
      <View accessible={false} style={{flexShrink:0}}>
        <If when={busy()} else={<Glyph name="down" size={12} tone="action-soft" strokeWidth={2.2}/>}>
          <Spinner size={12} tone="action-soft"/>
        </If>
      </View>
      <Text class={`${typeClass.micro} font-semibold text-action-soft-foreground`} style={{...tabular,numberOfLines:1}}>
        {busy()?'正在更新…':'更新到 v'+rel().version}
      </Text>
    </Button>;

    return <AppContextMenu minWidth={172} trigger={button()}>
      <AppMenuItem size="sm" icon="file" label="完整更新说明"
        onSelect={()=>{u.showDetails(rel());p.onOpenDetails();}}/>
      <AppMenuSeparator/>
      <AppMenuItem size="sm" icon="close" label="忽略此版本"
        disabled={disabled()}
        onSelect={()=>void u.dismiss()}/>
    </AppContextMenu>;
  }}</If>;
}

export function WindowsUpdateSettings(p:{update:WindowsUpdate}){
  const u=p.update;
  return <View class="gap-3">
    <View class="flex-row items-center justify-between gap-2">
      <View class="gap-1 flex-1" style={{minWidth:0}}>
        <Text role="header" class="text-foreground" style={dialogStyles.title}>Avalonz Windows 版</Text>
        <Text class={captionClass} style={{...dialogStyles.description,...tabular}}>{u.current?'当前 v'+u.current:'当前版本未知'}</Text>
      </View>
      <Action centered label="检查更新" busy={u.manual()} busyLabel="检查中"
        disabled={u.manual() || u.preparing() || u.installing() || u.saving() || u.confirming()}
        onPress={()=>void u.check(true)}/>
    </View>
    <If when={u.release()}>{rel=>{
      const isPreparing=()=>u.preparing();
      const isInstalling=()=>u.installing();
      const readyForRelease=()=>u.isReady(rel());
      const statusText=()=>isInstalling()
        ? 'Avalonz 将退出，静默安装后自动重启。'
        : isPreparing()
          ? '后台下载并校验安装包'
          : readyForRelease()
            ? '安装包已就绪。确认后静默安装并自动重启。'
            : '预下载未完成。可点"下载并安装"重试。';
      return <View class={`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`}>
        <View class="gap-1">
          <Text role="header" class="text-foreground" style={dialogStyles.title}>{'v'+rel().version+' 更新说明'}</Text>
          <Text class={captionClass} style={dialogStyles.description}>{statusText()}</Text>
        </View>
        <Text class="text-foreground" style={{...typeScale.label,fontWeight:400}}>{rel().notes}</Text>
        <View style={dialogStyles.actions}>
          <Action variant="primary"
            label={readyForRelease()?'更新并重启':'下载并安装'}
            busy={isPreparing() || isInstalling()}
            busyLabel={isInstalling()?'更新中':'准备中'}
            disabled={isPreparing() || isInstalling() || u.saving() || u.confirming()}
            onPress={()=>void u.requestInstall(rel())}/>
        </View>
      </View>;
    }}</If>
    <If when={u.message()}>{msg=><Text accessibilityLiveRegion="polite"
      class={u.messageTone()==='danger'?`${typeClass.caption} text-destructive`:captionClass} style={dialogStyles.description}>{msg()}</Text>}</If>
  </View>;
}
