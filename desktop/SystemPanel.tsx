import {appInfo,cleanup,Clipboard,computed,effect,Loading,platform,signal,Text,untracked,View,type TextStyle} from 'nsh';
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
  Action,AppMenu,AppMenuItem,AppMenuSeparator,AppProgress,AppScroll,AppSelect,AppTab,AppTabs,IconButton,
  StatusDot,StatusHint,captionClass,codeFont,color,confirmAlert,dialogStyles,hapticNotify,hapticSelection,
  layoutSpace,mobileMinimalCardSurface,pushToast,radius,tabular,tooltip,typeClass,typeScale
} from '../shared/ui';
import {QuotaDetailBody,QuotaProviderDetail} from './components/QuotaPanel';
import type {AuthActionKind,AuthStore} from './store/authStore';
import type {QuotaStore} from './store/quotaStore';
import {formatAccessError,type RequestFn} from '../shared/request';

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

function EngineRow(p:{label:string;status:string;tone:BadgeTone;remote?:boolean}){
  return <View class="flex-row items-center justify-between gap-2">
    <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
      <View style={{flexShrink:0}}><StatusDot tone={p.tone}/></View>
      <Text class={`${p.remote?typeClass.heading:`${typeClass.label} font-semibold`} text-foreground`}
        tooltip={tooltip(p.label)}
        style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
        {p.label}
      </Text>
    </View>
    <EngineStatus label={p.status} tone={p.tone}/>
  </View>;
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
  loginModalOpen:boolean;
  missing:string;
  loginCmd:string;
  remote?:boolean;
  copying:boolean;
  onCopy:()=>void;
  onLogin?:(switchAccount:boolean)=>void;
  onCancelLogin?:()=>void;
  onLogout?:()=>void;
}){
  const menuOpen=signal(false);
  const tone=():BadgeTone=>p.status?.ready?'success':p.status?.version?'warning':'muted';
  const statusLabel=()=>p.status?.unavailable?'状态未知':p.status?.ready?'已就绪':p.status?.version?'需登录':'未安装';
  const isReady=()=>!!p.status?.ready;
  const isUnauthenticated=()=>!!p.status?.version && !p.status.ready && !p.status.unavailable;
  const isNotInstalled=()=>!p.status?.version && !p.status?.ready;
  const showVersionWarning=()=>!isNotInstalled() && p.status?.versionSupported===false;
  const versionWarningText=()=>{
    const min=p.status?.minVersion?.trim();
    const cliName=p.id==='antigravity'?'Antigravity CLI':`${authProviderFullLabel(p.id)} CLI`;
    return min
      ? `当前版本低于推荐底线 ${min}，建议升级 ${cliName}`
      : `当前版本过低，建议升级 ${cliName}`;
  };
  const waitingSession=computed<AuthLoginSession|null>(()=>{
    if(p.loginModalOpen)return null;
    return isAuthLoginActive(p.activeLogin)?p.activeLogin!:null;
  });
  const canLogin=()=>p.authSupported && (p.auth?p.auth.canLogin:!isNotInstalled()) && !!p.onLogin;
  const canLogout=()=>p.authSupported && isReady() && (p.auth?p.auth.canLogout:true) && !!p.onLogout;
  const canShowMenu=()=>isReady() && p.authSupported && (canLogin() || canLogout());
  const accountInfo=computed(()=>isReady()
    ? resolveAccountDisplay(p.auth?.account??p.status?.account,p.auth?.authMode??p.status?.authMode)
    : {primary:'',tag:'',tooltip:''});
  const showAccountRow=()=>isReady() && (!!accountInfo().primary || canShowMenu());
  const logoutBusyBlocked=()=>p.activeTasks>0;
  const menuDisabled=()=>p.authOffline || p.busyAction==='logout';
  const switchDisabled=()=>p.authOffline || !!p.busyAction || isAuthLoginActive(p.activeLogin);
  const logoutDisabled=()=>p.authOffline || !!p.busyAction || logoutBusyBlocked();

  return <View testID={'runtime-engine-'+p.id} class="gap-2">
    <EngineRow label={p.status?.version || p.missing} status={statusLabel()} tone={tone()} remote={p.remote}/>

    <If when={showAccountRow()}>
      <View testID={'runtime-auth-row-'+p.id} class={p.remote?'':'pl-4'}>
        <View class="flex-row items-center justify-between gap-2" style={{minHeight:p.remote?28:24}}>
          <View class="flex-1 flex-row items-center gap-2"
            tooltip={tooltip(accountInfo().tooltip || undefined)}
            style={{minWidth:0}}>
            <Text class={`${typeClass.caption} ${accountInfo().primary?'text-foreground':'text-muted-foreground'}`}
              style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {accountInfo().primary || '已登录账号'}
            </Text>
            <If when={accountInfo().tag}>
              {tag=><View class="px-1.5 py-0.5 rounded bg-muted/75" style={{flexShrink:0,maxWidth:124}}>
                <Text class={`${typeClass.micro} font-medium text-muted-foreground`}
                  style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                  {tag()}
                </Text>
              </View>}
            </If>
          </View>
          <If when={canShowMenu()}>
            <View style={{flexShrink:0}}>
              <AppMenu open={menuOpen()} placement="bottom" align="end" minWidth={200}
                onOpenChange={e=>{
                  if(e.open && menuDisabled())return;
                  menuOpen.set(e.open);
                  if(e.open && canLogout() && logoutBusyBlocked()){
                    hapticNotify('warning');
                  }
                }}
                trigger={
                  <IconButton
                    size="sm"
                    compact
                    touch={p.remote}
                    icon="more"
                    label={authProviderFullLabel(p.id)+' 账号操作'}
                    hint={p.authOffline?'离线时无法管理账号':authProviderFullLabel(p.id)+' 账号操作'}
                    expanded={menuOpen()}
                    busy={p.busyAction==='logout'}
                    disabled={menuDisabled()}
                  />
                }>
                <>
                  <If when={canLogin()}>
                    <AppMenuItem size="sm" icon="refresh" label="切换账号"
                      disabled={switchDisabled()}
                      onSelect={()=>{menuOpen.set(false);p.onLogin?.(true);}}/>
                  </If>
                  <If when={canLogin() && canLogout()}>
                    <AppMenuSeparator/>
                  </If>
                  <If when={canLogout()}>
                    <AppMenuItem size="sm" icon="close" label="退出登录" danger
                      disabled={logoutDisabled()}
                      onSelect={()=>{menuOpen.set(false);p.onLogout?.();}}/>
                  </If>
                  <If when={canLogout() && logoutBusyBlocked()}>
                    <View testID={'runtime-logout-busy-hint-'+p.id} class="px-3 py-1.5" style={{maxWidth:220}}>
                      <Text class={`${typeClass.micro} text-warning`}>
                        {`当前有 ${p.activeTasks} 项活动任务，请等待完成或先停止后再退出`}
                      </Text>
                    </View>
                  </If>
                </>
              </AppMenu>
            </View>
          </If>
        </View>
      </View>
    </If>

    <If when={showVersionWarning()}>
      <View testID={'runtime-version-warning-'+p.id} class={p.remote?'':'pl-4'}>
        <View class={`flex-row items-center gap-2 ${p.remote?'rounded-[14px]':'rounded-lg'} bg-warning/10 ${layoutSpace.rowPad}`}>
          <View style={{flexShrink:0}}><StatusDot tone="warning"/></View>
          <Text class={`flex-1 ${typeClass.caption} text-warning`} style={{minWidth:0}}>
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
            tooltip={tooltip(session().message || formatWaitingLabel(session()))}
            style={{minWidth:120}}>
            <View style={{flexShrink:0}}><StatusDot tone="warning" activity="waiting"/></View>
            <Text class={`${typeClass.caption} text-foreground`}
              style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {formatWaitingLabel(session())}
            </Text>
          </View>
          <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
            <Action variant="tonal" size="sm" compact={!p.remote} touch={p.remote} centered
              label="继续查看"
              hint={`继续查看 ${authProviderFullLabel(p.id)} 登录`}
              disabled={p.busyAction==='cancel'}
              onPress={()=>p.onLogin?.(isReady())}/>
            <Action variant="ghost" size="sm" compact={!p.remote} touch={p.remote} centered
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
          <View class={`flex-row items-center justify-between gap-2 ${p.remote?'':'rounded-md bg-muted/50 border border-border/60'} ${layoutSpace.rowPad}`}
            style={p.remote?mobileMinimalCardSurface({tone:'muted',radius:14}):{borderRadius:radius.sm}}>
            <Text class="flex-1 text-foreground" tooltip={tooltip(p.loginCmd)}
              style={{...codeFont,...(p.remote?{...typeScale.label,fontWeight:400}:typeScale.caption),minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {p.loginCmd}
            </Text>
            <View style={{flexShrink:0}}>
              <Action variant="ghost" size="sm" centered touch={p.remote}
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
            <Action variant="ghost" size="sm" compact={!p.remote} touch={p.remote} centered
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

function SystemLoadingPlaceholder(p:{
  remote?:boolean;
  remoteMachineName?:string;
  sectionClass:string;
  titleClass:string;
  titleStyle?:TextStyle;
  description?:TextStyle;
  machines?:readonly RuntimeMachineOption[];
  selectedMachine?:string;
  onSelectMachine?:(id:string)=>void;
}){
  const blockStyle=(width:number,height:number)=>({width,height,borderRadius:radius.sm});
  const barClass='bg-muted/75';
  const headerClass='flex-row flex-wrap items-center justify-between gap-2 px-1';
  const envTitle=()=>p.remote?'PC 环境':p.remoteMachineName?`${p.remoteMachineName} 环境`:'本机环境';
  return <View testID="system-panel-loading" class={p.remote?layoutSpace.sectionGapMobile:layoutSpace.sectionGapDesktop}>
    <View class="gap-2">
      <View class={headerClass} style={{minHeight:28}}>
        <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
          <Text class={p.titleClass} style={p.titleStyle}>代理引擎</Text>
          <If when={!p.remote}>
            <RuntimeMachineSwitcher machines={p.machines} selectedMachine={p.selectedMachine} onSelectMachine={p.onSelectMachine}/>
          </If>
        </View>
        <StatusHint label="正在检测环境" description="检查代理引擎、Git 和版本信息" trigger={
          <View accessibilityLiveRegion="polite" class="py-2">
            <AppProgress indeterminate tone="primary" class="w-20" accessibilityLabel="正在检测环境"/>
          </View>
        }/>
      </View>
      <View class={p.remote?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:p.sectionClass}
        style={p.remote?mobileMinimalCardSurface():undefined}>
        <View class="flex-row items-center justify-between gap-2" style={{minHeight:p.remote?24:20}}>
          <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
            <View accessible={false} class={'w-[7px] h-[7px] rounded-full '+barClass}/>
            <View accessible={false} class={barClass} style={blockStyle(128,14)}/>
          </View>
          <View accessible={false} class={barClass} style={blockStyle(p.remote?44:42,14)}/>
        </View>
        <View class="flex-row items-center justify-between gap-2 pt-3 border-t border-border/60"
          style={{minHeight:p.remote?24:20}}>
          <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
            <View accessible={false} class={'w-[7px] h-[7px] rounded-full '+barClass}/>
            <View accessible={false} class={barClass} style={blockStyle(112,14)}/>
          </View>
          <View accessible={false} class={barClass} style={blockStyle(p.remote?44:42,14)}/>
        </View>
      </View>
    </View>

    <View class="gap-2">
      <View class={headerClass} style={{minHeight:28}}>
        <Text class={p.titleClass} style={p.titleStyle}>{envTitle()}</Text>
        <View accessible={false} class={barClass} style={blockStyle(64,22)}/>
      </View>
      <View class={p.remote?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:p.sectionClass}
        style={p.remote?mobileMinimalCardSurface():undefined}>
        <View class="flex-row items-center justify-between gap-3" style={{minHeight:p.remote?22:18}}>
          <Text class={captionClass} style={{...p.description,flexShrink:0}}>版本</Text>
          <View accessible={false} class={barClass} style={blockStyle(104,14)}/>
        </View>
        <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/50"
          style={{minHeight:p.remote?22:18}}>
          <Text class={captionClass} style={{...p.description,flexShrink:0}}>Git</Text>
          <View accessible={false} class={barClass} style={blockStyle(136,14)}/>
        </View>
        <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/50"
          style={{minHeight:p.remote?22:18}}>
          <Text class={captionClass} style={{...p.description,flexShrink:0}}>活动任务</Text>
          <View accessible={false} class={barClass} style={blockStyle(44,14)}/>
        </View>
        <View class="gap-2 pt-3 border-t border-border/60">
          <View class="flex-row items-center justify-between gap-2" style={{minHeight:28}}>
            <Text class={captionClass} style={p.description}>数据目录</Text>
            <View accessible={false} class={barClass} style={blockStyle(64,22)}/>
          </View>
          <View class={`${p.remote?'':'rounded-md bg-muted/50 border border-border/60'} ${layoutSpace.rowPad}`}
            style={p.remote?{...mobileMinimalCardSurface({tone:'muted',radius:14}),minHeight:34,justifyContent:'center'}:{borderRadius:radius.sm,minHeight:34,justifyContent:'center'}}>
            <View accessible={false} class="bg-card/85" style={blockStyle(196,14)}/>
          </View>
        </View>
      </View>
    </View>
  </View>;
}

const sectionClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;
const titleClass=`${typeClass.label} font-semibold text-muted-foreground`;

type SystemProps={
  request:RequestFn;
  remote?:boolean;
  remoteMachineName?:string;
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
};

export function SystemPanel(p:SystemProps & {root:()=>string;targetKey?:()=>string}){
  const panelKey=()=>`${p.targetKey?.()??p.selectedMachine??'local'}\0${p.root()}`;
  return <Each of={[panelKey()]} key={key=>key}>
    {()=><Loading fallback={<SystemLoadingPlaceholder remote={p.remote} remoteMachineName={p.remoteMachineName}
      sectionClass={sectionClass} titleClass={titleClass}
      description={p.remote?undefined:dialogStyles.description}
      machines={p.machines} selectedMachine={p.selectedMachine} onSelectMachine={p.onSelectMachine}/>}>
      <SystemDetails
        request={p.request}
        remote={p.remote}
        remoteMachineName={p.remoteMachineName}
        hideAppVersion={p.hideAppVersion}
        quota={p.quota}
        auth={p.auth}
        activeTasks={p.activeTasks}
        refreshSeq={p.refreshSeq}
        machines={p.machines}
        selectedMachine={p.selectedMachine}
        onSelectMachine={p.onSelectMachine}
        loginModalOpenFor={p.loginModalOpenFor}
        onOpenLogin={p.onOpenLogin}
        onAuthMutated={p.onAuthMutated}/>
    </Loading>}
  </Each>;
}

function SystemDetails(p:SystemProps){
  const isRemotePeer=()=>!p.remote && !!p.remoteMachineName;
  const showAppVersion=()=>!p.hideAppVersion && !p.remote && !isRemotePeer() && platform.desktop;
  const appVersion=()=>showAppVersion()?appInfo().version:undefined;
  const info=computed(async({signal})=>untracked(()=>p.request<System>('/system',{},{signal})));
  const copying=signal('');
  let closed=false;
  cleanup(()=>{closed=true;});

  let lastRefreshSeq=untracked(()=>p.refreshSeq?.()??0);
  effect(()=>{
    const seq=p.refreshSeq?.()??0;
    if(seq===lastRefreshSeq)return;
    lastRefreshSeq=seq;
    queueMicrotask(()=>{
      if(!closed)info.refetch();
    });
  });

  const description=p.remote?undefined:dialogStyles.description;
  const sectionHeaderClass='flex-row flex-wrap items-center justify-between gap-2 px-1';
  const valueStyle={...typeScale.label,fontWeight:400} as const;
  const valueMediumClass=`${typeClass.label} text-foreground`;
  const quotaEnabled=()=>!!p.quota && p.quota.supported();
  const authSupported=()=>!!p.auth && p.auth.supported();
  const authOffline=()=>Boolean(p.auth?.offline() || p.quota?.offline());
  const envTitle=()=>p.remote?'PC 环境':p.remoteMachineName?`${p.remoteMachineName} 环境`:'本机环境';
  const activeTasks=()=>Math.max(info()?.active??0,p.activeTasks?.()??0);

  function engineStatus(id:QuotaProviderId,cli:CliStatus):CliStatus{
    const authItem=authSupported()?p.auth?.provider(id):null;
    if(authItem){
      if(authItem.status==='not_installed' || !authItem.installed){
        return {ready:false,version:'',unavailable:false};
      }
      if(authItem.status==='authenticated'){
        return {
          ready:true,
          version:cli.version || authItem.version || authProviderFullLabel(id),
          minVersion:cli.minVersion,
          versionSupported:cli.versionSupported,
          unavailable:false,
          authMode:authItem.authMode??cli.authMode,
          account:authItem.account??cli.account
        };
      }
      if(authItem.status==='unauthenticated'){
        return {
          ready:false,
          version:cli.version || authItem.version || authProviderFullLabel(id),
          minVersion:cli.minVersion,
          versionSupported:cli.versionSupported,
          unavailable:false
        };
      }
      return {
        ready:Boolean(authItem.authenticated || cli.ready),
        version:cli.version || authItem.version || '',
        minVersion:cli.minVersion,
        versionSupported:cli.versionSupported,
        unavailable:!authItem.authenticated && !cli.ready,
        authMode:authItem.authMode??cli.authMode,
        account:authItem.account??cli.account
      };
    }
    const item=p.quota?.provider(id);
    if(item?.accountReady===undefined || item.stale)return cli;
    if(id==='antigravity' && item.status==='error')return cli;
    const notInstalled=item.status==='not_installed';
    return {
      ready:item.accountReady,
      version:notInstalled?'':cli.version,
      minVersion:notInstalled?undefined:cli.minVersion,
      versionSupported:notInstalled?undefined:cli.versionSupported,
      unavailable:item.status==='error' && !item.accountReady,
      authMode:cli.authMode,
      account:cli.account
    };
  }

  const quotaUpdated=computed(()=>{
    const at=p.quota?.snapshot()?.updatedAt;
    return at?formatRelativeAge(at,p.quota!.clockNow())+'更新':'';
  });

  function ProviderQuotaBlock(opt:{id:QuotaProviderId}){
    const entry=()=>p.quota?.provider(opt.id)??null;
    const visible=()=>{
      const item=entry();
      if(!item)return false;
      return item.status==='ready' || item.status==='api_key' || item.status==='error';
    };
    return <If when={quotaEnabled() && visible()}>
      <If when={p.remote} else={
        <View testID={'runtime-quota-'+opt.id} class="pl-4 pt-1">
          <QuotaProviderDetail provider={entry()!} nowMs={p.quota!.clockNow()} compact/>
        </View>
      }>
        <View testID={'runtime-quota-'+opt.id} class="pt-1">
          <QuotaProviderDetail provider={entry()!} nowMs={p.quota!.clockNow()} mobile/>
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
    if(!p.auth || !authSupported() || authOffline())return;
    const tasks=activeTasks();
    if(tasks>0){
      hapticNotify('warning');
      pushToast(`当前有 ${tasks} 项活动任务，请等待完成或先停止后再退出`,'warning');
      return;
    }
    const providerName=authProviderFullLabel(id);
    const authItem=p.auth.provider(id);
    const display=resolveAccountDisplay(authItem?.account??cli.account,authItem?.authMode??cli.authMode);
    const accountLabel=display.tooltip || display.primary;
    const machineLabel=p.remoteMachineName || (p.remote?p.auth.machineName():'');
    const answer=await confirmAlert({
      title:`退出 ${providerName} 账号？`,
      description:`退出后${machineLabel?` ${machineLabel} 将`:'将'}清除当前登录凭证${accountLabel?`（${accountLabel}）`:''}，再次使用需重新登录。`,
      closeOnEscape:true,
      closeOnBackdropPress:true,
      actions:[
        {id:'cancel',label:'取消',role:'cancel'},
        {id:'logout',label:'退出登录',role:'destructive'}
      ]
    });
    if(closed || answer?.action!=='logout')return;
    const liveTasks=activeTasks();
    if(liveTasks>0){
      hapticNotify('warning');
      pushToast(`当前有 ${liveTasks} 项活动任务，请等待完成或先停止后再退出`,'warning');
      return;
    }
    const res=await p.auth.logout(id);
    if(closed)return;
    if(res.ok){
      hapticNotify('success');
      pushToast(`已退出 ${providerName} 账号`,'success');
      if(p.onAuthMutated)p.onAuthMutated(id);
      else info.refetch();
    }else if(res.code!=='ABORT_ERR'){
      hapticNotify('error');
      pushToast(res.error || '退出登录失败','danger');
    }
  }

  return <View class={p.remote?layoutSpace.sectionGapMobile:layoutSpace.sectionGapDesktop}>
    <If when={!info() && !!info.error() && quotaEnabled()}>
      <QuotaDetailBody quota={p.quota!} touch={!!p.remote}
        canLogin={authSupported() && !authOffline()}
        onLogin={p.onOpenLogin?(id=>p.onOpenLogin!(id,{switchAccount:false})):undefined}/>
    </If>
    <If when={info.error()}>
      {e=><View class={p.remote?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:`rounded-[10px] bg-destructive/10 ${layoutSpace.cardPadDesktop} ${layoutSpace.inlineGap}`}
        style={p.remote?mobileMinimalCardSurface({tone:'danger'}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
        <If when={!p.remote && (p.machines?.length??0)>1}>
          <View class="flex-row items-center justify-between gap-2 pb-1">
            <Text class={titleClass}>代理引擎</Text>
            <RuntimeMachineSwitcher machines={p.machines} selectedMachine={p.selectedMachine} onSelectMachine={p.onSelectMachine}/>
          </View>
        </If>
        <View class="flex-row items-center gap-2">
          <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
          <Text class="flex-1 text-destructive" style={{...valueStyle,minWidth:0}}>{formatAccessError(e())}</Text>
        </View>
        <View style={p.remote?undefined:dialogStyles.actions}>
          <Action size={p.remote?'sm':'md'} touch={p.remote} label="重试" hint="重新检测环境"
            busy={info.loading()} busyLabel="检测中" onPress={()=>info.refetch()}/>
        </View>
      </View>}
    </If>
    <If when={info()}>{data=><>
      <View class="gap-2">
        <View class={sectionHeaderClass}>
          <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
            <Text class={titleClass}>代理引擎</Text>
            <If when={!p.remote}>
              <RuntimeMachineSwitcher machines={p.machines} selectedMachine={p.selectedMachine} onSelectMachine={p.onSelectMachine}/>
            </If>
          </View>
          <If when={quotaEnabled() && !p.quota!.offline()}>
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
        <View class={p.remote?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:sectionClass}
          style={p.remote?mobileMinimalCardSurface():undefined}>
          <View class="gap-2">
            <CliEngineRow
              id="codex"
              status={engineStatus('codex',data().codex)}
              auth={authSupported()?p.auth?.provider('codex'):null}
              activeLogin={authSupported()?p.auth?.loginFor('codex'):null}
              authSupported={authSupported()}
              authOffline={authOffline()}
              busyAction={authSupported()?p.auth?.busyAction('codex')??null:null}
              activeTasks={activeTasks()}
              loginModalOpen={!!p.loginModalOpenFor?.('codex')}
              missing="Codex CLI"
              loginCmd="codex login"
              remote={p.remote}
              copying={copying()==='codex'}
              onCopy={()=>void copyText('codex','codex login','已复制登录命令')}
              onLogin={p.onOpenLogin?(switchAccount=>p.onOpenLogin!('codex',{switchAccount})):undefined}
              onCancelLogin={()=>void handleCancelLogin('codex')}
              onLogout={()=>void handleLogout('codex',data().codex)}/>
            <ProviderQuotaBlock id="codex"/>
          </View>
          <If when={data().antigravity}>{agy=>
            <View class="gap-2 pt-3 border-t border-border/60">
              <CliEngineRow
                id="antigravity"
                status={engineStatus('antigravity',antigravityStatus(agy()))}
                auth={authSupported()?p.auth?.provider('antigravity'):null}
                activeLogin={authSupported()?p.auth?.loginFor('antigravity'):null}
                authSupported={authSupported()}
                authOffline={authOffline()}
                busyAction={authSupported()?p.auth?.busyAction('antigravity')??null:null}
                activeTasks={activeTasks()}
                loginModalOpen={!!p.loginModalOpenFor?.('antigravity')}
                missing="Antigravity"
                loginCmd="agy login"
                remote={p.remote}
                copying={copying()==='antigravity'}
                onCopy={()=>void copyText('antigravity','agy login','已复制登录命令')}
                onLogin={p.onOpenLogin?(switchAccount=>p.onOpenLogin!('antigravity',{switchAccount})):undefined}
                onCancelLogin={()=>void handleCancelLogin('antigravity')}
                onLogout={()=>void handleLogout('antigravity',antigravityStatus(agy()))}/>
              <ProviderQuotaBlock id="antigravity"/>
            </View>
          }</If>
        </View>
      </View>

      <View class="gap-2">
        <View class={sectionHeaderClass}>
          <Text class={titleClass}>{envTitle()}</Text>
          <Action variant="ghost" size="sm" centered touch={p.remote}
            busy={info.loading()} busyLabel="检测中" label="重新检测"
            hint="检测环境和代理引擎"
            onPress={()=>{
              info.refetch();
              if(quotaEnabled())void p.quota!.refresh(true);
              if(p.auth && !p.auth.offline())void p.auth.refresh(true);
            }}/>
        </View>
        <View class={p.remote?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:sectionClass}
          style={p.remote?mobileMinimalCardSurface():undefined}>
          <View class="flex-row items-center justify-between gap-3">
            <Text class={captionClass} style={{...description,flexShrink:0}}>原生扩展版本</Text>
            <Text class={valueMediumClass} style={{...tabular,flexShrink:1,minWidth:0,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
              {data().release}
            </Text>
          </View>
          <If when={showAppVersion()}>
            <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/50">
              <Text class={captionClass} style={description}>应用版本</Text>
              <Text class={valueMediumClass} style={tabular}>{appVersion()?'Avalonz v'+appVersion():'未知'}</Text>
            </View>
          </If>
          <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/50">
            <Text class={captionClass} style={{...description,flexShrink:0}}>Git</Text>
            <Text class="text-foreground" tooltip={tooltip(data().git)}
              style={{...codeFont,...tabular,...(p.remote?valueStyle:typeScale.caption),flexShrink:1,minWidth:0,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
              {data().git}
            </Text>
          </View>
          <View class="flex-row items-center justify-between gap-3 pt-3 border-t border-border/50">
            <Text class={captionClass} style={{...description,flexShrink:0}}>活动任务</Text>
            <Text class="text-foreground" style={{...valueStyle,...tabular,flexShrink:1,minWidth:0,textAlign:'right'}}>
              {(data().active??0)+' 项'}
            </Text>
          </View>
          <View class="gap-2 pt-3 border-t border-border/60">
            <View class="flex-row items-center justify-between gap-2">
              <Text class={captionClass} style={description}>数据目录</Text>
              <View style={{flexShrink:0}}>
                <Action variant="ghost" size="sm" centered touch={p.remote}
                  disabled={!data().state}
                  busy={copying()==='state-path'} busyLabel="复制中"
                  label="复制路径" hint="复制数据目录路径"
                  onPress={()=>void copyText('state-path',data().state,'已复制路径')}/>
              </View>
            </View>
            <View class={`${p.remote?'':'rounded-md bg-muted/50 border border-border/60'} overflow-hidden`}
              style={p.remote?mobileMinimalCardSurface({tone:'muted',radius:14}):{borderRadius:radius.sm}}>
              <AppScroll horizontal contentClass={layoutSpace.rowPad}>
                <Text class="text-foreground" style={{...codeFont,...(p.remote?valueStyle:typeScale.caption),numberOfLines:1}}>{data().state}</Text>
              </AppScroll>
            </View>
          </View>
        </View>
      </View>
    </>}</If>
  </View>;
}
