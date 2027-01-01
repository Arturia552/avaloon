import {batch,cleanup,Clipboard,effect,Image,platform,reduceMotion,signal,Text,untracked,View} from 'nsh';
import {Button} from 'nsh/base';
import {Application} from 'nsh/desktop';
import {Workbench,type Operation} from 'avaloon-native';
import {
  type AuthorizedDeviceItem,
  type LanDiscoveredPeer,
  type PeerIntroductionItem,
  type RemotePeerSummary
} from '../shared/remote-protocol';
import {formatAccessError} from '../shared/request';
import {callWorkbenchOperation,desktopRequest} from './client';
import {
  Action,AppInput,AppProgress,AppSelect,AppSwitch,Collapsible,EmptyState,Glyph,SkeletonBlock,Spinner,StatusDot,
  captionClass,chatType,codeFont,color,confirmAlert,createDelayedReveal,dialogStyles,easeOutCurve,focusRingClass,headingClass,layoutSpace,motion,pressScale,pressTransition,pushToast,radius,softShadow,spring,tabular,typeClass,typeScale,type SemanticTone
} from '../shared/ui';

export type OutboundPendingState={
  peerId?:string;
  peerName:string;
  code:string;
  sessionId?:string;
};

export type TunnelStateKind='stopped'|'starting'|'connected'|'reconnecting'|'error';
export type CloudflaredBinarySource='custom'|'managed'|'path';

export type TunnelBinaryStatus={
  available:boolean;
  path:string|null;
  version:string|null;
  source:CloudflaredBinarySource|null;
  installing:boolean;
  installError:string|null;
};

export type TunnelStatus={
  configured:boolean;
  state:TunnelStateKind;
  online:boolean;
  domain:string;
  port:number;
  originUrl:string;
  activeConnections:number;
  error:string|null;
  binary:TunnelBinaryStatus;
};

export type RemoteStatus={
  enabled:boolean;online:boolean;pcId?:string;pcName:string;
  relayUrl?:string;
  tunnelDomain?:string;hasTunnelToken?:boolean;tunnelPort?:number;cloudflaredPath?:string;
  directPort?:number;
  allowCgnatDirect?:boolean;
  localRepos?:string[];
  tunnel?:TunnelStatus;
  directEndpoints?:string[];
  lanDiscovery?:boolean;
  preventSleep:boolean;onlineDevices:string[];
  invite:{url?:string;qr:string;shortCode:string|null;pairToken?:string|null}|null;
  pairToken?:string|null;
  pending:{deviceName:string;code:string;transcript:string;deviceKind?:string;isPc?:boolean}|null;
  outboundPending?:(OutboundPendingState & {transcript?:string})|null;
  lanPeers?:LanDiscoveredPeer[];
  introductions?:PeerIntroductionItem[];
  peers?:RemotePeerSummary[];
  devices:AuthorizedDeviceItem[];
};

const DEFAULT_TUNNEL_PORT=8787;
const DEFAULT_DIRECT_PORT=41821;
const EMPTY_BINARY_STATUS:TunnelBinaryStatus={
  available:false,path:null,version:null,source:null,installing:false,installError:null
};

export function remoteRequest(op:Operation,body:object={}):Promise<RemoteStatus>{
  return callWorkbenchOperation<RemoteStatus>(op,body);
}

function binarySourceLabel(source:CloudflaredBinarySource|null|undefined):string{
  if(source==='custom')return '自定义路径';
  if(source==='managed')return '应用托管';
  if(source==='path')return '系统 PATH';
  return '';
}

function formatSas(code:string):string{
  return code.length===6?code.slice(0,3)+' '+code.slice(3):code;
}

function deviceKindLabel(kind?:string):string{
  if(kind==='owner_pc')return '自有 PC';
  if(kind==='mobile')return '本人手机';
  return '';
}

function pendingDeviceMode(pending:{deviceKind?:string;isPc?:boolean}):'mobile'|'owner_pc'{
  return pending.deviceKind==='mobile' || pending.isPc===false?'mobile':'owner_pc';
}

function peerLinkMeta(peer:RemotePeerSummary):{
  label:string;
  dotTone:SemanticTone;
  badgeClass:string;
  textClass:string;
}{
  if(peer.revoked){
    return {
      label:'授权已吊销',
      dotTone:'danger',
      badgeClass:'bg-destructive/10 border-destructive/30',
      textClass:'text-destructive'
    };
  }
  if(!peer.online || peer.linkMode==='offline'){
    return {
      label:'离线只读',
      dotTone:'muted',
      badgeClass:'bg-card border-border/70',
      textClass:'text-muted-foreground'
    };
  }
  const inbound=peer.linkDirection==='inbound';
  const label=peer.linkMode==='direct'
    ? (inbound?'反向直连':'直连')
    : (inbound?'反向隧道':'隧道');
  return {
    label,
    dotTone:'success',
    badgeClass:'bg-card border-border/70',
    textClass:'text-muted-foreground'
  };
}

type ConnectPairResponse=Partial<OutboundPendingState> & {status?:'pending'};

export function RemotePanel(){
  const status=signal<RemoteStatus|null>(null),loadError=signal(''),error=signal(''),operation=signal('');
  const confirming=signal(false);
  const busy=()=>!!operation();
  const domain=signal(''),token=signal(''),portInput=signal(String(DEFAULT_TUNNEL_PORT)),customPath=signal(''),name=signal('');
  const directPortInput=signal(String(DEFAULT_DIRECT_PORT));
  const allowCgnatDirect=signal(true);
  const configOpen=signal(false);
  const advancedOpen=signal(false);
  const login=signal<boolean|null>(null);
  const readingLogin=signal(true);

  const peers=signal<RemotePeerSummary[]>([]);
  const lanPeers=signal<LanDiscoveredPeer[]>([]);
  const introductions=signal<PeerIntroductionItem[]>([]);
  const outboundPending=signal<OutboundPendingState|null>(null);
  const pairInput=signal('');
  const expandedPeers=signal<Record<string,boolean>>({});
  const peerNameDrafts=signal<Record<string,string>>({});
  const mapLocalDrafts=signal<Record<string,string>>({});
  const mapRemoteDrafts=signal<Record<string,string>>({});

  let initialized=false,configTouched=false,version=0,closed=false;

  async function refresh(){
    const current=++version;
    if(!untracked(status) && untracked(loadError))loadError.set('');
    try{
      const prevOnline=!!status()?.online;
      const next=await remoteRequest('remoteStatus');
      if(closed || current!==version)return;
      if(!initialized){
        batch(()=>{
          domain.set(next.tunnelDomain??'');
          portInput.set(String(next.tunnelPort??DEFAULT_TUNNEL_PORT));
          directPortInput.set(String(next.directPort??DEFAULT_DIRECT_PORT));
          allowCgnatDirect.set(next.allowCgnatDirect??true);
          customPath.set(next.cloudflaredPath??'');
          name.set(next.pcName??'');
          configOpen.set(!next.enabled || (!next.online && !next.directEndpoints?.length));
        });
        initialized=true;
      }else if(next.enabled && next.online && !prevOnline && !configTouched){
        configOpen.set(false);
      }

      batch(()=>{
        loadError.set('');
        status.set(next);
        peers.set(next.peers??[]);
        lanPeers.set(next.lanPeers??[]);
        introductions.set(next.introductions??[]);
        outboundPending.set(next.outboundPending??null);
      });
    }catch(e){
      if(!closed && current===version){
        batch(()=>{
          status.set(null);
          loadError.set(formatAccessError(e));
        });
      }
    }
  }

  const stopRemote=Workbench.on('remote',()=>void refresh());
  const stopChange=Workbench.on('change',topic=>{
    if(topic==='peers')void refresh();
  });
  cleanup(()=>{closed=true;stopRemote();stopChange();});
  effect(()=>{
    let active=true;
    queueMicrotask(()=>{
      if(!active || closed)return;
      untracked(()=>{
        void refresh();
        void Application.launchAtLogin()
          .then(v=>{if(!closed)login.set(v);})
          .catch(e=>{if(!closed)error.set(formatAccessError(e));})
          .finally(()=>{if(!closed)readingLogin.set(false);});
      });
    });
    return ()=>{active=false;};
  });

  async function run(key:string,action:()=>Promise<unknown>){
    if(busy())return;
    batch(()=>{
      operation.set(key);
      error.set('');
    });
    try{await action();}
    catch(e){if(!closed)error.set(formatAccessError(e));}
    finally{
      if(!closed){
        await refresh();
        operation.set('');
      }
    }
  }

  function configure(enabled:boolean){
    if(busy())return;
    const wasEnabled=!!status()?.enabled;
    return run(!enabled?'disable':wasEnabled?'reconnect':'enable',async()=>{
      const tunnelDomain=domain().trim();
      const tunnelToken=token().trim();
      const cloudflaredPath=customPath().trim();
      const tunnelPortRaw=portInput().trim();
      const directPortRaw=directPortInput().trim();
      const body=!enabled
        ? {enabled}
        : {
            enabled,
            pcName:name().trim(),
            tunnelDomain,
            ...(tunnelToken?{tunnelToken}:{}),
            tunnelPort:tunnelPortRaw || DEFAULT_TUNNEL_PORT,
            directPort:directPortRaw || DEFAULT_DIRECT_PORT,
            allowCgnatDirect:allowCgnatDirect(),
            cloudflaredPath
          };
      const updated=await remoteRequest('remoteConfigure',body);
      if(closed)return;
      const updatedDomain=updated.tunnelDomain??'';
      const lanFailed=enabled && !updated.directEndpoints?.length && !updatedDomain;
      configTouched=false;
      batch(()=>{
        token.set('');
        domain.set(updatedDomain);
        portInput.set(String(updated.tunnelPort??DEFAULT_TUNNEL_PORT));
        directPortInput.set(String(updated.directPort??DEFAULT_DIRECT_PORT));
        allowCgnatDirect.set(updated.allowCgnatDirect??true);
        customPath.set(updated.cloudflaredPath??'');
        name.set(updated.pcName??'');
        status.set(updated);
        configOpen.set(!enabled || lanFailed);
      });
      if(lanFailed){
        error.set('局域网监听失败。请检查端口占用后保存并重连');
        return;
      }
      pushToast(!enabled?'已关闭远程访问':wasEnabled?'已保存配置':'已开启远程访问',enabled?'success':'default');
    });
  }

  function installCloudflared(){
    if(status()?.tunnel?.binary?.installing)return;
    return run('tunnelInstall',async()=>{
      const updated=await desktopRequest<RemoteStatus>('/remote/tunnel/install',{});
      if(closed)return;
      status.set(updated);
      pushToast(updated.tunnel?.binary?.available?'cloudflared 已就绪':'已开始后台下载 cloudflared',
        updated.tunnel?.binary?.available?'success':'default');
    });
  }

  function command(op:Operation,body:object={},suffix='',toast?:string){
    return run(op+suffix,async()=>{
      const updated=await remoteRequest(op,body);
      if(!closed)status.set(updated);
      if(toast)pushToast(toast,'success');
    });
  }

  async function copyText(value:string,label:string){
    try{
      await Clipboard.writeText(value);
      pushToast('已复制'+label,'success');
    }catch(e){
      pushToast('复制失败：'+formatAccessError(e),'danger');
    }
  }

  function approvePending(pending:{deviceName:string;code:string;transcript:string;deviceKind?:string;isPc?:boolean}){
    const mode=pendingDeviceMode(pending);
    return command(
      'remoteApprove',
      {transcript:pending.transcript,mode},
      pending.transcript,
      mode==='mobile'?'已授权 '+pending.deviceName:'已配对并信任 '+pending.deviceName
    );
  }

  function connectByToken(){
    const raw=pairInput().trim();
    if(!raw)return;
    return run('connectPair',async()=>{
      const res=await desktopRequest<ConnectPairResponse>('/peers/connect-pair',{token:raw});
      if(closed)return;
      pairInput.set('');
      const nextOut=res?.code?(res as OutboundPendingState):null;
      outboundPending.set(nextOut);
      pushToast(nextOut?'请在目标 PC 核对 6 位校验码，一致后再授权':'已发送配对请求','success');
    });
  }

  function pairLanPeer(peer:LanDiscoveredPeer){
    return run('lanPair:'+peer.pcId,async()=>{
      const res=await desktopRequest<ConnectPairResponse>('/peers/connect-pair',{
        pcId:peer.pcId,
        pcName:peer.name,
        endpoint:peer.endpoint,
        ...(peer.pkFingerprint?{pkFingerprint:peer.pkFingerprint}:{})
      });
      if(closed)return;
      if(res?.code)outboundPending.set(res as OutboundPendingState);
      pushToast('已向 '+peer.name+' 申请配对','success');
    });
  }

  function togglePeerManage(peer:RemotePeerSummary){
    const nextOpen=!expandedPeers()[peer.pcId];
    batch(()=>{
      expandedPeers.set({...expandedPeers(),[peer.pcId]:nextOpen});
      if(nextOpen && peerNameDrafts()[peer.pcId]===undefined){
        peerNameDrafts.set({...peerNameDrafts(),[peer.pcId]:peer.name});
      }
    });
  }

  async function removePeer(peer:RemotePeerSummary){
    if(busy() || confirming())return;
    confirming.set(true);
    let answer:Awaited<ReturnType<typeof confirmAlert>>|undefined;
    try{
      answer=await confirmAlert({
        title:'移除 "'+peer.name+'"？',
        description:'将移除该 PC 的配对记录及仓库路径映射。',
        closeOnEscape:true,
        closeOnBackdropPress:true,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:'remove',label:'移除',role:'destructive'}
        ]
      });
    }catch(e){
      if(!closed)error.set(formatAccessError(e));
      return;
    }finally{
      confirming.set(false);
    }
    if(closed || answer?.action!=='remove')return;
    await run('removePeer:'+peer.pcId,async()=>{
      await desktopRequest('/peers/configure',{peerId:peer.pcId,remove:true});
      if(!closed){
        const nextExpanded={...expandedPeers()};
        delete nextExpanded[peer.pcId];
        expandedPeers.set(nextExpanded);
        pushToast('已移除 '+peer.name,'success');
      }
    });
  }

  function savePeerName(peer:RemotePeerSummary){
    const nextName=(peerNameDrafts()[peer.pcId]??peer.name).trim();
    if(!nextName)return;
    return run('renamePeer:'+peer.pcId,async()=>{
      await desktopRequest('/peers/configure',{peerId:peer.pcId,name:nextName});
      if(!closed){
        const nextDrafts={...peerNameDrafts()};
        delete nextDrafts[peer.pcId];
        peerNameDrafts.set(nextDrafts);
        pushToast('已更新显示名称','success');
      }
    });
  }

  function saveRepoMapping(peerId:string,localRoot:string,remoteRoot:string){
    const trimmedLocal=localRoot.trim();
    const trimmedRemote=remoteRoot.trim();
    if(!trimmedLocal)return;
    const key=(trimmedRemote?'mapRepo:':'unmapRepo:')+peerId+':'+trimmedLocal;
    return run(key,async()=>{
      await desktopRequest('/handoff/map-repo',{
        targetPcId:peerId,
        localRoot:trimmedLocal,
        remoteRoot:trimmedRemote
      });
      if(!closed){
        if(trimmedRemote){
          mapRemoteDrafts.set({...mapRemoteDrafts(),[peerId]:''});
        }
        pushToast(trimmedRemote?'已保存仓库路径映射':'已删除仓库路径映射','success');
      }
    });
  }

  function cancelOutbound(){
    const current=outboundPending();
    return run('cancelOutbound',async()=>{
      await desktopRequest('/peers/cancel-outbound',{
        sessionId:current?.sessionId,
        peerId:current?.peerId
      });
      if(!closed){
        outboundPending.set(null);
        pushToast('已取消配对请求');
      }
    });
  }

  function acceptIntroduction(intro:PeerIntroductionItem){
    return run('acceptIntro:'+intro.peerPc,async()=>{
      await desktopRequest('/peers/accept-intro',{peerPc:intro.peerPc});
      pushToast('已信任并连接 '+intro.peerName,'success');
    });
  }

  async function revokeDevice(device:{id:string;name:string}){
    if(busy() || confirming())return;
    confirming.set(true);
    let answer:Awaited<ReturnType<typeof confirmAlert>>|undefined;
    try{
      answer=await confirmAlert({
        title:'吊销 "'+device.name+'" 的授权？',
        description:'设备将立即断开。再次访问需重新配对。',
        closeOnEscape:true,
        closeOnBackdropPress:true,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:'revoke',label:'吊销授权',role:'destructive'}
        ]
      });
    }catch(e){
      if(!closed)error.set(formatAccessError(e));
      return;
    }finally{
      confirming.set(false);
    }
    if(closed || answer?.action!=='revoke')return;
    await command('remoteRevoke',{deviceId:device.id},device.id,'已吊销 '+device.name+' 的授权');
  }

  async function setLogin(enabled:boolean){
    try{
      await Application.setLaunchAtLogin(enabled);
      if(enabled && platform.os==='windows'){
        try{Workbench.markLoginLaunch();}catch(e){await Application.setLaunchAtLogin(false);throw e;}
      }
    }finally{
      const current=await Application.launchAtLogin();
      if(!closed)login.set(current);
    }
  }

  function toggleLogin(enabled:boolean){
    return run('login',async()=>{
      await setLogin(enabled);
      pushToast(enabled?'已开启登录时启动':'已关闭登录时启动','success');
    });
  }

  function togglePreventSleep(next:boolean){
    if(!status())return;
    return run('preventSleep',async()=>{
      const updated=await remoteRequest('remoteBackground',{preventSleep:next});
      if(!closed)status.set(updated);
      pushToast(next?'已开启防自动睡眠':'已关闭防自动睡眠','success');
    });
  }

  const loginLabel=platform.os==='windows'?'登录时启动到托盘':'登录时启动';
  const showInitialSkeleton=createDelayedReveal(()=>!status() && !loadError());
  const showReadingLogin=createDelayedReveal(()=>readingLogin());
  const showSavingLogin=createDelayedReveal(()=>operation()==='login');
  const showSavingPreventSleep=createDelayedReveal(()=>operation()==='preventSleep');

  const titleClass=`${typeClass.label} font-semibold text-muted-foreground`;
  const sectionClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop}`;
  const rowClass=`flex-row flex-wrap items-center justify-between gap-2 rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.rowPad}`;
  const pairingClass=`rounded-lg border border-border/70 bg-sidebar/55 ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;

  return <View class="gap-4">
    <If when={status() && error()}>{message=><View class={`rounded-[10px] bg-destructive/10 ${layoutSpace.cardPadDesktop} flex-row items-center gap-2`}
      style={{borderWidth:1,borderColor:color.tintDangerBorder}}>
      <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
      <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.caption} text-destructive`} style={{minWidth:0}}>{message()}</Text>
    </View>}</If>

    <If when={status()} else={<If when={loadError()} else={
      <If when={showInitialSkeleton()}>
        <View testID="remote-panel-loading" accessibilityLabel="正在读取远程设置" accessibilityLiveRegion="polite" class="gap-4">
          <View class="gap-2">
            <View class="px-1"><SkeletonBlock width={64} height={14}/></View>
            <View class={`${sectionClass} ${layoutSpace.cardGap}`}>
              <View class="flex-row items-center justify-between gap-2">
                <View class="flex-row items-center gap-2">
                  <SkeletonBlock width={7} height={7} radius={4}/>
                  <SkeletonBlock width={132} height={16}/>
                </View>
                <SkeletonBlock width={76} height={24}/>
              </View>
              <SkeletonBlock width="78%" height={14}/>
            </View>
          </View>
          <View class="gap-2">
            <View class="px-1"><SkeletonBlock width={76} height={14}/></View>
            <View class={`${sectionClass} ${layoutSpace.cardGap}`}>
              <SkeletonBlock width="68%" height={14}/>
              <SkeletonBlock width={120} height={32}/>
            </View>
          </View>
        </View>
      </If>
    }>
      {message=><View class={`rounded-[10px] bg-destructive/10 ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`}
        style={{borderWidth:1,borderColor:color.tintDangerBorder}}>
        <View class="flex-row items-center gap-2">
          <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
          <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.caption} text-destructive`} style={{minWidth:0}}>{message()}</Text>
        </View>
        <View style={dialogStyles.actions}>
          <Action size="sm" leadingIcon="refresh" label="重试" hint="重新读取远程设置" onPress={()=>void refresh()}/>
        </View>
      </View>}
    </If>}>{data=>{
      const showConfig=()=>!data().enabled || configOpen();
      const lanReady=()=>data().enabled && !!data().directEndpoints?.length;
      const savedDomain=()=>data().tunnelDomain??'';
      const hasTunnel=()=>!!savedDomain();
      const hasTunnelToken=()=>Boolean(data().hasTunnelToken);
      const tunnelConfigured=()=>Boolean(data().tunnel?.configured??(hasTunnel() && hasTunnelToken()));
      const tunnelState=():TunnelStateKind=>{
        if(data().tunnel?.state)return data().tunnel!.state;
        if(!data().enabled || !tunnelConfigured())return 'stopped';
        return data().online?'connected':'starting';
      };
      const tunnelOnline=()=>data().enabled && Boolean(data().tunnel?.online??(tunnelState()==='connected' || (hasTunnel() && data().online)));
      const inviteHasMobileQr=()=>!!data().invite?.url?.startsWith('avaloon://');
      const tunnelError=()=>data().tunnel?.error?.trim() || '';
      const tunnelBinary=():TunnelBinaryStatus=>data().tunnel?.binary??EMPTY_BINARY_STATUS;
      const tunnelInstallError=()=>tunnelBinary().installError?.trim() || '';
      const binaryInstalling=()=>tunnelBinary().installing || operation()==='tunnelInstall';
      const tunnelActiveConnections=()=>data().tunnel?.activeConnections??0;
      const liveOriginUrl=()=>data().tunnel?.originUrl || ('http://127.0.0.1:'+(data().tunnelPort??DEFAULT_TUNNEL_PORT));
      const localRepos=()=>data().localRepos??[];
      const tunnelStatusMeta=():{tone:SemanticTone;activity:'static'|'running';label:string;dangerText?:boolean}=>{
        if(!hasTunnel())return {tone:'muted',activity:'static',label:'Tunnel 未配置'};
        if(!data().enabled)return {tone:'muted',activity:'static',label:'Tunnel 已关闭'};
        switch(tunnelState()){
          case 'connected':return {tone:'success',activity:'static',label:'Tunnel 已连接'};
          case 'starting':return {tone:'primary',activity:'running',label:'Tunnel 启动中'};
          case 'reconnecting':return {tone:'primary',activity:'running',label:'Tunnel 重连中'};
          case 'error':return {tone:'danger',activity:'static',label:'Tunnel 连接异常',dangerText:true};
          default:return {tone:'muted',activity:'static',label:'Tunnel 已停止'};
        }
      };
      const showBinaryStatus=()=>showConfig() || hasTunnel() || binaryInstalling() || !!tunnelInstallError() || !!tunnelError();
      const canInvite=()=>data().enabled && (tunnelOnline() || lanReady());
      const showAdvanced=()=>advancedOpen() || outboundPending()!==null;
      const summary=()=>{
        const parts=[(data().pcName??'').trim(),savedDomain()].filter(Boolean);
        if(tunnelOnline() && tunnelActiveConnections()>0){
          parts.push(tunnelActiveConnections()+' 条连接');
        }
        return parts.join(' - ');
      };
      const inviteToken=()=>data().invite?.pairToken ?? data().pairToken ?? '';

      return <>
        <If when={introductions().length>0}>
          <View class="gap-2">
            <View class="px-1">
              <Text role="header" accessibilityLevel={3} class={titleClass}>待确认推荐</Text>
            </View>
            <View testID="peer-intro-banner" class={`${sectionClass} ${layoutSpace.cardGap}`}>
              <View class="gap-1">
                <View class="flex-row items-center gap-2">
                  <StatusDot tone="warning"/>
                  <Text role="header" accessibilityLevel={4} class={headingClass}>自有 PC 推荐的设备</Text>
                </View>
                <Text class={captionClass} style={dialogStyles.description}>确认信任后即可连接，无需扫码。</Text>
              </View>
              <Each of={introductions()} key={item=>item.peerPc}>
                {intro=><View class={rowClass}>
                  <View class="flex-1 gap-1" style={{minWidth:0}}>
                    <Text class="text-foreground" style={{...dialogStyles.label,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {intro().peerName}
                    </Text>
                    <Text class={captionClass} style={{...dialogStyles.description,...codeFont,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {'设备指纹：'+intro().peerPk.slice(0,16)}
                    </Text>
                  </View>
                  <Action variant={introductions().length>1?'tonal':'primary'} size="sm" centered disabled={busy()}
                    busy={operation()==='acceptIntro:'+intro().peerPc} busyLabel="连接中"
                    label="信任并连接" onPress={()=>void acceptIntroduction(intro())}/>
                </View>}
              </Each>
            </View>
          </View>
        </If>

        <View class="gap-2">
          <View class="px-1">
            <Text role="header" accessibilityLevel={3} class={titleClass}>访问状态</Text>
          </View>
          <View class={sectionClass}>
            <View class="flex-row flex-wrap items-center justify-between gap-3">
              <View class="flex-1 gap-1" style={{minWidth:180}}>
                <View class="flex-row flex-wrap items-center gap-3">
                  <View class="flex-row items-center gap-2">
                    <StatusDot tone={lanReady()?'success':data().enabled?'danger':'muted'}/>
                    <Text class={headingClass}>
                      {!data().enabled?'远程访问已关闭':lanReady()?'局域网直连已开启':'局域网监听失败'}
                    </Text>
                  </View>
                  <View testID="tunnel-status-badge" class="flex-row items-center gap-2">
                    <StatusDot tone={tunnelStatusMeta().tone} activity={tunnelStatusMeta().activity}/>
                    <Text class={tunnelStatusMeta().dangerText?'text-destructive':captionClass} style={dialogStyles.description}>
                      {tunnelStatusMeta().label}
                    </Text>
                  </View>
                </View>
                <If when={!!summary()}>
                  <Text class={captionClass} style={{...dialogStyles.description,...tabular,numberOfLines:1,textOverflow:'ellipsis'}}>{summary()}</Text>
                </If>
                <Text class={captionClass} style={dialogStyles.description}>
                  同一局域网免域名直连；跨网访问可按需配置 Cloudflare Tunnel。
                </Text>
              </View>
              <If when={data().enabled}>
                <View class="flex-row flex-wrap items-center gap-2" style={{flexShrink:0}}>
                  <If when={canInvite() || !configOpen()}>
                    <Action variant="ghost" size="sm" centered
                      expanded={showConfig()}
                      label={configOpen()?'收起配置':'编辑配置'}
                      trailingIcon={configOpen()?'chevronUp':'chevronDown'}
                      onPress={()=>{configTouched=true;configOpen.set(!configOpen());}}/>
                  </If>
                  <Action variant="danger-chip" size="sm" centered disabled={busy()}
                    busy={operation()==='disable'} busyLabel="正在关闭"
                    label="关闭远程访问" onPress={()=>void configure(false)}/>
                </View>
              </If>
            </View>

            <If when={!!tunnelError()}>
              <View testID="tunnel-error-banner" class={`mt-3 rounded-lg bg-destructive/10 ${layoutSpace.rowPad} flex-row items-center gap-2`}
                style={{borderWidth:1,borderColor:color.tintDangerBorder}}>
                <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
                <Text accessibilityLiveRegion="polite" class="flex-1 text-destructive" style={{...typeScale.caption,minWidth:0}}>
                  {tunnelError()}
                </Text>
              </View>
            </If>

            <If when={showBinaryStatus()}>
              <View testID="cloudflared-status-card" class={`mt-3 rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.rowPad} gap-2`}>
                <View class="flex-row flex-wrap items-center justify-between gap-2">
                  <View class="flex-1 gap-1" style={{minWidth:160}}>
                    <View class="flex-row flex-wrap items-center gap-2">
                      <StatusDot
                        tone={binaryInstalling()?'primary':tunnelBinary().available?'success':tunnelInstallError()?'danger':'warning'}
                        activity={binaryInstalling()?'running':'static'}/>
                      <Text class="text-foreground" style={{...dialogStyles.label,...tabular,minWidth:0,flexShrink:1}}>
                        {binaryInstalling()
                          ? '正在下载 cloudflared'
                          : tunnelBinary().available
                            ? ('cloudflared'+(tunnelBinary().version?' '+tunnelBinary().version:''))
                            : 'cloudflared 未安装'}
                      </Text>
                      <If when={!binaryInstalling() && tunnelBinary().available && !!binarySourceLabel(tunnelBinary().source)}>
                        <View class="px-2 py-1 rounded-md bg-card border border-border/70" style={{flexShrink:0}}>
                          <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>
                            {binarySourceLabel(tunnelBinary().source)}
                          </Text>
                        </View>
                      </If>
                    </View>
                    <If when={!binaryInstalling() && tunnelBinary().available?tunnelBinary().path:null}>{path=>
                      <Text class={captionClass}
                        style={{...dialogStyles.description,...codeFont,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {path()}
                      </Text>
                    }</If>
                    <If when={!binaryInstalling() && !tunnelBinary().available}>
                      <Text class={captionClass} style={dialogStyles.description}>
                        仅跨网 Tunnel 需要此组件；可下载托管版本，或在高级设置中指定路径。
                      </Text>
                    </If>
                  </View>
                  <If when={!tunnelBinary().available || binaryInstalling()} else={
                    <Text class={`${typeClass.caption} font-medium text-muted-foreground`} style={{flexShrink:0}}>已就绪</Text>
                  }>
                    <Action variant="tonal" size="sm" centered
                      disabled={busy() || binaryInstalling()}
                      label={binaryInstalling()?'下载中':tunnelInstallError()?'重试下载':'下载 cloudflared'}
                      onPress={()=>void installCloudflared()}/>
                  </If>
                </View>
                <If when={binaryInstalling()}>
                  <AppProgress indeterminate tone="primary" accessibilityLabel="正在下载 cloudflared" class="w-full"/>
                </If>
                <If when={!binaryInstalling() && !!tunnelInstallError()}>
                  <Text testID="cloudflared-install-error" accessibilityLiveRegion="polite" class="text-destructive" style={typeScale.caption}>
                    {tunnelInstallError()}
                  </Text>
                </If>
              </View>
            </If>

            <Collapsible open={showConfig()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
              <View class="pt-3 mt-3 border-t border-border/60 gap-3">
                <View class="gap-2">
                  <Text class="text-foreground" style={dialogStyles.label}>PC 名称</Text>
                  <AppInput accessibilityLabel="PC 名称" value={name()} onChange={e=>{configTouched=true;name.set(e.value);}}/>
                </View>
                <View class="gap-2">
                  <Text class="text-foreground" style={dialogStyles.label}>Cloudflare Tunnel 域名（可选）</Text>
                  <AppInput autoCorrect={false} spellCheck={false} accessibilityLabel="Cloudflare Tunnel 域名" placeholder="例如 pc.example.com"
                    value={domain()} onChange={e=>{configTouched=true;domain.set(e.value);}}/>
                </View>
                <View class="gap-2">
                  <Text class="text-foreground" style={dialogStyles.label}>Tunnel Token</Text>
                  <AppInput masked autoCorrect={false} spellCheck={false} accessibilityLabel="Tunnel Token"
                    placeholder={hasTunnelToken()?'留空沿用已保存的 Token':'配置域名时必填，来自 Cloudflare Zero Trust'}
                    value={token()} onChange={e=>{configTouched=true;token.set(e.value);}}/>
                </View>
                <View style={dialogStyles.actions}>
                  <Action variant={data().pending?'secondary':'primary'} centered disabled={busy()}
                    busy={operation()==='enable' || operation()==='reconnect'}
                    busyLabel={operation()==='reconnect'?'保存中':'开启中'}
                    label={data().enabled?'保存并重连':'开启远程访问'}
                    onPress={()=>void configure(true)}/>
                </View>
              </View>
            }/>
          </View>
        </View>

        <View class="gap-2">
          <View class="px-1">
            <Text role="header" accessibilityLevel={3} class={titleClass}>配对与授权</Text>
          </View>
          <View class={`${sectionClass} ${layoutSpace.cardGap}`}>
            <View class="flex-row flex-wrap items-center justify-between gap-3">
              <View class="flex-1 gap-1" style={{minWidth:180}}>
                <Text class={captionClass} style={dialogStyles.description}>
                  {data().pending?'核对两端 6 位校验码后确认授权。'
                    :!canInvite()?'开启远程访问且网络就绪后可生成邀请。'
                    :data().invite?(inviteHasMobileQr()?'手机扫码，其他 PC 粘贴下方配对口令。':'其他 PC 粘贴下方配对口令；同局域网手机可直接发起配对。')
                    :tunnelOnline()?'生成一次性邀请，用于配对手机或其他 PC。'
                    :'同局域网手机可在「附近的 PC」申请配对；跨机 PC 可生成配对口令。'}
                </Text>
              </View>
              <If when={!data().invite && !data().pending}>
                <Action variant={canInvite() && !showConfig()?'primary':'secondary'} centered
                  disabled={busy() || !canInvite()}
                  busy={operation()==='remotePair'} busyLabel="生成中"
                  label={tunnelOnline()?'生成配对邀请':'生成 PC 配对口令'} onPress={()=>void command('remotePair')}/>
              </If>
            </View>

            <Each of={data().pending?[data().pending!]:[]} key={request=>request.transcript}>{pending=>{
              const mode=()=>pendingDeviceMode(pending());
              return <View testID="pairing-approval-card" class={pairingClass}>
                <View class="gap-1">
                  <View class="flex-row items-center gap-2">
                    <View style={{flexShrink:0}}><StatusDot tone="warning" activity="waiting" intensity="strong"/></View>
                    <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {'待授权 - '+pending().deviceName}
                    </Text>
                    <View class="px-2 py-1 rounded-md bg-card border border-border/70" style={{flexShrink:0}}>
                      <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>
                        {mode()==='mobile'?'本人手机':'自有 PC'}
                      </Text>
                    </View>
                  </View>
                  <Text class={captionClass} style={dialogStyles.description}>
                    {mode()==='mobile'
                      ? '核对两端的 6 位校验码。授权后手机可远程操作本机全部仓库。'
                      : '核对两端的 6 位校验码。授权后两台自有 PC 互信，可跨机操作与迁移会话。'}
                  </Text>
                </View>
                <View class="rounded-md bg-card border border-border px-4 py-3 items-center">
                  <Text accessibilityLabel={'校验码 '+pending().code.split('').join(' ')}
                    class={`${typeClass.display} text-foreground`}
                    style={{...codeFont,...tabular,letterSpacing:5,numberOfLines:1}}>
                    {formatSas(pending().code)}
                  </Text>
                </View>

                <View style={dialogStyles.actions}>
                  <Action variant="primary" centered disabled={busy()}
                    busy={operation()===('remoteApprove'+pending().transcript)} busyLabel="正在授权"
                    label="确认一致并授权"
                    onPress={()=>void approvePending(pending())}/>
                  <Action variant="secondary" centered disabled={busy()}
                    busy={operation()===('remoteReject'+pending().transcript)} busyLabel="正在拒绝"
                    label="拒绝配对"
                    onPress={()=>void command('remoteReject',{transcript:pending().transcript},pending().transcript,'已拒绝配对')}/>
                </View>
              </View>;
            }}</Each>

            <If when={data().invite}>{invite=><View class="flex-row flex-wrap items-start gap-3">
              <If when={inviteHasMobileQr()}>
                {/* QR quiet zone requires high-contrast white backing across light and dark themes. */}
                <View class="p-3" style={{backgroundColor:color.qrSurface,borderRadius:radius.sheet,boxShadow:softShadow(),flexShrink:0}}>
                  <Image accessibilityLabel="手机配对二维码" src={invite().qr} style={{width:184,height:184,objectFit:'contain'}}/>
                </View>
              </If>
              <View class="flex-1 gap-3" style={{minWidth:inviteHasMobileQr()?220:0}}>
                <If when={invite().shortCode}>{code=><View class={`rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.rowPad} gap-2`}>
                  <Text class="text-foreground" style={dialogStyles.label}>配对短码</Text>
                  <View class="flex-row flex-wrap items-center justify-between gap-2">
                    <Text class={`${typeClass.display} text-foreground`}
                      style={{...codeFont,...tabular,letterSpacing:3,numberOfLines:1}}>
                      {code()}
                    </Text>
                    <Action variant="chip" size="sm" centered leadingIcon="copy" label="复制短码"
                      onPress={()=>void copyText(code(),'短码 '+code())}/>
                  </View>
                </View>}</If>
                <If when={inviteToken()}>
                  {tok=><View class={`rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.rowPad} gap-2`}>
                    <Text class="text-foreground" style={dialogStyles.label}>PC 配对口令</Text>
                    <View class="flex-row items-center justify-between gap-2">
                      <Text class={`flex-1 ${typeClass.caption} text-foreground`} style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {tok()}
                      </Text>
                      <View class="shrink-0">
                        <Action variant="chip" size="sm" centered leadingIcon="copy" label="复制口令"
                          onPress={()=>void copyText(tok(),'配对口令')}/>
                      </View>
                    </View>
                  </View>}
                </If>
                <Text class={captionClass} style={dialogStyles.description}>
                  一次性有效，5 分钟后过期。
                </Text>
                <View style={dialogStyles.actions}>
                  <Action variant="ghost" size="sm" centered disabled={busy()}
                    busy={operation()==='remoteCancel'} busyLabel="正在取消"
                    label="取消邀请" onPress={()=>void command('remoteCancel',{},'','已取消邀请')}/>
                </View>
              </View>
            </View>}</If>
          </View>
        </View>

        <View class="gap-2">
          <View class="px-1">
            <Text role="header" accessibilityLevel={3} class={titleClass}>多机联动</Text>
          </View>
          <View testID="multi-pc-panel" class={`${sectionClass} ${layoutSpace.cardGap}`}>
            <View testID="lan-discovery-list" class="gap-2">
              <View class="gap-1">
                <Text role="header" accessibilityLevel={4} class={headingClass}>局域网内的 PC</Text>
                <If when={!(lanReady() && lanPeers().length>0)}>
                  <Text class={captionClass} style={dialogStyles.description}>
                    {!data().enabled?'开启远程访问后自动发现同局域网 PC。'
                      :!lanReady() || data().lanDiscovery===false?'当前无法发现局域网 PC，可在下方高级设置中粘贴配对口令。'
                      :'未发现待配对的局域网 PC，跨网可在下方高级设置中粘贴口令。'}
                  </Text>
                </If>
              </View>
              <If when={lanReady() && lanPeers().length>0}>
                <View class="gap-2">
                  <Each of={lanPeers()} key={item=>item.pcId}>
                    {lan=><View class={rowClass}>
                      <View class="flex-1 gap-1" style={{minWidth:140}}>
                        <Text class="text-foreground" style={{...dialogStyles.label,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {lan().name}
                        </Text>
                        <Text class={captionClass} style={{...dialogStyles.description,...codeFont,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {lan().endpoint+(lan().pkFingerprint?' - '+lan().pkFingerprint:'')}
                        </Text>
                      </View>
                      <Action variant="secondary" size="sm" centered disabled={busy()}
                        busy={operation()==='lanPair:'+lan().pcId} busyLabel="正在配对"
                        label="申请配对" onPress={()=>void pairLanPeer(lan())}/>
                    </View>}
                  </Each>
                </View>
              </If>
            </View>

            <If when={peers().length>0}>
              <View testID="paired-peers-list" class="gap-2 border-t border-border/60 pt-3">
                <Text role="header" accessibilityLevel={4} class={headingClass}>已配对 PC</Text>
                <Each of={peers()} key={item=>item.pcId}>
                  {peer=>{
                    const meta=()=>peerLinkMeta(peer());
                    const jobs=()=>peer().activeJobs??0;
                    const expanded=()=>!!expandedPeers()[peer().pcId];
                    const nameDraft=()=>peerNameDrafts()[peer().pcId]??peer().name;
                    const overrides=()=>peer().repoOverrides??[];
                    const selectedLocal=()=>{
                      const repos=localRepos();
                      const picked=mapLocalDrafts()[peer().pcId];
                      if(picked && repos.includes(picked))return picked;
                      return repos[0]??'';
                    };
                    const remoteDraft=()=>mapRemoteDrafts()[peer().pcId]??'';
                    const nameUnchanged=()=>!nameDraft().trim() || nameDraft().trim()===peer().name;

                    return <View testID={'peer-row-'+peer().pcId} class={`rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.rowPad} gap-2`}>
                      <View class="flex-row flex-wrap items-center justify-between gap-2">
                        <View class="flex-row flex-wrap items-center gap-2 flex-1" style={{minWidth:140}}>
                          <View style={{flexShrink:0}}><StatusDot tone={meta().dotTone}/></View>
                          <Text class="text-foreground" style={{...dialogStyles.label,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                            {peer().name}
                          </Text>
                          <View class={`px-2 py-1 rounded-md border ${meta().badgeClass}`} style={{flexShrink:0}}>
                            <Text class={`${typeClass.micro} font-medium ${meta().textClass}`}>
                              {meta().label}
                            </Text>
                          </View>
                          <If when={jobs()>0}>
                            <View class="px-2 py-1 rounded-md border border-primary/30 bg-primary/10" style={{flexShrink:0}}>
                              <Text class={`${typeClass.micro} font-medium text-primary`} style={tabular}>
                                {jobs()+' 个活跃任务'}
                              </Text>
                            </View>
                          </If>
                        </View>
                        <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
                          <View testID={'peer-manage-toggle-'+peer().pcId}>
                            <Action variant="ghost" size="sm" centered
                              expanded={expanded()}
                              label={expanded()?'收起':'管理'}
                              trailingIcon={expanded()?'chevronUp':'chevronDown'}
                              onPress={()=>togglePeerManage(peer())}/>
                          </View>
                          <View testID={'peer-remove-'+peer().pcId}>
                            <Action variant="danger-chip" size="sm" centered
                              disabled={busy() || confirming()}
                              busy={operation()==='removePeer:'+peer().pcId} busyLabel="移除中"
                              label="移除" onPress={()=>void removePeer(peer())}/>
                          </View>
                        </View>
                      </View>

                      <Collapsible open={expanded()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                        <View testID={'peer-manage-panel-'+peer().pcId} class="border-t border-border/60 pt-3 gap-3">
                          <View class="gap-2">
                            <Text class="text-foreground" style={dialogStyles.label}>显示名称</Text>
                            <View class="flex-row flex-wrap items-center gap-2">
                              <AppInput class="flex-1" style={{minWidth:160}} accessibilityLabel={'修改 '+peer().name+' 显示名称'}
                                value={nameDraft()}
                                submitBehavior="submit" onSubmit={()=>{if(!nameUnchanged())void savePeerName(peer());}}
                                onChange={e=>peerNameDrafts.set({...peerNameDrafts(),[peer().pcId]:e.value})}/>
                              <Action variant="secondary" centered
                                disabled={busy() || nameUnchanged()}
                                busy={operation()==='renamePeer:'+peer().pcId} busyLabel="保存中"
                                label="保存名称" onPress={()=>void savePeerName(peer())}/>
                            </View>
                          </View>

                          <View class="gap-2">
                            <View class="gap-1">
                              <Text class="text-foreground" style={dialogStyles.label}>仓库路径映射</Text>
                              <Text class={captionClass} style={dialogStyles.description}>
                                为跨机操作指定本机仓库对应的远端路径。
                              </Text>
                            </View>

                            <If when={overrides().length>0} else={
                              <View class="rounded-md bg-card border border-border/70">
                                <EmptyState
                                  testID={'peer-repo-mappings-empty-'+peer().pcId}
                                  compact
                                  align="start"
                                  icon="folder"
                                  title="暂无手动路径映射"
                                  description="默认按仓库自动匹配；远端目录不同时可在下方添加映射。"/>
                              </View>
                            }>
                              <View class="gap-2">
                                <Each of={overrides()} key={item=>item.localRoot}>
                                  {mapping=><View class={`flex-row items-center justify-between gap-2 rounded-md bg-card border border-border/70 ${layoutSpace.rowPad}`}>
                                    <View class="flex-1 gap-1" style={{minWidth:0}}>
                                      <Text class={`${typeClass.caption} text-foreground`}
                                        style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                                        {mapping().localRoot}
                                      </Text>
                                      <Text class={captionClass}
                                        style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                                        {'-> '+mapping().remoteRoot}
                                      </Text>
                                    </View>
                                    <View class="shrink-0">
                                      <Action variant="danger-text" size="sm" centered
                                        disabled={busy()}
                                        busy={operation()==='unmapRepo:'+peer().pcId+':'+mapping().localRoot}
                                        busyLabel="删除中"
                                        label="删除"
                                        onPress={()=>void saveRepoMapping(peer().pcId,mapping().localRoot,'')}/>
                                    </View>
                                  </View>}
                                </Each>
                              </View>
                            </If>

                            <If when={localRepos().length>0} else={
                              <Text class={captionClass} style={dialogStyles.description}>
                                先在侧栏添加本机仓库后再配置映射。
                              </Text>
                            }>
                              <View class={`gap-2 rounded-md bg-card border border-border/70 ${layoutSpace.rowPad}`}>
                                <AppSelect compact accessibilityLabel="选择本机仓库"
                                  placeholder="选择本机仓库"
                                  items={localRepos().map(repo=>({value:repo,title:repo}))}
                                  value={selectedLocal()}
                                  minWidth={220}
                                  onChange={e=>mapLocalDrafts.set({...mapLocalDrafts(),[peer().pcId]:e.value??''})}/>
                                <View class="flex-row flex-wrap items-center gap-2">
                                  <AppInput autoCorrect={false} spellCheck={false} class="flex-1" style={{minWidth:160}}
                                    accessibilityLabel="远端仓库路径"
                                    placeholder="远端 PC 仓库路径（例如 D:\projects\my-app）"
                                    value={remoteDraft()}
                                    submitBehavior="submit"
                                    onSubmit={()=>{if(selectedLocal() && remoteDraft().trim())void saveRepoMapping(peer().pcId,selectedLocal(),remoteDraft());}}
                                    onChange={e=>mapRemoteDrafts.set({...mapRemoteDrafts(),[peer().pcId]:e.value})}/>
                                  <Action variant="secondary" centered
                                    disabled={busy() || !selectedLocal() || !remoteDraft().trim()}
                                    busy={operation()==='mapRepo:'+peer().pcId+':'+selectedLocal()}
                                    busyLabel="保存中"
                                    label="保存映射"
                                    onPress={()=>void saveRepoMapping(peer().pcId,selectedLocal(),remoteDraft())}/>
                                </View>
                              </View>
                            </If>
                          </View>
                        </View>
                      }/>
                    </View>;
                  }}
                </Each>
              </View>
            </If>
          </View>
        </View>

        <View class="gap-2">
          <View class="flex-row items-center justify-between gap-2 px-1">
            <Text role="header" accessibilityLevel={3} class={titleClass}>已授权设备</Text>
            <If when={data().devices.length>0}>
              <Text class={captionClass} style={{...dialogStyles.description,...tabular}}>
                {data().onlineDevices.length+' / '+data().devices.length+' 在线'}
              </Text>
            </If>
          </View>
          <View class={data().devices.length?`${sectionClass} ${layoutSpace.inlineGap}`:'rounded-[10px] border border-border bg-card'}>
            <If when={data().devices.length>0} else={
              <EmptyState compact align="start" icon="remote"
                title="尚未授权任何设备"
                description="配对手机或其他 PC 后，已授权设备会在这里显示。"/>
            }>
              <Each of={data().devices} key={device=>device.id}>{device=>{
                const online=()=>data().onlineDevices.includes(device().id);
                const roleTag=()=>deviceKindLabel(device().kind);
                return <View class={rowClass}>
                  <View class="flex-row items-center gap-2 flex-1" style={{minWidth:160}}>
                    <View style={{flexShrink:0}}><StatusDot tone={online()?'success':'muted'}/></View>
                    <View class="flex-1 gap-1" style={{minWidth:0}}>
                      <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
                        <Text class="text-foreground" style={{...dialogStyles.label,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {device().name}
                        </Text>
                        <If when={!!roleTag()}>
                          <View class="px-2 py-1 rounded-md bg-card border border-border/70" style={{flexShrink:0}}>
                            <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>{roleTag()}</Text>
                          </View>
                        </If>
                        <Text class={captionClass} style={{flexShrink:0}}>
                          {online()?'在线':'离线'}
                        </Text>
                      </View>
                      <Text class={captionClass} style={{...dialogStyles.description,...codeFont,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {device().id}
                      </Text>
                    </View>
                  </View>
                  <Action variant="danger-chip" size="sm" centered disabled={busy() || confirming()}
                    busy={operation()===('remoteRevoke'+device().id)} busyLabel="正在吊销"
                    label="吊销授权" onPress={()=>void revokeDevice(device())}/>
                </View>;
              }}</Each>
            </If>
          </View>
        </View>

        <View class="gap-2">
          <View class="px-1">
            <Text role="header" accessibilityLevel={3} class={titleClass}>高级设置</Text>
          </View>
          <View class={sectionClass}>
            <Button testID="remote-advanced-toggle"
              accessibilityLabel="高级网络与后台运行"
              expanded={showAdvanced()}
              disabled={outboundPending()!==null}
              onPress={()=>{if(!outboundPending())advancedOpen.set(!advancedOpen());}}
              class={'w-full flex-row items-center justify-between gap-3 rounded-lg bg-transparent hover:bg-muted/55 active:bg-accent/65 disabled:opacity-90 '+focusRingClass}
              activeStyle={outboundPending()?undefined:pressScale()}
              style={{minHeight:36,...pressTransition()}}>
              <View class="flex-1 gap-1" style={{minWidth:0}}>
                <Text class={headingClass}>高级网络与后台运行</Text>
                <Text class={captionClass} style={{...dialogStyles.description,numberOfLines:1,textOverflow:'ellipsis'}}>
                  手动口令连接、直连与隧道端口、虚拟内网直连及后台运行
                </Text>
              </View>
              <View style={{
                flexShrink:0,
                transform:[{rotate:showAdvanced()?'180deg':'0deg'}],
                transitionProperty:'transform',
                transitionDuration:reduceMotion()?0:motion.reveal,
                transitionTimingFunction:easeOutCurve
              }}>
                <Glyph name="chevronDown" size={14} tone="muted"/>
              </View>
            </Button>

            <Collapsible open={showAdvanced()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
              <View class="pt-3 mt-3 border-t border-border/60 gap-3">
                <If when={outboundPending()} else={
                  <View class={`rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.cardPadDesktop} gap-2`}>
                    <Text class="text-foreground" style={dialogStyles.label}>粘贴其他 PC 的配对口令</Text>
                    <View class="flex-row flex-wrap items-center gap-2">
                      <AppInput autoCorrect={false} spellCheck={false} class="flex-1" style={{minWidth:180}} accessibilityLabel="配对口令"
                        placeholder="avaloon1:pc.example.com#076147 或 avaloon://pair?..."
                        submitBehavior="submit" onSubmit={()=>void connectByToken()}
                        value={pairInput()} onChange={e=>pairInput.set(e.value)}/>
                      <Action variant="primary" centered
                        disabled={busy() || !pairInput().trim()}
                        busy={operation()==='connectPair'} busyLabel="正在连接"
                        label="连接" onPress={()=>void connectByToken()}/>
                    </View>
                  </View>
                }>
                  {out=><View testID="outbound-sas-card" class={pairingClass}>
                    <View class="flex-row items-center justify-between gap-2">
                      <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
                        <StatusDot tone="warning" activity="waiting" intensity="strong"/>
                        <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {'等待确认 - '+out().peerName}
                        </Text>
                      </View>
                      <View class="shrink-0">
                        <Action variant="ghost" size="sm" centered disabled={busy()} busy={operation()==='cancelOutbound'}
                          busyLabel="正在取消" label="取消配对" onPress={()=>void cancelOutbound()}/>
                      </View>
                    </View>
                    <View class="rounded-md bg-card border border-border px-4 py-3 items-center">
                      <Text accessibilityLabel={'配对校验码 '+out().code.split('').join(' ')}
                        class={`${typeClass.display} text-foreground`}
                        style={{...codeFont,...tabular,letterSpacing:5}}>
                        {formatSas(out().code)}
                      </Text>
                    </View>
                    <Text class={captionClass} style={dialogStyles.description}>在目标 PC 的远程设置中核对 6 位校验码。一致后再授权。</Text>
                  </View>}
                </If>

                <View class={`rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.cardPadDesktop} gap-3`}>
                  <View class="gap-2">
                    <Text class="text-foreground" style={dialogStyles.label}>局域网直连端口</Text>
                    <View class="flex-row flex-wrap items-center gap-2">
                      <AppInput testID="direct-port-input" autoCorrect={false} spellCheck={false}
                        style={{width:112,fontFamily:codeFont.fontFamily,...tabular}}
                        accessibilityLabel="局域网直连端口"
                        placeholder={String(DEFAULT_DIRECT_PORT)}
                        value={directPortInput()}
                        onChange={e=>{configTouched=true;directPortInput.set(e.value);}}/>
                      <Text class={`flex-1 ${captionClass}`} style={{...dialogStyles.description,minWidth:180}}>
                        默认 41821，填 0 自动分配，冲突时自动回退。
                      </Text>
                    </View>
                  </View>

                  <View testID="allow-cgnat-direct-switch" class="border-t border-border/60 pt-2">
                    <AppSwitch
                      disabled={busy()}
                      checked={allowCgnatDirect()}
                      accessibilityLabel="允许虚拟内网直连"
                      onChange={e=>{configTouched=true;allowCgnatDirect.set(e.checked);}}>
                      <View class="flex-1 gap-1" style={{minWidth:0}}>
                        <Text class="text-foreground" style={dialogStyles.label}>允许虚拟内网直连</Text>
                        <Text class={captionClass} style={dialogStyles.description}>
                          支持 Tailscale、ZeroTier 等虚拟内网地址（100.64.0.0/10）；关闭则仅走局域网或隧道。
                        </Text>
                      </View>
                    </AppSwitch>
                  </View>

                  <View class="gap-2 border-t border-border/60 pt-2">
                    <Text class="text-foreground" style={dialogStyles.label}>本机回环端口</Text>
                    <View class="flex-row flex-wrap items-center gap-2">
                      <AppInput autoCorrect={false} spellCheck={false} style={{width:112,fontFamily:codeFont.fontFamily,...tabular}} accessibilityLabel="本机回环端口"
                        placeholder={String(DEFAULT_TUNNEL_PORT)}
                        value={portInput()} onChange={e=>{
                          configTouched=true;
                          portInput.set(e.value);
                        }}/>
                      <View testID="tunnel-origin-hint" class={`flex-1 flex-row flex-wrap items-center justify-between gap-2 rounded-md bg-card border border-border/70 ${layoutSpace.rowPad}`}
                        style={{minWidth:180}}>
                        <View class="flex-1 gap-1" style={{minWidth:120}}>
                          <Text class={captionClass}>Cloudflare Public Hostname 回源地址</Text>
                          <Text class="text-foreground" style={{...typeScale.caption,...codeFont,numberOfLines:1,textOverflow:'ellipsis'}}>
                            {liveOriginUrl()}
                          </Text>
                        </View>
                        <Action variant="chip" size="sm" centered leadingIcon="copy" label="复制回源地址"
                          onPress={()=>void copyText(liveOriginUrl(),'回源地址')}/>
                      </View>
                    </View>
                  </View>
                  <View class="gap-2">
                    <Text class="text-foreground" style={dialogStyles.label}>自定义 cloudflared 路径（可选）</Text>
                    <AppInput autoCorrect={false} spellCheck={false} accessibilityLabel="自定义 cloudflared 路径"
                      placeholder="留空自动使用托管版本或系统 PATH"
                      value={customPath()} onChange={e=>{configTouched=true;customPath.set(e.value);}}/>
                  </View>
                  <If when={data().enabled && !showConfig()}>
                    <View style={dialogStyles.actions}>
                      <Action variant="secondary" size="sm" centered disabled={busy()}
                        busy={operation()==='reconnect'} busyLabel="保存中"
                        label="应用网络配置"
                        onPress={()=>void configure(true)}/>
                    </View>
                  </If>
                </View>

                <View class={`rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.cardPadDesktop} gap-2`}>
                  <View class="gap-1">
                    <Text class="text-foreground" style={dialogStyles.label}>后台运行</Text>
                    <Text class={captionClass} style={dialogStyles.description}>关闭窗口后留在系统托盘，可从托盘重新打开或退出。</Text>
                  </View>
                  <If when={showReadingLogin()}>
                    <View class="flex-row items-center justify-between gap-2 pt-1">
                      <Text accessibilityLiveRegion="polite" class={captionClass} style={dialogStyles.description}>{loginLabel}</Text>
                      <Spinner size={12} tone="muted"/>
                    </View>
                  </If>
                  <If when={login()!==null}>
                    <View class="flex-row items-center justify-between gap-2 pt-1">
                      <View class="flex-1" style={{minWidth:0}}>
                        <AppSwitch disabled={busy()} checked={!!login()} accessibilityLabel={loginLabel}
                          onChange={e=>void toggleLogin(e.checked)}>
                          <View class="flex-1 gap-1" style={{minWidth:0}}>
                            <Text class="text-foreground" style={dialogStyles.label}>{loginLabel}</Text>
                            <Text class={captionClass} style={dialogStyles.description}>在后台运行，等待远程连接</Text>
                          </View>
                        </AppSwitch>
                      </View>
                      <If when={showSavingLogin()}>
                        <View accessibilityLiveRegion="polite" class="flex-row items-center gap-1 shrink-0">
                          <Spinner size={12} tone="muted"/>
                          <Text class={captionClass}>保存中</Text>
                        </View>
                      </If>
                    </View>
                  </If>
                  <If when={platform.os==='windows'}>
                    <View class="flex-row items-center justify-between gap-2 border-t border-border/60 pt-2">
                      <View class="flex-1" style={{minWidth:0}}>
                        <AppSwitch disabled={busy()} checked={data().preventSleep} accessibilityLabel="防自动睡眠"
                          onChange={e=>void togglePreventSleep(e.checked)}>
                          <View class="flex-1 gap-1" style={{minWidth:0}}>
                            <Text class="text-foreground" style={dialogStyles.label}>防自动睡眠</Text>
                            <Text class={captionClass} style={dialogStyles.description}>远程访问开启时不自动睡眠，仍可息屏</Text>
                          </View>
                        </AppSwitch>
                      </View>
                      <If when={showSavingPreventSleep()}>
                        <View accessibilityLiveRegion="polite" class="flex-row items-center gap-1 shrink-0">
                          <Spinner size={12} tone="muted"/>
                          <Text class={captionClass}>保存中</Text>
                        </View>
                      </If>
                    </View>
                  </If>
                </View>
              </View>
            }/>
          </View>
        </View>
      </>;
    }}</If>
  </View>;
}
