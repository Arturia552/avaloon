import {appInfo,batch,cleanup,Clipboard,computed,effect,linkedSignal,platform,reduceMotion,signal,Text,untracked,View,type JSX,type Signal} from 'nsh';
import {
  authAccountFingerprint,
  authModeLabel,
  authPlanLabel,
  authProviderFullLabel,
  formatAuthModeDetail,
  isAuthLoginActive,
  type AuthAccount,
  type AuthLoginSession,
  type AuthMode,
  type AuthProviderId,
  type ProviderAuthStatus
} from '../shared/auth';
import {formatRelativeAge,quotaSeverity,tightestWindow,type QuotaProviderId} from '../shared/quota';
import {
  Action,AppMenu,AppMenuItem,AppMenuSeparator,AppScroll,AppSelect,AppTab,AppTabs,Collapsible,IconButton,
  SkeletonBlock,StatusDot,captionClass,codeFont,color,confirmAlert,createDelayedReveal,dialogStyles,
  hapticNotify,hapticSelection,headingClass,layoutSpace,mobileMinimalCardSurface,pushToast,radius,space,spring,tabular,textScale,toneTextClass,tooltip,typeClass,typeScale
} from '../shared/ui';
import {GitHubAuthCard} from './components/GitHubAuthCard';
import {QuotaDetailBody,QuotaProviderDetail} from './components/QuotaPanel';
import type {AuthActionKind,AuthStore} from './store/authStore';
import type {QuotaStore} from './store/quotaStore';
import {formatAccessError,isAbortError,type RequestFn} from '../shared/request';

export type RuntimeMachineOption={
  id:string;
  name:string;
  remote:boolean;
};

type CliStatus={
  ready:boolean;
  version:string;
  minVersion?:string;
  versionSupported?:boolean;
  unavailable?:boolean;
  authMode?:AuthMode;
  account?:AuthAccount|null;
};
type AntigravityStatus={
  ready?:boolean;
  version:string;
  minVersion?:string;
  versionSupported?:boolean;
  authMode?:AuthMode;
  account?:AuthAccount|null;
};
type System={release:string;schema:number;git:string;codex:CliStatus;antigravity?:AntigravityStatus;state:string;active?:number};
type BadgeTone='success'|'warning'|'muted';

function resolveAccountDisplay(
  account?:AuthAccount|null,
  authMode?:AuthMode
):{primary:string;tag:string;tooltip:string}{
  const identity=(account?.email || account?.name || account?.label || account?.accountId || '').trim();
  const mode=authModeLabel(authMode);
  const plan=authPlanLabel(account?.plan);
  if(identity){
    const tag=formatAuthModeDetail({authMode,account});
    const showTag=tag && !identity.toLowerCase().includes(tag.toLowerCase())?tag:'';
    return {
      primary:identity,
      tag:showTag,
      tooltip:showTag?`${identity} · ${showTag}`:identity
    };
  }
  if(mode){
    const showPlan=plan && plan.toLowerCase()!==mode.toLowerCase()?plan:'';
    return {
      primary:mode,
      tag:showPlan,
      tooltip:showPlan?`${mode} · ${showPlan}`:mode
    };
  }
  if(plan){
    return {primary:plan,tag:'',tooltip:plan};
  }
  return {primary:'',tag:'',tooltip:''};
}

function formatWaitingLabel(session:AuthLoginSession):string{
  if(session.method==='device_code' && session.userCode){
    return `等待设备码授权 · ${session.userCode}`;
  }
  if(session.method==='code' || session.state==='awaiting_code' || session.requiresCode){
    return '等待输入授权码...';
  }
  return '正在等待完成登录...';
}

function RuntimeMachineSwitcher(p:{
  machines?:readonly RuntimeMachineOption[];
  selectedMachine?:string;
  disabled?:boolean;
  onSelectMachine?:(id:string)=>void;
}){
  const list=()=>p.machines??[];
  const current=()=>p.selectedMachine || list()[0]?.id || 'local';
  const width=signal(0);
  const segmented=computed(()=>{
    const count=list().length;
    if(count<2 || count>3)return false;
    const longest=Math.max(...list().map(m=>Array.from(m.name).length));
    const tabWidth=(width()-space.sm-(count-1)*space.xs)/count;
    return tabWidth>=space.lg+longest*typeScale.caption.fontSize*textScale();
  });
  function select(id:string){
    if(p.disabled || !id || id===current())return;
    hapticSelection();
    p.onSelectMachine?.(id);
  }
  return <View testID="runtime-machine-switcher" class="flex-1" style={{minWidth:0}}
    onLayout={e=>{
      const next=e.bounds.size.width;
      if(next>0 && Math.abs(next-untracked(width))>0.5)width.set(next);
    }}>
    <If when={segmented()} else={
      <AppSelect compact disabled={p.disabled} accessibilityLabel="目标机器"
        items={list().map(m=>({value:m.id,title:m.name}))}
        value={current()}
        tooltip={tooltip(list().find(m=>m.id===current())?.name)}
        minWidth={Math.max(200,width())}
        renderItem={item=><Text class={`${typeClass.label} text-foreground`} style={{minWidth:0,flexShrink:1}}>{item.title}</Text>}
        onChange={e=>select(e.value??'')}/>
    }>
      <AppTabs variant="segmented" compact equal orientation="horizontal" accessibilityLabel="目标机器">
        <Each of={list()} key={m=>m.id}>
          {m=><AppTab disabled={p.disabled} label={m().name} tooltip={tooltip(m().name)} selected={current()===m().id} onPress={()=>select(m().id)}/>}
        </Each>
      </AppTabs>
    </If>
  </View>;
}

function EngineStatus(p:{label:string;tone:BadgeTone}){
  return <If when={p.tone==='warning'} else={
    <Text class={`${typeClass.caption} font-medium text-muted-foreground`} style={{flexShrink:0}}>{p.label}</Text>
  }>
    <View class="px-2 py-1 rounded-full bg-warning/10" style={{flexShrink:0}}>
      <Text class={`${typeClass.caption} font-medium text-warning`}>{p.label}</Text>
    </View>
  </If>;
}

function CliEngineRow(p:{
  id:AuthProviderId;
  accountMenu:Signal<AuthProviderId|null>;
  status?:CliStatus;
  auth?:ProviderAuthStatus|null;
  activeLogin?:AuthLoginSession|null;
  authSupported:boolean;
  authOffline:boolean;
  busyAction:AuthActionKind|null;
  activeTasks:number;
  quotaTimedOut:boolean;
  loginModalOpen:boolean;
  loginCmd:string;
  remote?:boolean;
  copying:boolean;
  onCopy:()=>void;
  onLogin?:(switchAccount:boolean)=>void;
  onCancelLogin?:()=>void;
  onLogout?:()=>void;
}){
  const providerName=authProviderFullLabel(p.id);
  const tone=():BadgeTone=>p.status?.ready?'success':p.status?.version?'warning':'muted';
  const statusLabel=()=>p.status?.unavailable?'状态未知':p.status?.ready?'已就绪':p.status?.version?'需登录':'未安装';
  const isReady=()=>!!p.status?.ready;
  const isUnauthenticated=()=>!!p.status?.version && !p.status.ready && !p.status.unavailable;
  const isNotInstalled=()=>!p.status?.version && !p.status?.ready;
  const showVersionWarning=()=>!isNotInstalled() && p.status?.versionSupported===false;
  const versionWarningText=()=>{
    const min=p.status?.minVersion?.trim();
    const cliName=providerName.endsWith(' CLI')?providerName:`${providerName} CLI`;
    return min
      ? `当前版本低于最低要求 ${min}，建议升级 ${cliName}`
      : `当前版本过低，建议升级 ${cliName}`;
  };
  const waitingSession=computed<AuthLoginSession|null>(()=>{
    if(p.loginModalOpen)return null;
    return isAuthLoginActive(p.activeLogin)?p.activeLogin!:null;
  });
  const canLogin=()=>p.authSupported && (p.auth?p.auth.canLogin:!isNotInstalled()) && !!p.onLogin;
  const canLogout=()=>!!p.onLogout;
  const showAccountActions=()=>canLogin() || canLogout();
  const account=()=>p.auth?.account??p.status?.account;
  const accountInfo=computed(()=>isReady()
    ? resolveAccountDisplay(account(),p.auth?.authMode??p.status?.authMode)
    : {primary:'',tag:'',tooltip:''});
  const showAccountRow=()=>isReady() && (!!accountInfo().primary || showAccountActions() || p.quotaTimedOut);
  const logoutBusyBlocked=()=>p.activeTasks>0;
  const logoutRestriction=()=>`${p.activeTasks} 项任务运行中，暂不可退出`;
  const switchDisabled=()=>p.authOffline || !!p.busyAction || isAuthLoginActive(p.activeLogin);
  const logoutDisabled=()=>p.authOffline || !!p.busyAction || logoutBusyBlocked();
  const engineVersion=()=>p.status?.version.replace(/^(codex(-cli)?|antigravity)( CLI)?\b\s*/i,'') || '';

  function AccountMenu(){
    const open=()=>p.accountMenu()===p.id;
    function setOpen(next:boolean){
      if(next || open())p.accountMenu.set(next?p.id:null);
    }
    cleanup(()=>{if(untracked(p.accountMenu)===p.id)p.accountMenu.set(null);});
    return <AppMenu open={open()} onOpenChange={e=>setOpen(e.open)} placement="bottom" align="end"
      trigger={
        <IconButton testID={'runtime-account-more-'+p.id} label={providerName+' 更多账号操作'}
          size="sm" touch={p.remote} icon="more" hasPopup expanded={open()}
          busy={p.busyAction==='logout'}/>
      }>
      <View testID={'runtime-account-menu-'+p.id}>
        <If when={canLogin()}>
          <AppMenuItem icon="reuse" label="切换账号" disabled={switchDisabled()}
            onSelect={()=>{setOpen(false);if(!switchDisabled())p.onLogin?.(true);}}/>
        </If>
        <If when={canLogin() && canLogout()}><AppMenuSeparator/></If>
        <If when={canLogout()}>
          <AppMenuItem icon="close" label="退出登录" danger disabled={logoutDisabled()}
            accessibilityLabel={logoutBusyBlocked()?logoutRestriction():'退出登录'}
            onSelect={()=>{setOpen(false);if(!logoutDisabled())p.onLogout?.();}}/>
        </If>
      </View>
    </AppMenu>;
  }

  return <View testID={'runtime-engine-'+p.id} class={p.remote?layoutSpace.tightGap:layoutSpace.inlineGap}>
    <View class="flex-row items-center gap-2">
      <View class="flex-row flex-wrap items-center gap-2 flex-1" style={{minWidth:0}}>
        <View class="flex-row items-center gap-2" style={{maxWidth:'100%'}}>
          <View class="shrink-0"><StatusDot tone={tone()}/></View>
          <Text class={p.remote?headingClass:`${typeClass.label} font-semibold text-foreground`}
            style={{minWidth:0,flexShrink:1}}>{providerName}</Text>
        </View>
        <If when={engineVersion()}>{version=>
          <Text class={captionClass} style={tabular}>{version()}</Text>
        }</If>
      </View>
      <EngineStatus label={statusLabel()} tone={tone()}/>
      <If when={isReady() && showAccountActions()}><AccountMenu/></If>
    </View>

    <If when={showAccountRow()}>
      <View testID={'runtime-auth-row-'+p.id} class={p.remote?'gap-1':'pl-4 gap-1'}>
        <View class="flex-row flex-wrap items-center gap-2">
          <Text class={`${typeClass.label} text-foreground`} accessibilityLabel={accountInfo().tooltip || '已登录账号'}
            style={{minWidth:0,flexShrink:1,maxWidth:'100%'}}>
            {accountInfo().primary || '已登录账号'}
          </Text>
          <If when={accountInfo().tag}>
            {tag=><View class="px-2 py-1 rounded-md bg-muted/75" style={{maxWidth:'100%'}}>
              <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>{tag()}</Text>
            </View>}
          </If>
          <If when={p.quotaTimedOut}>
            <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-warning`}>额度查询超时</Text>
          </If>
        </View>
        <If when={canLogout() && logoutBusyBlocked()}>
          <Text testID={'runtime-logout-busy-hint-'+p.id} accessibilityLiveRegion="polite"
            class={`${typeClass.caption} text-warning`} style={tabular}>
            {logoutRestriction()}
          </Text>
        </If>
      </View>
    </If>

    <If when={showVersionWarning()}>
      <View testID={'runtime-version-warning-'+p.id} class={p.remote?'':'pl-4'}>
        <View class={`flex-row items-center gap-2 ${p.remote?'rounded-[14px]':'rounded-lg'} bg-warning/10 ${layoutSpace.rowPad}`}>
          <View style={{flexShrink:0}}><StatusDot tone="warning"/></View>
          <Text class={`flex-1 ${typeClass.caption} text-warning`} style={{...tabular,minWidth:0}}>
            {versionWarningText()}
          </Text>
        </View>
      </View>
    </If>

    <If when={waitingSession()}>
      {session=><View testID={'runtime-auth-waiting-'+p.id} class={p.remote?'pt-1':'pl-4'}>
        <View class={p.remote
          ? `flex-row flex-wrap items-center justify-between gap-2 ${layoutSpace.rowPad}`
          : `flex-row flex-wrap items-center justify-between gap-2 rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.rowPad}`}
          style={p.remote?mobileMinimalCardSurface({level:'inset'}):undefined}>
          <View class="flex-1 flex-row items-center gap-2"
            style={{minWidth:120}}>
            <View style={{flexShrink:0}}><StatusDot tone="warning" activity="waiting"/></View>
            <Text class={`${typeClass.caption} text-foreground`}
              style={{...tabular,minWidth:0,flexShrink:1}}>
              {formatWaitingLabel(session())}
            </Text>
          </View>
          <View class="flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
            <Action variant="tonal" size={p.remote?'md':'sm'} compact={!p.remote} touch={p.remote} centered
              label="继续查看"
              hint={`继续查看 ${authProviderFullLabel(p.id)} 登录`}
              disabled={p.authOffline || p.busyAction==='cancel'}
              onPress={()=>p.onLogin?.(isReady())}/>
            <Action variant="ghost" size={p.remote?'md':'sm'} compact={!p.remote} touch={p.remote} centered
              label="取消"
              busy={p.busyAction==='cancel'} busyLabel="取消中"
              disabled={p.authOffline}
              hint={`取消 ${authProviderFullLabel(p.id)} 登录`}
              onPress={()=>p.onCancelLogin?.()}/>
          </View>
        </View>
      </View>}
    </If>

    <If when={!waitingSession() && isUnauthenticated()}>
      <If when={canLogin()} else={
        <View class={p.remote?'pt-1':'pl-4'}>
          <View class={`flex-row flex-wrap items-center justify-between gap-2 ${p.remote?'':'rounded-lg bg-sidebar/55 border border-border/70'} ${layoutSpace.rowPad}`}
            style={p.remote?mobileMinimalCardSurface({level:'inset'}):undefined}>
            <Text class="text-foreground"
              style={{...codeFont,...(p.remote?typeScale.label:typeScale.caption),minWidth:0,flexShrink:1}}>
              {p.loginCmd}
            </Text>
            <View style={{flexShrink:0}}>
              <Action variant="ghost" size={p.remote?'md':'sm'} leadingIcon="copy" centered touch={p.remote}
                busy={p.copying} busyLabel="复制中"
                label="复制命令" hint={'复制 '+p.loginCmd}
                onPress={p.onCopy}/>
            </View>
          </View>
        </View>
      }>
        <View testID={'runtime-auth-actions-'+p.id} class={p.remote?'pt-1':'pl-4'}>
          <View class="flex-row flex-wrap items-center gap-2">
            <Action variant="tonal" size={p.remote?'md':'sm'} compact={!p.remote} touch={p.remote} centered
              label="登录"
              hint={p.authOffline?'离线时无法登录':`登录 ${authProviderFullLabel(p.id)}`}
              disabled={p.authOffline || !!p.busyAction}
              onPress={()=>p.onLogin?.(false)}/>
            <Action variant="ghost" size={p.remote?'md':'sm'} compact={!p.remote} touch={p.remote} centered
              leadingIcon="copy"
              busy={p.copying} busyLabel="复制中"
              label="复制命令" hint={'复制 '+p.loginCmd}
              onPress={p.onCopy}/>
          </View>
        </View>
      </If>
    </If>
  </View>;
}

function antigravityStatus(agy:AntigravityStatus):CliStatus{
  const version=agy.version.trim();
  return {
    ready:!!version && (agy.ready??true),
    version:version?'Antigravity '+version:'',
    minVersion:agy.minVersion,
    versionSupported:agy.versionSupported,
    authMode:agy.authMode,
    account:agy.account
  };
}

function EngineLoadingSkeleton(p:{remote?:boolean;sectionClass:string}){
  return <View testID="system-panel-loading" accessibilityLabel="正在检测代理引擎" accessibilityLiveRegion="polite"
    class={p.remote?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:p.sectionClass}
    style={p.remote?mobileMinimalCardSurface():undefined}>
    <Each of={['codex','antigravity']} key={id=>id}>{(_,index)=>
      <View class={p.remote?layoutSpace.tightGap:layoutSpace.inlineGap} classList={{'pt-3 border-t border-border/60':index()>0}}>
        <View class="flex-row items-center justify-between gap-2" style={{minHeight:p.remote?28:20}}>
          <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
            <SkeletonBlock width={7} height={7} radius={4}/>
            <SkeletonBlock width={index()?112:128} height={14}/>
          </View>
          <SkeletonBlock width={p.remote?70:42} height={14}/>
        </View>
        <If when={p.remote}>
          <View class="justify-center" style={{minHeight:24}}><SkeletonBlock width="68%" height={14}/></View>
          <View class="flex-row items-center justify-between" style={{minHeight:28}}>
            <SkeletonBlock width="48%" height={12}/>
            <SkeletonBlock width={56} height={12}/>
          </View>
        </If>
      </View>}
    </Each>
  </View>;
}

function EnvLoadingSkeleton(p:{remote?:boolean;sectionClass:string}){
  const description=p.remote?undefined:dialogStyles.description;
  return <View class={p.remote?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:p.sectionClass}
    style={p.remote?mobileMinimalCardSurface():undefined}>
    <View class="flex-row items-center justify-between gap-3" style={{minHeight:p.remote?22:18}}>
      <Text class={captionClass} style={{...description,flexShrink:0}}>引擎版本</Text>
      <SkeletonBlock width={104} height={14}/>
    </View>
    <View class="flex-row items-center justify-between gap-3">
      <Text class={captionClass} style={description}>活动任务</Text>
      <SkeletonBlock width={44} height={14}/>
    </View>
  </View>;
}

const sectionClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;

type SystemProps={
  request:RequestFn;
  accountMenu:Signal<AuthProviderId|null>;
  patSaving:Signal<boolean>;
  root:()=>string;
  targetKey?:()=>string;
  remote?:boolean;
  remoteMachineName?:string;
  offline?:boolean;
  compact?:boolean;
  hideAppVersion?:boolean;
  quota?:QuotaStore;
  auth?:AuthStore;
  activeTasks?:()=>number;
  refreshSeq?:()=>number;
  machines?:readonly RuntimeMachineOption[];
  selectedMachine?:string;
  onSelectMachine?:(id:string)=>void;
  loginModalOpenFor?:(id:AuthProviderId)=>boolean;
  onOpenLogin?:(id:AuthProviderId,options?:{switchAccount?:boolean})=>void;
  onAuthMutated?:(id:AuthProviderId)=>void;
  afterEngines?:()=>JSX.Element;
};

export function SystemPanel(p:SystemProps){
  const showAppVersion=()=>!p.hideAppVersion && !p.remote && effectiveTargetKey()==='local' && platform.desktop;
  const appVersion=()=>showAppVersion()?appInfo().version:undefined;
  const effectiveTargetKey=()=>p.targetKey?.()??p.selectedMachine??'local';
  const scopeKey=computed(()=>`${effectiveTargetKey()}\0${p.root()}`);
  const infoState=signal<{key:string;data:System}|null>(null);
  const errorState=signal<{key:string;error:unknown}|null>(null);
  const sysLoading=signal(false);
  const info=computed<System|undefined>(()=>{
    const cur=infoState();
    return cur && cur.key===scopeKey()?cur.data:undefined;
  });
  const sysError=computed<unknown>(()=>{
    const cur=errorState();
    return cur && cur.key===scopeKey()?cur.error:undefined;
  });
  const showInitialSkeleton=createDelayedReveal(()=>sysLoading() && !info() && !sysError());
  const detailsOpen=linkedSignal(()=>{void scopeKey();return false;});
  const copying=signal('');
  const githubRefreshSeq=signal(0);
  const combinedGithubRefreshSeq=()=>(p.refreshSeq?.()??0)+githubRefreshSeq();
  let closed=false;
  let confirmingLogout=false;
  let fetchSeq=0;
  let fetchAbort:AbortController|null=null;
  cleanup(()=>{
    closed=true;
    fetchAbort?.abort();
    fetchAbort=null;
  });

  async function refetchSystem(){
    if(closed || p.offline)return;
    const key=untracked(scopeKey);
    const req=untracked(()=>p.request);
    fetchAbort?.abort();
    const controller=new AbortController();
    fetchAbort=controller;
    const seq=++fetchSeq;
    sysLoading.set(true);
    try{
      const data=await req<System>('/system',{},{signal:controller.signal});
      if(closed || seq!==fetchSeq || untracked(scopeKey)!==key || untracked(()=>p.request)!==req)return;
      batch(()=>{
        infoState.set({key,data});
        errorState.set(null);
      });
    }catch(err){
      if(closed || seq!==fetchSeq || isAbortError(err))return;
      if(untracked(scopeKey)!==key || untracked(()=>p.request)!==req)return;
      errorState.set({key,error:err});
    }finally{
      if(fetchAbort===controller)fetchAbort=null;
      if(!closed && seq===fetchSeq)sysLoading.set(false);
    }
  }

  effect(()=>{
    const key=scopeKey();
    const req=p.request;
    const offline=p.offline;
    p.refreshSeq?.();
    fetchAbort?.abort();
    const seq=++fetchSeq;
    queueMicrotask(()=>{
      if(closed || seq!==fetchSeq || untracked(scopeKey)!==key || untracked(()=>p.request)!==req)return;
      if(offline){
        sysLoading.set(false);
        return;
      }
      void refetchSystem();
    });
  });

  const description=p.remote?undefined:dialogStyles.description;
  const sectionHeaderClass='flex-row flex-wrap items-center justify-between gap-2 px-1';
  const valueMediumClass=`${typeClass.label} text-foreground`;
  const quotaEnabled=()=>!!p.quota && p.quota.supported();
  const authSupported=()=>!!p.auth && p.auth.supported();
  const authOffline=()=>Boolean(p.offline || p.auth?.offline() || p.quota?.offline());
  const machineName=()=>p.remoteMachineName || (p.remote?'当前 PC':'本机');
  const hasMachineSwitcher=()=>!p.remote && (p.machines?.length??0)>1 && !!p.onSelectMachine;
  const envTitle=()=>hasMachineSwitcher()?'环境详情':effectiveTargetKey()==='local'?'本机环境':machineName()+' 环境';
  const activeTasks=()=>Math.max(info()?.active??0,p.activeTasks?.()??0);

  function engineStatus(id:QuotaProviderId,cli:CliStatus):CliStatus{
    const base=(():CliStatus=>{
      const authItem=authSupported()?p.auth?.provider(id):null;
      if(authItem){
        if(authItem.status==='not_installed' || !authItem.installed){
          return {ready:false,version:'',unavailable:false};
        }
        if(authItem.status==='authenticated'){
          return {
            ready:true,
            version:cli.version || authItem.version || authProviderFullLabel(id),
            unavailable:false,
            authMode:authItem.authMode??cli.authMode,
            account:authItem.account??cli.account
          };
        }
        if(authItem.status==='unauthenticated'){
          return {
            ready:false,
            version:cli.version || authItem.version || authProviderFullLabel(id),
            unavailable:false
          };
        }
        return {
          ready:Boolean(authItem.authenticated || cli.ready),
          version:cli.version || authItem.version || '',
          unavailable:!authItem.authenticated && !cli.ready,
          authMode:authItem.authMode??cli.authMode,
          account:authItem.account??cli.account
        };
      }
      const item=p.quota?.provider(id);
      if(item?.accountReady===undefined || item.stale)return cli;
      if(id==='antigravity' && item.status==='error')return cli;
      return {
        ready:item.accountReady,
        version:item.status==='not_installed'?'':cli.version,
        unavailable:item.status==='error' && !item.accountReady,
        authMode:cli.authMode,
        account:cli.account
      };
    })();
    if(base===cli || (!base.version && !base.ready))return base;
    return {
      ...base,
      minVersion:cli.minVersion,
      versionSupported:cli.versionSupported
    };
  }

  const codexStatus=computed(()=>{
    const cli=info()?.codex;
    return cli && engineStatus('codex',cli);
  });
  const agyStatus=computed(()=>{
    const cli=info()?.antigravity;
    return cli && engineStatus('antigravity',antigravityStatus(cli));
  });
  function canLogout(id:AuthProviderId){
    if(!authSupported())return false;
    const status=id==='codex'?codexStatus():agyStatus();
    const auth=p.auth?.provider(id);
    return !!status?.ready && (!auth || auth.canLogout);
  }

  const quotaUpdated=computed(()=>{
    const at=p.quota?.snapshot()?.updatedAt;
    return at?formatRelativeAge(at,p.quota!.clockNow())+'更新':'';
  });

  function inlineQuotaTimeout(id:QuotaProviderId){
    if(!p.remote || !quotaEnabled())return false;
    const item=p.quota?.provider(id);
    if(!item || (item.status!=='error' && !item.stale))return false;
    const status=id==='codex'?codexStatus():agyStatus();
    return !!status?.ready && (item.message==='额度查询超时' || item.message===authProviderFullLabel(id)+' 额度查询超时');
  }

  function ProviderQuotaBlock(opt:{id:QuotaProviderId}){
    const entry=()=>p.quota?.provider(opt.id)??null;
    const limit=computed(()=>entry()?tightestWindow(entry()!):null);
    const expanded=linkedSignal(()=>{void scopeKey();return false;});
    const visible=()=>{
      const item=entry();
      if(!item || (!item.windows.length && inlineQuotaTimeout(opt.id)))return false;
      return item.status==='ready' || item.status==='api_key' || item.status==='error';
    };
    return <If when={quotaEnabled() && visible()}>
      <If when={p.remote} else={
        <View testID={'runtime-quota-'+opt.id} class="pl-4 pt-1">
          <QuotaProviderDetail provider={entry()!} nowMs={p.quota!.clockNow()} compact/>
        </View>
      }>
        <View testID={'runtime-quota-'+opt.id}>
          <If when={limit()} else={<QuotaProviderDetail provider={entry()!} nowMs={p.quota!.clockNow()} mobile compact/>}>
            {win=><View class={layoutSpace.tightGap}>
              <View class="flex-row items-center gap-2">
                <If when={expanded()} else={
                  <Text class={`flex-1 ${typeClass.caption} text-muted-foreground`} style={{minWidth:0,...tabular}}>
                    {[win().group,win().label,'剩余'].filter(Boolean).join(' ')}
                    <Text class={toneTextClass(quotaSeverity(win().remainingPercent))}>{' '+win().remainingPercent+'%'}</Text>
                    {entry()?.stale?' (缓存)':''}
                  </Text>
                }>
                  <Text class={`flex-1 ${captionClass}`} style={{minWidth:0}}>额度详情{!entry()?.stale && quotaUpdated()?' · '+quotaUpdated():''}</Text>
                </If>
                <Action variant="ghost" size="sm" touch expanded={expanded()}
                  label={expanded()?'收起':'额度详情'} trailingIcon={expanded()?'chevronUp':'chevronDown'}
                  accessibilityLabel={(expanded()?'收起':'展开')+authProviderFullLabel(opt.id)+' 额度详情'}
                  onPress={()=>expanded.set(!expanded())}/>
              </View>
              <Collapsible open={expanded()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                <QuotaProviderDetail provider={entry()!} nowMs={p.quota!.clockNow()} mobile compact/>
              }/>
            </View>}
          </If>
        </View>
      </If>
    </If>;
  }

  async function copyText(key:string,text:string,successMsg:string){
    if(!text || copying())return;
    copying.set(key);
    try{
      await Clipboard.writeText(text);
      pushToast(successMsg,'success');
    }catch(e){
      pushToast('复制失败：'+formatAccessError(e),'danger');
    }finally{
      copying.set('');
    }
  }

  async function handleCancelLogin(id:AuthProviderId){
    if(!p.auth || authOffline())return;
    const key=effectiveTargetKey();
    const loginId=p.auth.loginFor(id)?.loginId;
    const res=await p.auth.cancelLogin(id,loginId);
    if(closed || key!==effectiveTargetKey())return;
    if(!res.ok && res.code!=='ABORT_ERR'){
      hapticNotify('error');
      pushToast(res.error || '取消登录失败','danger');
    }
  }

  async function handleLogout(id:AuthProviderId,cli:CliStatus){
    if(!p.auth || !authSupported() || authOffline() || confirmingLogout)return;
    const tasks=activeTasks();
    if(tasks>0){
      hapticNotify('warning');
      pushToast(`${tasks} 项任务运行中，请等待完成或停止后再退出`,'warning');
      return;
    }
    const providerName=authProviderFullLabel(id);
    const authItem=p.auth.provider(id);
    const fingerprint=authAccountFingerprint(authItem);
    const display=resolveAccountDisplay(authItem?.account??cli.account,authItem?.authMode??cli.authMode);
    const accountLabel=display.tooltip || display.primary;
    const key=effectiveTargetKey();
    const req=p.request;
    const machineLabel=machineName();
    confirmingLogout=true;
    let answer:Awaited<ReturnType<typeof confirmAlert>>|undefined;
    try{
      answer=await confirmAlert({
        title:`退出 ${providerName} 账号？`,
        description:`退出后 ${machineLabel} 将清除当前登录凭证${accountLabel?`（${accountLabel}）`:''}，再次使用需重新登录。`,
        closeOnEscape:true,
        closeOnBackdropPress:true,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:'logout',label:'退出登录',role:'destructive'}
        ]
      });
    }finally{
      confirmingLogout=false;
    }
    if(closed || answer?.action!=='logout' || key!==effectiveTargetKey() || req!==p.request || authOffline() || !p.auth || !canLogout(id))return;
    if(authAccountFingerprint(p.auth.provider(id))!==fingerprint){
      pushToast('账号状态已变化，请重新确认退出','warning');
      return;
    }
    const liveTasks=activeTasks();
    if(liveTasks>0){
      hapticNotify('warning');
      pushToast(`${liveTasks} 项任务运行中，请等待完成或停止后再退出`,'warning');
      return;
    }
    const res=await p.auth.logout(id);
    if(closed || key!==effectiveTargetKey() || req!==p.request)return;
    if(res.ok){
      hapticNotify('success');
      pushToast(`已退出 ${providerName} 账号`,'success');
      if(p.onAuthMutated)p.onAuthMutated(id);
      else void refetchSystem();
    }else if(res.code!=='ABORT_ERR'){
      hapticNotify('error');
      pushToast(res.error || '退出登录失败','danger');
    }
  }

  function refreshSystem(){
    if(p.offline || sysLoading())return;
    void refetchSystem();
    githubRefreshSeq.update(n=>n+1);
    if(quotaEnabled())void p.quota!.refresh(true);
    if(p.auth && !authOffline())void p.auth.refresh(true);
  }

  return <View class={layoutSpace.sectionGap}>
    <If when={hasMachineSwitcher()}>
      <View class={`flex-row items-center rounded-[10px] border border-border bg-card ${layoutSpace.rowPad} ${layoutSpace.cardGap}`}
        style={{position:'sticky',top:0}}>
        <Text role="header" accessibilityLevel={3} class={headingClass} style={{flexShrink:0}}>目标机器</Text>
        <RuntimeMachineSwitcher disabled={p.patSaving()} machines={p.machines} selectedMachine={p.selectedMachine} onSelectMachine={p.onSelectMachine}/>
      </View>
    </If>

    <If when={p.offline}>
      <View class={p.remote?layoutSpace.cardPadMobile:`rounded-[10px] bg-destructive/10 ${layoutSpace.cardPadDesktop}`}
        style={p.remote?mobileMinimalCardSurface({tone:'danger',radius:radius.bubble}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
        <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>
          {machineName()+' 不可用，'+(hasMachineSwitcher()?'请重新连接或选择其他机器。':'请恢复连接后重试。')}
        </Text>
      </View>
    </If>

    <If when={!!info() || !!sysError() || showInitialSkeleton() || (p.offline && quotaEnabled())}>
      <View class={p.remote?layoutSpace.tightGap:layoutSpace.inlineGap}>
        <View class={sectionHeaderClass}>
          <View class="flex-row flex-wrap items-center gap-2" style={{maxWidth:'100%'}}>
            <Text role="header" accessibilityLevel={3} class={headingClass}>代理引擎</Text>
            <If when={p.remote}><Text class={captionClass} style={{minWidth:0,flexShrink:1}}>{machineName()}</Text></If>
          </View>
          <If when={quotaEnabled() && !p.offline}>
            <View class="flex-row flex-wrap items-center gap-2" style={{maxWidth:'100%'}}>
              <If when={!p.remote && quotaUpdated()}>
                {text=><Text class={captionClass} style={{...description,...tabular}}>{text()}</Text>}
              </If>
              <Action variant="ghost" size="sm" centered touch={p.remote} leadingIcon="refresh"
                busy={p.quota!.refreshing()} busyLabel="刷新中" label="刷新额度"
                hint="查询 Codex 和 Antigravity 额度"
                onPress={()=>void p.quota!.refresh(true)}/>
            </View>
          </If>
        </View>

        <If when={!p.offline && sysError()}>
          {e=><View class={p.remote?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:`rounded-[10px] bg-destructive/10 ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`}
            style={p.remote?mobileMinimalCardSurface({tone:'danger',radius:radius.bubble}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
            <View class="flex-row items-center gap-2">
              <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
              <Text accessibilityLiveRegion="polite" class={`flex-1 ${p.remote?typeClass.label:typeClass.caption} text-destructive`} style={{minWidth:0}}>{formatAccessError(e())}</Text>
            </View>
            <View style={p.remote?undefined:dialogStyles.actions}>
              <Action variant="ghost" size={p.remote?'md':'sm'} touch={p.remote} centered leadingIcon="refresh"
                label="重试" hint="重新检测环境" busy={sysLoading()} busyLabel="检测中" onPress={refreshSystem}/>
            </View>
          </View>}
        </If>

        <If when={!info() && (!!sysError() || p.offline) && quotaEnabled()}>
          <QuotaDetailBody quota={p.quota!} touch={!!p.remote} embedded
            canLogin={authSupported() && !authOffline()}
            onLogin={p.onOpenLogin?(id=>p.onOpenLogin!(id,{switchAccount:false})):undefined}/>
        </If>
        <If when={!!info() && !p.offline && p.quota?.error()}>
          {error=><Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>{error()}</Text>}
        </If>
        <If when={!p.offline && p.auth?.error()}>
          {error=><View class="flex-row flex-wrap items-center justify-between gap-2">
            <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`} style={{flexShrink:1}}>
              {'账号状态读取失败，'+error()}
            </Text>
            <Action variant="ghost" size={p.remote?'md':'sm'} touch={p.remote} leadingIcon="refresh"
              label="重试" hint="重新读取账号状态" busy={p.auth?.refreshing()} busyLabel="刷新中"
              onPress={()=>void p.auth?.refresh(true)}/>
          </View>}
        </If>
        <If when={showInitialSkeleton()}>
          <EngineLoadingSkeleton remote={p.remote} sectionClass={sectionClass}/>
        </If>

        <If when={info()}>{data=>
          <View class={p.remote?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:sectionClass}
            style={p.remote?mobileMinimalCardSurface():undefined}>
            <View class={p.remote?layoutSpace.tightGap:layoutSpace.inlineGap}>
              <CliEngineRow accountMenu={p.accountMenu}
                id="codex"
                status={codexStatus()}
                quotaTimedOut={inlineQuotaTimeout('codex')}
                auth={authSupported()?p.auth?.provider('codex'):null}
                activeLogin={authSupported()?p.auth?.loginFor('codex'):null}
                authSupported={authSupported()}
                authOffline={authOffline()}
                busyAction={authSupported()?p.auth?.busyAction('codex')??null:null}
                activeTasks={activeTasks()}
                loginModalOpen={!!p.loginModalOpenFor?.('codex')}
                loginCmd="codex login"
                remote={p.remote}
                copying={copying()==='codex'}
                onCopy={()=>void copyText('codex','codex login','已复制登录命令')}
                onLogin={p.onOpenLogin?(switchAccount=>p.onOpenLogin!('codex',{switchAccount})):undefined}
                onCancelLogin={()=>void handleCancelLogin('codex')}
                onLogout={canLogout('codex')?()=>void handleLogout('codex',data().codex):undefined}/>
              <ProviderQuotaBlock id="codex"/>
            </View>
            <If when={data().antigravity}>{agy=>
              <View class={`${p.remote?layoutSpace.tightGap:layoutSpace.inlineGap} pt-3 border-t border-border/60`}>
                <CliEngineRow accountMenu={p.accountMenu}
                  id="antigravity"
                  status={agyStatus()}
                  quotaTimedOut={inlineQuotaTimeout('antigravity')}
                  auth={authSupported()?p.auth?.provider('antigravity'):null}
                  activeLogin={authSupported()?p.auth?.loginFor('antigravity'):null}
                  authSupported={authSupported()}
                  authOffline={authOffline()}
                  busyAction={authSupported()?p.auth?.busyAction('antigravity')??null:null}
                  activeTasks={activeTasks()}
                  loginModalOpen={!!p.loginModalOpenFor?.('antigravity')}
                  loginCmd="agy login"
                  remote={p.remote}
                  copying={copying()==='antigravity'}
                  onCopy={()=>void copyText('antigravity','agy login','已复制登录命令')}
                  onLogin={p.onOpenLogin?(switchAccount=>p.onOpenLogin!('antigravity',{switchAccount})):undefined}
                  onCancelLogin={()=>void handleCancelLogin('antigravity')}
                  onLogout={canLogout('antigravity')?()=>void handleLogout('antigravity',antigravityStatus(agy())):undefined}/>
                <ProviderQuotaBlock id="antigravity"/>
              </View>
            }</If>
          </View>
        }</If>
      </View>
    </If>

    {p.afterEngines?.()}

    <GitHubAuthCard onSavingChange={saving=>p.patSaving.set(saving)}
      request={p.request}
      targetKey={effectiveTargetKey}
      remote={p.remote}
      remoteMachineName={p.remoteMachineName}
      hideMachineBadge
      compact={p.compact}
      offline={()=>!!p.offline}
      refreshSeq={combinedGithubRefreshSeq}/>

    <If when={!!info() || showInitialSkeleton()}>
      <View class={p.remote?layoutSpace.tightGap:layoutSpace.inlineGap}>
        <View class={sectionHeaderClass}>
          <Text role="header" accessibilityLevel={3} class={headingClass}>{envTitle()}</Text>
          <If when={!!info() && !p.offline}>
            <Action variant="ghost" size="sm" leadingIcon="refresh" centered touch={p.remote}
              busy={sysLoading()} busyLabel="检测中" label="重新检测" hint="检测环境和代理引擎"
              onPress={refreshSystem}/>
          </If>
        </View>
        <If when={showInitialSkeleton()}>
          <EnvLoadingSkeleton remote={p.remote} sectionClass={sectionClass}/>
        </If>
        <If when={info()}>{data=>
          <View class={p.remote?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:sectionClass}
            style={p.remote?mobileMinimalCardSurface():undefined}>
            <View class="flex-row items-center justify-between gap-3">
              <Text class={captionClass} style={{...description,flexShrink:0}}>引擎版本</Text>
              <Text class={valueMediumClass} style={{...tabular,flexShrink:1,minWidth:0,textAlign:'right'}}>
                {data().release}
              </Text>
            </View>
            <View class="flex-row items-center justify-between gap-3">
              <Text class={captionClass} style={{...description,flexShrink:0}}>活动任务</Text>
              <Text class={valueMediumClass} style={{...tabular,flexShrink:1,minWidth:0,textAlign:'right'}}>
                {activeTasks()+' 项'}
              </Text>
            </View>
            <Collapsible open={detailsOpen()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
              <View class={layoutSpace.cardGap}>
                <If when={showAppVersion()}>
                  <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/60">
                    <Text class={captionClass} style={{...description,flexShrink:0}}>应用版本</Text>
                    <Text class={valueMediumClass} style={{...tabular,flexShrink:1,minWidth:0,textAlign:'right'}}>
                      {appVersion()?'Avaloon v'+appVersion():'未知'}
                    </Text>
                  </View>
                </If>
                <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/60">
                  <Text class={captionClass} style={{...description,flexShrink:0}}>Git</Text>
                  <Text class="text-foreground"
                    style={{...codeFont,...tabular,...(p.remote?typeScale.label:typeScale.caption),flexShrink:1,minWidth:0,textAlign:'right'}}>
                    {data().git}
                  </Text>
                </View>
                <View class="gap-2 pt-3 border-t border-border/60">
                  <View class="flex-row flex-wrap items-center justify-between gap-2">
                    <Text class={captionClass} style={{...description,flexShrink:0}}>数据目录</Text>
                    <View style={{flexShrink:0}}>
                      <Action variant="ghost" size={p.remote?'md':'sm'} leadingIcon="copy" centered touch={p.remote}
                        disabled={!data().state}
                        busy={copying()==='state-path'} busyLabel="复制中"
                        label="复制路径" hint="复制数据目录路径"
                        onPress={()=>void copyText('state-path',data().state,'已复制路径')}/>
                    </View>
                  </View>
                  <View class={`${p.remote?'':'rounded-lg bg-sidebar/55 border border-border/70'} overflow-hidden`}
                    style={p.remote?mobileMinimalCardSurface({level:'inset'}):undefined}>
                    <AppScroll horizontal contentClass={layoutSpace.rowPad}>
                      <Text class="text-foreground" style={{...codeFont,...(p.remote?typeScale.label:typeScale.caption),numberOfLines:1}}>{data().state}</Text>
                    </AppScroll>
                  </View>
                </View>
              </View>
            }>
              <Action variant="ghost" size="sm" touch={p.remote} centered
                expanded={detailsOpen()} trailingIcon={detailsOpen()?'chevronUp':'chevronDown'}
                label={detailsOpen()?'收起环境详情':'环境详情'} onPress={()=>detailsOpen.update(v=>!v)}/>
            </Collapsible>
          </View>
        }</If>
      </View>
    </If>
  </View>;
}
