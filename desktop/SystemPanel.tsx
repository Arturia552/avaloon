import {appInfo,batch,cleanup,Clipboard,computed,effect,platform,safeArea,signal,Text,untracked,View,windowSize,type JSX} from 'nsh';
import {Button} from 'nsh/base';
import {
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
import {formatRelativeAge,type QuotaProviderId} from '../shared/quota';
import {
  Action,AppPopover,AppScroll,AppSelect,AppTab,AppTabs,Glyph,
  SkeletonBlock,Spinner,StatusDot,captionClass,codeFont,color,confirmAlert,createDelayedReveal,dialogStyles,focusRingClass,
  hapticNotify,hapticSelection,headingClass,layoutSpace,mobileMinimalCardSurface,mobileTouchSize,pressScale,
  pressTransition,pushToast,space,tabular,textScale,typeClass,typeScale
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
  onSelectMachine?:(id:string)=>void;
}){
  const list=()=>p.machines??[];
  const current=()=>p.selectedMachine || list()[0]?.id || 'local';
  function select(id:string){
    if(!id || id===current())return;
    hapticSelection();
    p.onSelectMachine?.(id);
  }
  return <If when={list().length>1 && !!p.onSelectMachine}>
    <View testID="runtime-machine-switcher" style={{flexShrink:1,minWidth:0}}>
      <If when={list().length<=3} else={
        <AppSelect compact accessibilityLabel="目标机器"
          items={list().map(m=>({value:m.id,title:m.name}))}
          value={current()}
          minWidth={160}
          onChange={e=>select(e.value??'')}/>
      }>
        <AppTabs variant="segmented" compact orientation="horizontal" accessibilityLabel="目标机器">
          <Each of={list()} key={m=>m.id}>
            {m=><AppTab label={m().name} selected={current()===m().id} onPress={()=>select(m().id)}/>}
          </Each>
        </AppTabs>
      </If>
    </View>
  </If>;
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

function AccountMenuAction(p:{
  label:string;
  hint:string;
  disabled:boolean;
  busy?:boolean;
  logout?:boolean;
  onPress:()=>void;
}){
  return <Button accessibilityLabel={p.label} accessibilityHint={p.hint} disabled={p.disabled || p.busy} busy={p.busy}
    class={`flex-row items-center gap-3 px-3 rounded-lg hover:bg-muted active:bg-muted disabled:opacity-50 ${focusRingClass}`}
    style={{minHeight:mobileTouchSize()??44,...pressTransition()}} activeStyle={pressScale()}
    onPress={()=>{hapticSelection();p.onPress();}}>
    <View accessible={false} style={{flexShrink:0}}>
      <If when={p.busy} else={
        <Glyph name={p.logout?'close':'reuse'} size={16} tone={p.disabled?'muted':p.logout?'danger':'default'} animate={false}/>
      }>
        <Spinner size={16} tone={p.logout?'danger':'muted'}/>
      </If>
    </View>
    <Text class={`${typeClass.label} ${p.disabled?'text-muted-foreground':p.logout?'text-destructive':'text-foreground'}`}
      style={{minWidth:0,flexShrink:1}}>{p.label}</Text>
  </Button>;
}

function CliEngineRow(p:{
  id:AuthProviderId;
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
  const accountHint=(action:string)=>p.authOffline?'离线时无法管理账号':action;
  const logoutBusyBlocked=()=>p.activeTasks>0;
  const switchDisabled=()=>p.authOffline || !!p.busyAction || isAuthLoginActive(p.activeLogin);
  const logoutDisabled=()=>p.authOffline || !!p.busyAction || logoutBusyBlocked();
  const engineLabel=()=>{
    const version=p.status?.version || providerName;
    if(!p.remote)return version;
    const suffix=version.replace(/^(codex(-cli)?|antigravity)\b\s*/i,'');
    return suffix?providerName+' '+suffix:providerName;
  };

  function AccountMenu(){
    const open=signal(false);
    const reason=()=>`${p.activeTasks} 项任务运行中，暂不可退出`;
    const menuWidth=()=>Math.min(
      Math.round(224*textScale()),
      Math.max(0,windowSize().width-safeArea().left-safeArea().right-space.xxl)
    );
    return <AppPopover open={open()} onOpenChange={e=>open.set(e.open)}
      placement="bottom" align="end" offset={space.xs} width={menuWidth()} padding={space.xs}
      trigger={
        <Button testID={'runtime-account-more-'+p.id} accessibilityLabel={providerName+' 更多账号操作'}
          hasPopup expanded={open()} hitSlop={8}
          class={`items-center justify-center rounded-full hover:bg-muted active:bg-muted aria-expanded:bg-muted ${focusRingClass}`}
          style={{width:32,height:32,marginVertical:-4,flexShrink:0,...pressTransition(true)}} activeStyle={pressScale(true)}>
          <Glyph name="more" size={18} tone={open()?'default':'muted'} animate={false}/>
        </Button>
      }>
      <View testID={'runtime-account-menu-'+p.id}>
        <If when={canLogin()}>
          <AccountMenuAction label="切换账号" disabled={switchDisabled()}
            hint={accountHint(`切换 ${providerName} 账号`)}
            onPress={()=>{open.set(false);p.onLogin?.(true);}}/>
        </If>
        <If when={canLogin() && canLogout()}>
          <View accessible={false} class="mx-2 border-t border-border"/>
        </If>
        <If when={canLogout()}>
          <AccountMenuAction label={p.busyAction==='logout'?'退出中':'退出登录'} logout busy={p.busyAction==='logout'} disabled={logoutDisabled()}
            hint={logoutBusyBlocked()?reason():accountHint(`退出 ${providerName} 登录`)}
            onPress={()=>{open.set(false);p.onLogout?.();}}/>
        </If>
        <If when={canLogout() && logoutBusyBlocked()}>
          <View testID={'runtime-logout-busy-hint-'+p.id} class="pl-10 pr-2 pb-2" accessibilityLiveRegion="polite">
            <Text class={captionClass} style={tabular}>{reason()}</Text>
          </View>
        </If>
      </View>
    </AppPopover>;
  }

  return <View testID={'runtime-engine-'+p.id} class={p.remote?'gap-1':'gap-2'}>
    <View class={p.remote?'flex-row items-center gap-2':'flex-row items-center justify-between gap-2'}>
      <View class={p.remote?'flex-row items-center gap-2':'flex-row items-center gap-2 flex-1'}
        style={{minWidth:0,flexShrink:p.remote?1:undefined}}>
        <View style={{flexShrink:0}}><StatusDot tone={tone()}/></View>
        <Text class={`${p.remote?typeClass.heading:`${typeClass.label} font-semibold`} text-foreground`}
          accessibilityLabel={p.remote?engineLabel():undefined}
          style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
          {engineLabel()}
        </Text>
      </View>
      <EngineStatus label={statusLabel()} tone={tone()}/>
      <If when={p.remote && isReady() && showAccountActions()}>
        <View style={{marginLeft:'auto',flexShrink:0}}><AccountMenu/></View>
      </If>
    </View>

    <If when={showAccountRow()}>
      <View testID={'runtime-auth-row-'+p.id} class={p.remote?'gap-1':'pl-4 gap-1'}>
        <View class={p.remote?'':'flex-row flex-wrap items-center justify-end gap-2'} style={{minHeight:p.remote?20:24}}>
          <View class="flex-row items-center gap-2"
            style={p.remote?{minWidth:0}:{minWidth:0,flexGrow:1,flexShrink:1,flexBasis:280}}>
            <Text class={`${typeClass.caption} ${!p.remote && accountInfo().primary?'text-foreground':'text-muted-foreground'}`}
              accessibilityLabel={p.remote?accountInfo().tooltip || '已登录账号':undefined}
              style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {accountInfo().primary || '已登录账号'}
            </Text>
            <If when={accountInfo().tag}>
              {tag=><View class="px-2 py-1 rounded-md bg-muted/75" style={{flexShrink:0,maxWidth:p.quotaTimedOut?'36%':124}}>
                <Text class={`${typeClass.micro} font-medium text-muted-foreground`}
                  style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                  {p.remote?authPlanLabel(account()?.plan) || tag():tag()}
                </Text>
              </View>}
            </If>
            <If when={p.quotaTimedOut}>
              <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-warning`} style={{marginLeft:'auto',flexShrink:0}}>额度查询超时</Text>
            </If>
          </View>
          <If when={!p.remote && showAccountActions()}>
            <View class="flex-row flex-wrap items-center gap-2" style={{flexShrink:0,maxWidth:'100%'}}>
              <If when={canLogin()}>
                <Action variant="tonal" size="sm" compact centered label="切换账号"
                  hint={accountHint(`切换 ${authProviderFullLabel(p.id)} 账号`)}
                  disabled={switchDisabled()}
                  onPress={()=>p.onLogin?.(true)}/>
              </If>
              <If when={canLogout()}>
                <Action variant="danger" size="sm" compact centered label="退出登录"
                  hint={accountHint(`退出 ${authProviderFullLabel(p.id)} 登录`)}
                  busy={p.busyAction==='logout'} busyLabel="退出中"
                  disabled={logoutDisabled()}
                  onPress={()=>p.onLogout?.()}/>
              </If>
            </View>
          </If>
        </View>
        <If when={!p.remote && canLogout() && logoutBusyBlocked()}>
          <View testID={'runtime-logout-busy-hint-'+p.id}>
            <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-warning`} style={{...tabular,textAlign:'right'}}>
              {`${p.activeTasks} 项任务运行中，暂不可退出`}
            </Text>
          </View>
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
          style={p.remote?mobileMinimalCardSurface({tone:'muted',radius:14}):undefined}>
          <View class="flex-1 flex-row items-center gap-2"
            style={{minWidth:120}}>
            <View style={{flexShrink:0}}><StatusDot tone="warning" activity="waiting"/></View>
            <Text class={`${typeClass.caption} text-foreground`}
              style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {formatWaitingLabel(session())}
            </Text>
          </View>
          <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
            <Action variant="tonal" size={p.remote?'md':'sm'} compact={!p.remote} touch={p.remote} centered
              label="继续查看"
              hint={`继续查看 ${authProviderFullLabel(p.id)} 登录`}
              disabled={p.busyAction==='cancel'}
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
          <View class={`flex-row items-center justify-between gap-2 ${p.remote?'':'rounded-lg bg-sidebar/55 border border-border/70'} ${layoutSpace.rowPad}`}
            style={p.remote?mobileMinimalCardSurface({tone:'muted',radius:14,shadow:false}):undefined}>
            <Text class="flex-1 text-foreground"
              style={{...codeFont,...(p.remote?typeScale.label:typeScale.caption),minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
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
    <View class="flex-row items-center justify-between gap-2" style={{minHeight:p.remote?24:20}}>
      <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
        <SkeletonBlock width={7} height={7} radius={4}/>
        <SkeletonBlock width={128} height={14}/>
      </View>
      <SkeletonBlock width={p.remote?44:42} height={14}/>
    </View>
    <View class="flex-row items-center justify-between gap-2 pt-3 border-t border-border/60"
      style={{minHeight:p.remote?24:20}}>
      <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
        <SkeletonBlock width={7} height={7} radius={4}/>
        <SkeletonBlock width={112} height={14}/>
      </View>
      <SkeletonBlock width={p.remote?44:42} height={14}/>
    </View>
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
    <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/60"
      style={{minHeight:p.remote?22:18}}>
      <Text class={captionClass} style={{...description,flexShrink:0}}>Git</Text>
      <SkeletonBlock width={136} height={14}/>
    </View>
    <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/60"
      style={{minHeight:p.remote?22:18}}>
      <Text class={captionClass} style={{...description,flexShrink:0}}>活动任务</Text>
      <SkeletonBlock width={44} height={14}/>
    </View>
    <View class="gap-2 pt-3 border-t border-border/60">
      <View class="flex-row items-center justify-between gap-2" style={{minHeight:28}}>
        <Text class={captionClass} style={description}>数据目录</Text>
        <SkeletonBlock width={64} height={22}/>
      </View>
      <View class={`${p.remote?'':'rounded-lg bg-sidebar/55 border border-border/70'} ${layoutSpace.rowPad}`}
        style={p.remote?{...mobileMinimalCardSurface({tone:'muted',radius:14,shadow:false}),minHeight:36,justifyContent:'center'}:{minHeight:32,justifyContent:'center'}}>
        <SkeletonBlock width={196} height={14}/>
      </View>
    </View>
  </View>;
}

const sectionClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;
const titleClass=`${typeClass.label} font-semibold text-muted-foreground`;

type SystemProps={
  request:RequestFn;
  root:()=>string;
  targetKey?:()=>string;
  remote?:boolean;
  remoteMachineName?:string;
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
  const isRemotePeer=()=>!p.remote && !!p.remoteMachineName;
  const showAppVersion=()=>!p.hideAppVersion && !p.remote && !isRemotePeer() && platform.desktop;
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
  const panelWidth=signal(0);
  const narrowCard=()=>panelWidth()>0?panelWidth()<=305:windowSize().width-space.gutter<=305;
  const copying=signal('');
  const githubRefreshSeq=signal(0);
  const combinedGithubRefreshSeq=()=>(p.refreshSeq?.()??0)+githubRefreshSeq();
  let closed=false;
  let confirmingLogout=false;
  let fetchSeq=0;
  let fetchAbort:AbortController|null=null;
  let initialized=false;
  let lastScopeKey='';
  let lastRequest:RequestFn|null=null;
  let lastRefreshSeq=untracked(()=>p.refreshSeq?.()??0);

  cleanup(()=>{
    closed=true;
    fetchAbort?.abort();
    fetchAbort=null;
  });

  async function refetchSystem(){
    if(closed)return;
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
    const refSeq=p.refreshSeq?.()??0;
    if(!initialized){
      initialized=true;
      lastScopeKey=key;
      lastRequest=req;
      lastRefreshSeq=refSeq;
      queueMicrotask(()=>{
        if(!closed && untracked(scopeKey)===key && untracked(()=>p.request)===req){
          void refetchSystem();
        }
      });
      return;
    }
    const scopeChanged=key!==lastScopeKey || req!==lastRequest;
    const refreshChanged=refSeq!==lastRefreshSeq;
    lastScopeKey=key;
    lastRequest=req;
    lastRefreshSeq=refSeq;
    if(scopeChanged){
      fetchAbort?.abort();
      fetchAbort=null;
      fetchSeq++;
      queueMicrotask(()=>{
        if(closed || untracked(scopeKey)!==key || untracked(()=>p.request)!==req)return;
        batch(()=>{
          infoState.set(null);
          errorState.set(null);
          sysLoading.set(false);
        });
        void refetchSystem();
      });
      return;
    }
    if(refreshChanged){
      queueMicrotask(()=>{
        if(!closed && untracked(scopeKey)===key && untracked(()=>p.request)===req){
          void refetchSystem();
        }
      });
    }
  });

  const description=p.remote?undefined:dialogStyles.description;
  const sectionHeaderClass='flex-row flex-wrap items-center justify-between gap-2 px-1';
  const valueMediumClass=`${typeClass.label} text-foreground`;
  const quotaEnabled=()=>!!p.quota && p.quota.supported();
  const authSupported=()=>!!p.auth && p.auth.supported();
  const authOffline=()=>Boolean(p.auth?.offline() || p.quota?.offline());
  const envTitle=()=>p.remote?'PC 环境':p.remoteMachineName?`${p.remoteMachineName} 环境`:'本机环境';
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
          <QuotaProviderDetail provider={entry()!} nowMs={p.quota!.clockNow()} mobile compact/>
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
    const loginId=p.auth.loginFor(id)?.loginId;
    const res=await p.auth.cancelLogin(id,loginId);
    if(closed)return;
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
    const display=resolveAccountDisplay(authItem?.account??cli.account,authItem?.authMode??cli.authMode);
    const accountLabel=display.tooltip || display.primary;
    const machineLabel=p.remoteMachineName || (p.remote?p.auth.machineName():'');
    confirmingLogout=true;
    let answer:Awaited<ReturnType<typeof confirmAlert>>|undefined;
    try{
      answer=await confirmAlert({
        title:`退出 ${providerName} 账号？`,
        description:`退出后${machineLabel?` ${machineLabel} 将`:'将'}清除当前登录凭证${accountLabel?`（${accountLabel}）`:''}，再次使用需重新登录。`,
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
    if(closed || answer?.action!=='logout')return;
    const liveTasks=activeTasks();
    if(liveTasks>0){
      hapticNotify('warning');
      pushToast(`${liveTasks} 项任务运行中，请等待完成或停止后再退出`,'warning');
      return;
    }
    const res=await p.auth.logout(id);
    if(closed)return;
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

  const hasMachineSwitcher=()=>!p.remote && (p.machines?.length??0)>1 && !!p.onSelectMachine;

  return <View class={p.remote?layoutSpace.sectionGapMobile:layoutSpace.sectionGapDesktop}
    onLayout={e=>{
      const w=e.bounds.size.width;
      if(w>0 && Math.abs(w-untracked(panelWidth))>0.5)panelWidth.set(w);
    }}>
    <If when={hasMachineSwitcher()}>
      <View class={`rounded-[10px] border border-border bg-card ${layoutSpace.rowPad} flex-row flex-wrap items-center justify-between gap-2`}>
        <Text role="header" accessibilityLevel={3} class={headingClass}>目标机器</Text>
        <RuntimeMachineSwitcher machines={p.machines} selectedMachine={p.selectedMachine} onSelectMachine={p.onSelectMachine}/>
      </View>
    </If>

    <If when={!info() && !!sysError() && quotaEnabled()}>
      <If when={p.remote} else={
        <View class="rounded-[10px] border border-border bg-card overflow-hidden">
          <QuotaDetailBody quota={p.quota!} touch={false}
            canLogin={authSupported() && !authOffline()}
            onLogin={p.onOpenLogin?(id=>p.onOpenLogin!(id,{switchAccount:false})):undefined}/>
        </View>
      }>
        <QuotaDetailBody quota={p.quota!} touch
          canLogin={authSupported() && !authOffline()}
          onLogin={p.onOpenLogin?(id=>p.onOpenLogin!(id,{switchAccount:false})):undefined}/>
      </If>
    </If>

    <If when={!!info() || !!sysError() || showInitialSkeleton()}>
      <View class="gap-2">
        <View class={sectionHeaderClass}>
          <Text role="header" accessibilityLevel={3} class={titleClass}>代理引擎</Text>
          <If when={!!info() && quotaEnabled() && !p.quota!.offline()}>
            <View class="flex-row items-center gap-2" style={{flexShrink:0}}>
              <If when={quotaUpdated()}>
                {text=><Text class={captionClass} style={{...description,...tabular}}>{text()}</Text>}
              </If>
              <Action variant="ghost" size="sm" centered touch={p.remote} icon="refresh"
                busy={p.quota!.refreshing()} busyLabel="刷新中" label="刷新额度"
                hint="查询 Codex 和 Antigravity 额度"
                onPress={()=>void p.quota!.refresh(true)}/>
            </View>
          </If>
        </View>

        <If when={sysError()}>
          {e=><View class={p.remote?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:`rounded-[10px] bg-destructive/10 ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`}
            style={p.remote?mobileMinimalCardSurface({tone:'danger'}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
            <View class="flex-row items-center gap-2">
              <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
              <Text accessibilityLiveRegion="polite" class={`flex-1 ${p.remote?typeClass.label:typeClass.caption} text-destructive`} style={{minWidth:0}}>{formatAccessError(e())}</Text>
            </View>
            <View style={p.remote?undefined:dialogStyles.actions}>
              <Action size={p.remote?'md':'sm'} touch={p.remote} centered leadingIcon="refresh" label="重试" hint="重新检测环境"
                busy={sysLoading()} busyLabel="检测中" onPress={()=>{
                  void refetchSystem();
                  githubRefreshSeq.update(n=>n+1);
                }}/>
            </View>
          </View>}
        </If>

        <If when={showInitialSkeleton()}>
          <EngineLoadingSkeleton remote={p.remote} sectionClass={sectionClass}/>
        </If>

        <If when={info()}>{data=>
          <View class={p.remote?`${narrowCard()?'p-3':layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:sectionClass}
            style={p.remote?mobileMinimalCardSurface():undefined}>
            <View class={layoutSpace.inlineGap}>
              <CliEngineRow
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
              <View class={`${layoutSpace.inlineGap} pt-3 border-t border-border/60`}>
                <CliEngineRow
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

    <GitHubAuthCard
      request={p.request}
      targetKey={effectiveTargetKey}
      remote={p.remote}
      remoteMachineName={p.remoteMachineName}
      hideMachineBadge
      compact={p.compact}
      offline={authOffline}
      refreshSeq={combinedGithubRefreshSeq}/>

    <If when={!!info() || showInitialSkeleton()}>
      <View class="gap-2">
        <View class={sectionHeaderClass}>
          <Text role="header" accessibilityLevel={3} class={titleClass}>{envTitle()}</Text>
          <If when={info()}>
            <Action variant="ghost" size={p.remote?'md':'sm'} leadingIcon="refresh" centered touch={p.remote}
              busy={sysLoading()} busyLabel="检测中" label="重新检测"
              hint="检测环境和代理引擎"
              onPress={()=>{
                void refetchSystem();
                githubRefreshSeq.update(n=>n+1);
                if(quotaEnabled())void p.quota!.refresh(true);
                if(p.auth && !p.auth.offline())void p.auth.refresh(true);
              }}/>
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
              <Text class={valueMediumClass} style={{...tabular,flexShrink:1,minWidth:0,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
                {data().release}
              </Text>
            </View>
            <If when={showAppVersion()}>
              <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/60">
                <Text class={captionClass} style={{...description,flexShrink:0}}>应用版本</Text>
                <Text class={valueMediumClass} style={{...tabular,flexShrink:1,minWidth:0,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
                  {appVersion()?'Avaloon v'+appVersion():'未知'}
                </Text>
              </View>
            </If>
            <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/60">
              <Text class={captionClass} style={{...description,flexShrink:0}}>Git</Text>
              <Text class="text-foreground"
                style={{...codeFont,...tabular,...(p.remote?typeScale.label:typeScale.caption),flexShrink:1,minWidth:0,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
                {data().git}
              </Text>
            </View>
            <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/60">
              <Text class={captionClass} style={{...description,flexShrink:0}}>活动任务</Text>
              <Text class={valueMediumClass} style={{...tabular,flexShrink:1,minWidth:0,textAlign:'right'}}>
                {(data().active??0)+' 项'}
              </Text>
            </View>
            <View class="gap-2 pt-3 border-t border-border/60">
              <View class="flex-row items-center justify-between gap-2">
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
                style={p.remote?mobileMinimalCardSurface({tone:'muted',radius:14,shadow:false}):undefined}>
                <AppScroll horizontal contentClass={layoutSpace.rowPad}>
                  <Text class="text-foreground" style={{...codeFont,...(p.remote?typeScale.label:typeScale.caption),numberOfLines:1}}>{data().state}</Text>
                </AppScroll>
              </View>
            </View>
          </View>
        }</If>
      </View>
    </If>
  </View>;
}
