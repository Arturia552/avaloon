import {batch,cleanup,Clipboard,computed,effect,Image,platform,reduceMotion,signal,Text,untracked,View} from 'nsh';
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
  pending:{deviceId?:string;deviceName:string;code:string;transcript:string;deviceKind?:string;isPc?:boolean}|null;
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
  textClass:string;
}{
  if(peer.revoked){
    return {
      label:'授权已吊销',
      dotTone:'danger',
      textClass:'text-destructive'
    };
  }
  if(!peer.online || peer.linkMode==='offline'){
    return {
      label:'离线只读',
      dotTone:'muted',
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
    textClass:'text-muted-foreground'
  };
}

type ConnectPairResponse=Partial<OutboundPendingState> & {status?:'pending'};

type RemotePanelProps={onStateChange?:(state:{saving:boolean;dirty:boolean})=>void};

function networkConfig(status?:RemoteStatus){
  return {
    pcName:status?.pcName?.trim()??'',
    tunnelDomain:status?.tunnelDomain?.trim()??'',
    tunnelToken:'',
    tunnelPort:String(status?.tunnelPort??DEFAULT_TUNNEL_PORT),
    directPort:String(status?.directPort??DEFAULT_DIRECT_PORT),
    allowCgnatDirect:status?.allowCgnatDirect??true,
    cloudflaredPath:status?.cloudflaredPath?.trim()??''
  };
}

export function RemotePanel(p:RemotePanelProps={}){
  return createRemotePanel(p)();
}

export function createRemotePanel(p:RemotePanelProps={}){
  const status=signal<RemoteStatus|null>(null),loadError=signal(''),refreshing=signal(false);
  const operations=signal<Record<string,{key:string;deviceId?:string}>>({});
  const errors=signal<Record<string,string>>({});
  const confirming=signal('');
  const operation=(scope:string)=>operations()[scope]?.key;
  const busy=(scope:string)=>!!operation(scope);
  const networkScopes=['install','inbound','outbound','preventSleep'];
  const writing=()=>Object.keys(operations()).some(scope=>scope!=='login');
  function locked(scope:string,deviceId?:string){
    if(busy(scope))return true;
    if(scope==='config' && networkScopes.some(busy))return true;
    if(networkScopes.includes(scope) && busy('config'))return true;
    if(!deviceId)return false;
    if(confirming()===deviceId)return true;
    const edits=['name:'+deviceId,'mapping:'+deviceId];
    return Object.entries(operations()).some(([other,op])=>
      op.deviceId===deviceId && !(edits.includes(scope) && edits.includes(other)));
  }

  const baseline=signal(networkConfig()),draft=signal(networkConfig());
  const configOpen=signal(false),tunnelOpen=signal(false);
  const showAdvanced=signal(false);
  const login=signal<boolean|null>(null);
  const readingLogin=signal(false);

  const peers=()=>status()?.peers??[];
  const lanPeers=()=>status()?.lanPeers??[];
  const introductions=()=>status()?.introductions??[];
  const outboundPending=()=>status()?.outboundPending??null;
  const pairInput=signal(''),lanTarget=signal('');
  const expandedPeers=signal<Record<string,boolean>>({});
  const peerNameDrafts=signal<Record<string,string>>({});
  const mappings=signal<Record<string,{local:string;remote:string}>>({});

  let closed=false,revision=0,refreshQueued=false;
  const changes=computed(()=>{
    const saved=baseline(),input=draft();
    const fields:Partial<typeof saved>={
      pcName:input.pcName.trim(),tunnelDomain:input.tunnelDomain.trim(),tunnelToken:input.tunnelToken.trim(),
      cloudflaredPath:input.cloudflaredPath.trim(),allowCgnatDirect:input.allowCgnatDirect,
      tunnelPort:input.tunnelPort.trim() || String(DEFAULT_TUNNEL_PORT),
      directPort:input.directPort.trim() || String(DEFAULT_DIRECT_PORT)
    };
    for(const key of Object.keys(saved) as (keyof typeof saved)[]){
      if(fields[key]===saved[key])delete fields[key];
    }
    return fields;
  });
  const tunnelChanged=()=>changes().tunnelDomain!==undefined || changes().tunnelToken!==undefined;
  const advancedChanged=()=>changes().directPort!==undefined || changes().tunnelPort!==undefined ||
    changes().allowCgnatDirect!==undefined || changes().cloudflaredPath!==undefined;
  const changedSections=()=>[
    changes().pcName!==undefined?'PC 名称':'',
    tunnelChanged()?'跨网访问':'',
    advancedChanged()?'高级网络':''
  ].filter(Boolean).join('、');
  const configTouched=()=>Object.keys(changes()).length>0;
  const showSave=()=>{
    const current=status();
    return !!current && (!current.enabled || configTouched() || !current.directEndpoints?.length || current.tunnel?.state==='error');
  };

  function reportState(){
    untracked(()=>p.onStateChange?.({saving:busy('config'),dirty:configTouched()}));
  }

  function syncConfig(next:RemoteStatus){
    const saved=networkConfig(next);
    baseline.set(saved);
    draft.set(saved);
  }

  function editConfig(change:Partial<ReturnType<typeof networkConfig>>){
    if(closed || busy('config'))return;
    const wasDirty=configTouched();
    batch(()=>{
      draft.update(prev=>({...prev,...change}));
      if(errors().config)errors.update(prev=>({...prev,config:''}));
    });
    if(wasDirty!==configTouched())reportState();
  }

  async function refresh(){
    if(closed || writing())return;
    if(refreshing()){
      refreshQueued=true;
      return;
    }
    const current=revision,previousDraft=draft();
    refreshing.set(true);
    if(!status())loadError.set('');
    try{
      const next=await remoteRequest('remoteStatus');
      if(closed || current!==revision)return;
      batch(()=>{
        const previous=status();
        if(!previous)configOpen.set(next.enabled && !next.online && !next.directEndpoints?.length);
        if(previous?.pending?.transcript!==next.pending?.transcript || previous?.invite?.pairToken!==next.invite?.pairToken){
          errors.update(prev=>({...prev,inbound:''}));
        }
        if(previous?.outboundPending?.sessionId!==next.outboundPending?.sessionId){
          errors.update(prev=>({...prev,outbound:''}));
        }
        if(previousDraft===draft() && !configTouched())syncConfig(next);
        loadError.set('');
        status.set(next);
      });
    }catch(e){
      if(!closed && current===revision)loadError.set(formatAccessError(e));
    }finally{
      if(!closed){
        refreshing.set(false);
        if(refreshQueued){
          refreshQueued=false;
          void refresh();
        }
      }
    }
  }

  async function readLogin(){
    if(closed || readingLogin() || busy('login'))return;
    readingLogin.set(true);
    try{
      const current=await Application.launchAtLogin();
      if(!closed){
        login.set(current);
        errors.update(prev=>({...prev,login:''}));
      }
    }catch(e){
      if(!closed)errors.update(prev=>({...prev,login:formatAccessError(e)}));
    }finally{
      if(!closed)readingLogin.set(false);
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
        reportState();
        void refresh();
        void readLogin();
      });
    });
    return ()=>{active=false;};
  });

  async function run(scope:string,key:string,action:()=>Promise<void>,deviceId?:string){
    if(closed || locked(scope,deviceId))return;
    const errorScope=scope==='config' && key==='disable'?'disable':scope;
    // 写入前发出的读取失效，最后一个并发写入结束后再读取完整状态。
    if(scope!=='login')revision++;
    batch(()=>{
      operations.update(prev=>({...prev,[scope]:{key,deviceId}}));
      errors.update(prev=>({...prev,[errorScope]:''}));
    });
    if(scope==='config')reportState();
    try{await action();}
    catch(e){
      if(!closed)errors.update(prev=>({...prev,[errorScope]:formatAccessError(e)}));
    }finally{
      if(!closed){
        operations.update(prev=>{
          const next={...prev};
          delete next[scope];
          return next;
        });
        if(scope==='config')reportState();
        if(scope!=='login')void refresh();
      }
    }
  }

  function patchStatus(fields:Partial<RemoteStatus>){
    status.update(prev=>prev?{...prev,...fields}:prev);
  }

  function configure(enabled:boolean){
    const before=status();
    if(!before || locked('config'))return;
    if(enabled ? !showSave() : !before.enabled)return;
    const savingChanges=enabled && configTouched();
    const body=enabled?{enabled,...changes()}:{enabled};
    return run('config',!enabled?'disable':before.enabled?'reconnect':'enable',async()=>{
      const updated=await remoteRequest('remoteConfigure',body);
      if(closed)return;
      const lanFailed=updated.enabled && !updated.directEndpoints?.length && !updated.tunnelDomain;
      batch(()=>{
        const {devices,peers,introductions,outboundPending}=status()!;
        patchStatus({...updated,devices,peers,introductions,outboundPending});
        errors.update(prev=>({...prev,inbound:'',disable:'',config:''}));
        if(enabled || !configTouched())syncConfig(updated);
        configOpen.set(lanFailed);
      });
      if(lanFailed){
        pushToast(savingChanges?'配置已保存，局域网监听失败':'局域网监听失败，请检查直连端口','warning');
        return;
      }
      const message=!before.enabled?'已开启远程访问':savingChanges?'已保存配置':'已请求重新连接';
      pushToast(enabled?message:'已关闭远程访问',enabled?'success':'default');
    });
  }

  function installCloudflared(){
    if(status()?.tunnel?.binary?.installing)return;
    return run('install','tunnelInstall',async()=>{
      const updated=await desktopRequest<RemoteStatus>('/remote/tunnel/install',{});
      if(closed)return;
      patchStatus({tunnel:updated.tunnel});
      pushToast(updated.tunnel?.binary?.available?'cloudflared 已就绪':'已开始后台下载 cloudflared',
        updated.tunnel?.binary?.available?'success':'default');
    });
  }

  function command(op:'remotePair'|'remoteCancel'|'remoteApprove'|'remoteReject',pending?:RemoteStatus['pending']){
    const current=status();
    if(!current)return;
    const ready=current.directEndpoints?.length || (current.tunnel?.online??current.online);
    if(op==='remotePair' && (!current.enabled || current.invite || current.pending || !ready))return;
    if(op==='remoteCancel' && !current.invite)return;
    if((op==='remoteApprove' || op==='remoteReject') && (!pending || current.pending?.transcript!==pending.transcript))return;
    const mode=pending && pendingDeviceMode(pending);
    const body=pending?{transcript:pending.transcript,...(op==='remoteApprove'?{mode}:{})}:{};
    return run('inbound',op,async()=>{
      const updated=await remoteRequest(op,body);
      if(closed)return;
      const {invite,pairToken,pending:nextPending}=updated;
      const approved=op==='remoteApprove' && updated.devices.find(device=>device.id===pending?.deviceId);
      patchStatus({invite,pairToken,pending:nextPending,...(approved?{
        devices:[...status()!.devices.filter(device=>device.id!==approved.id),approved]
      }:{})});
      if(op==='remoteApprove')pushToast((mode==='mobile'?'已授权 ':'已配对并信任 ')+pending?.deviceName,'success');
      if(op==='remoteReject')pushToast('已拒绝配对','success');
      if(op==='remoteCancel')pushToast('已取消邀请','success');
    },pending?.deviceId);
  }

  async function copyText(value:string,label:string){
    try{
      await Clipboard.writeText(value);
      if(!closed)pushToast('已复制'+label,'success');
    }catch(e){
      if(!closed)pushToast('复制失败：'+formatAccessError(e),'danger');
    }
  }

  function connectByToken(){
    const raw=pairInput();
    if(!raw.trim() || outboundPending())return;
    return run('outbound','connectPair',async()=>{
      lanTarget.set('');
      const res=await desktopRequest<ConnectPairResponse>('/peers/connect-pair',{token:raw.trim()});
      if(closed)return;
      if(pairInput()===raw)pairInput.set('');
      if(res?.code)patchStatus({outboundPending:res as OutboundPendingState});
      pushToast(res?.code?'请在目标 PC 核对 6 位校验码，一致后再授权':'已发送配对请求','success');
    });
  }

  function pairLanPeer(peer:LanDiscoveredPeer){
    if(outboundPending() || !status()?.enabled || !status()?.directEndpoints?.length || !lanPeers().includes(peer))return;
    return run('outbound','lanPair:'+peer.pcId,async()=>{
      lanTarget.set(peer.name);
      const res=await desktopRequest<ConnectPairResponse>('/peers/connect-pair',{
        pcId:peer.pcId,
        pcName:peer.name,
        endpoint:peer.endpoint,
        ...(peer.pkFingerprint?{pkFingerprint:peer.pkFingerprint}:{})
      });
      if(closed)return;
      if(res?.code)patchStatus({outboundPending:res as OutboundPendingState});
      pushToast('已向 '+peer.name+' 申请配对','success');
    },peer.pcId);
  }

  function togglePeerManage(peer:RemotePeerSummary){
    expandedPeers.update(prev=>({...prev,[peer.pcId]:!prev[peer.pcId]}));
  }

  function forgetPeer(id:string){
    patchStatus({peers:peers().filter(peer=>peer.pcId!==id)});
    const expanded={...expandedPeers()},names={...peerNameDrafts()},drafts={...mappings()};
    delete expanded[id];
    delete names[id];
    delete drafts[id];
    expandedPeers.set(expanded);
    peerNameDrafts.set(names);
    mappings.set(drafts);
    errors.update(prev=>({...prev,['peer:'+id]:'',['name:'+id]:'',['mapping:'+id]:''}));
  }

  async function confirmRemoval(id:string,name:string,revoke:boolean){
    const scope=(revoke?'device:':'peer:')+id;
    if(closed || confirming() || locked(scope,id))return false;
    const paired=peers().some(peer=>peer.pcId===id);
    confirming.set(id);
    const action=revoke?'revoke':'remove';
    try{
      const answer=await confirmAlert({
        title:revoke?'吊销 "'+name+'" 的授权？':'移除 "'+name+'"？',
        description:!revoke?'将移除该 PC 的配对记录及仓库路径映射。'
          :paired?'设备将立即断开，配对记录和仓库路径映射将被移除。再次访问需重新配对。'
          :'设备将立即断开。再次访问需重新配对。',
        closeOnEscape:true,
        closeOnBackdropPress:true,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:action,label:revoke?'吊销授权':'移除',role:'destructive'}
        ]
      });
      return !closed && answer?.action===action;
    }catch(e){
      if(!closed)errors.update(prev=>({...prev,[scope]:formatAccessError(e)}));
      return false;
    }finally{
      if(!closed)confirming.set('');
    }
  }

  async function removePeer(peer:RemotePeerSummary){
    const id=peer.pcId;
    if(!await confirmRemoval(id,peer.name,false))return;
    if(!peers().some(item=>item.pcId===id && item.name===peer.name &&
      item.hostPublicKey===peer.hostPublicKey && item.createdAt===peer.createdAt))return;
    await run('peer:'+id,'remove',async()=>{
      await desktopRequest('/peers/configure',{peerId:id,remove:true});
      if(closed)return;
      forgetPeer(id);
      pushToast('已移除 '+peer.name,'success');
    },id);
  }

  function savePeerName(peer:RemotePeerSummary){
    const id=peer.pcId,draft=peerNameDrafts()[id];
    const nextName=draft?.trim();
    if(!nextName || nextName===peer.name || !peers().includes(peer))return;
    return run('name:'+id,'rename',async()=>{
      const result=await desktopRequest<{peers:RemotePeerSummary[]}>('/peers/configure',{peerId:id,name:nextName});
      if(closed)return;
      const saved=result.peers.find(item=>item.pcId===id);
      if(!saved)throw new Error('未找到该 PC，请刷新访问状态。');
      if(saved.name!==nextName)throw new Error('显示名称未更新，请检查名称长度后重试。');
      patchStatus({peers:peers().map(item=>item.pcId===id?{...item,name:saved.name}:item)});
      if(peerNameDrafts()[id]===draft){
        const next={...peerNameDrafts()};
        delete next[id];
        peerNameDrafts.set(next);
      }
      pushToast('已更新显示名称','success');
    },id);
  }

  function saveRepoMapping(peerId:string,localRoot:string,remove=false){
    const draft=mappings()[peerId];
    const remoteRoot=remove?'':draft?.remote.trim();
    const peer=peers().find(item=>item.pcId===peerId);
    if(!peer || !localRoot)return;
    if(remove){
      if(!peer.repoOverrides?.some(item=>item.localRoot===localRoot))return;
    }else if(!remoteRoot || draft.local!==localRoot || !status()?.localRepos?.includes(localRoot))return;
    return run('mapping:'+peerId,remove?'unmap:'+localRoot:'map',async()=>{
      const saved=await desktopRequest<{localRoot:string;remoteRoot:string|null}>('/handoff/map-repo',{
        targetPcId:peerId,localRoot,remoteRoot
      });
      if(closed)return;
      const repoOverrides=(peer.repoOverrides??[]).filter(item=>item.localRoot!==saved.localRoot);
      if(saved.remoteRoot)repoOverrides.push({localRoot:saved.localRoot,remoteRoot:saved.remoteRoot});
      patchStatus({peers:peers().map(item=>item.pcId===peerId?{...item,repoOverrides}:item)});
      if(!remove && mappings()[peerId]===draft){
        mappings.update(prev=>({...prev,[peerId]:{local:localRoot,remote:''}}));
      }
      pushToast(remove?'已删除仓库路径映射':'已保存仓库路径映射','success');
    },peerId);
  }

  function cancelOutbound(){
    const current=outboundPending();
    if(!current)return;
    return run('outbound','cancelOutbound',async()=>{
      lanTarget.set('');
      await desktopRequest('/peers/cancel-outbound',{sessionId:current.sessionId,peerId:current.peerId});
      if(closed)return;
      patchStatus({outboundPending:null});
      pushToast('已取消配对请求');
    },current.peerId);
  }

  function acceptIntroduction(intro:PeerIntroductionItem){
    if(!introductions().includes(intro))return;
    return run('intro:'+intro.peerPc,'accept',async()=>{
      await desktopRequest('/peers/accept-intro',{peerPc:intro.peerPc});
      if(closed)return;
      patchStatus({introductions:introductions().filter(item=>item.peerPc!==intro.peerPc)});
      pushToast('已信任并连接 '+intro.peerName,'success');
    },intro.peerPc);
  }

  async function revokeDevice(device:AuthorizedDeviceItem){
    if(!await confirmRemoval(device.id,device.name,true))return;
    if(!status()?.devices.some(item=>item.id===device.id && item.name===device.name && item.kind===device.kind))return;
    await run('device:'+device.id,'revoke',async()=>{
      await remoteRequest('remoteRevoke',{deviceId:device.id});
      if(closed)return;
      batch(()=>{
        forgetPeer(device.id);
        patchStatus({
          devices:status()!.devices.filter(item=>item.id!==device.id),
          onlineDevices:status()!.onlineDevices.filter(id=>id!==device.id),
          introductions:introductions().filter(item=>item.peerPc!==device.id && item.introducerPc!==device.id)
        });
      });
      pushToast('已吊销 '+device.name+' 的授权','success');
    },device.id);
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
    if(readingLogin() || login()===null || login()===enabled)return;
    return run('login','login',async()=>{
      await setLogin(enabled);
      if(!closed)pushToast(enabled?'已开启登录时启动':'已关闭登录时启动','success');
    });
  }

  function togglePreventSleep(next:boolean){
    if(!status() || status()?.preventSleep===next)return;
    return run('preventSleep','preventSleep',async()=>{
      const updated=await remoteRequest('remoteBackground',{preventSleep:next});
      if(closed)return;
      patchStatus({preventSleep:updated.preventSleep});
      pushToast(next?'已开启防自动睡眠':'已关闭防自动睡眠','success');
    });
  }

  const loginLabel=platform.os==='windows'?'登录时启动到托盘':'登录时启动';
  const showInitialSkeleton=createDelayedReveal(()=>!status() && !loadError());
  const showReadingLogin=createDelayedReveal(()=>readingLogin());
  const showSavingLogin=createDelayedReveal(()=>busy('login'));
  const showSavingPreventSleep=createDelayedReveal(()=>busy('preventSleep'));

  const sectionClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop}`;
  const rowClass='flex-row flex-wrap items-center justify-between gap-2';
  const pairingClass='gap-3 border-t border-border/60 pt-3';

  function Failure(p:{scope:string}){
    return <If when={errors()[p.scope]}>{message=>
      <Text accessibilityLiveRegion="polite" class="text-destructive" style={typeScale.caption}>{message()}</Text>
    }</If>;
  }

  return ()=><View class={layoutSpace.sectionGapDesktop}>
    <If when={status()} else={<If when={loadError()} else={
      <If when={showInitialSkeleton()}>
        <View testID="remote-panel-loading" accessibilityLabel="正在读取远程设置" accessibilityLiveRegion="polite" class={layoutSpace.sectionGapDesktop}>
          <View class="gap-2">
            <View class="flex-row items-center justify-between px-1" style={{minHeight:26}}>
              <SkeletonBlock width={64} height={20}/>
              <SkeletonBlock width={76} height={24}/>
            </View>
            <View class={`${sectionClass} ${layoutSpace.cardGap}`}>
              <View class="flex-row items-center justify-between gap-2">
                <View class="flex-row items-center gap-2">
                  <SkeletonBlock width={7} height={7} radius={4}/>
                  <SkeletonBlock width={132} height={16}/>
                </View>
                <SkeletonBlock width={76} height={24}/>
              </View>
              <SkeletonBlock width="78%" height={16}/>
              <SkeletonBlock width="62%" height={16}/>
            </View>
          </View>
          <View class="gap-2">
            <View class="px-1"><SkeletonBlock width={76} height={20}/></View>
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
          <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.caption} text-destructive`} style={{minWidth:0}}>{'读取远程设置失败。'+message()}</Text>
        </View>
        <View style={dialogStyles.actions}>
          <Action variant="ghost" size="sm" leadingIcon="refresh" label="重试" busy={refreshing()} hint="重新读取远程设置" onPress={()=>void refresh()}/>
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
      const binaryInstalling=()=>tunnelBinary().installing || busy('install');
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
      const showTunnel=()=>tunnelOpen() || hasTunnel();
      const showBinaryStatus=()=>(showConfig() && showTunnel()) || (hasTunnel() && !tunnelBinary().available) || !!errors().install || binaryInstalling() || !!tunnelInstallError() || !!tunnelError();
      const canInvite=()=>data().enabled && (tunnelOnline() || lanReady());
      const saveInAdvanced=()=>showAdvanced() && advancedChanged();
      const summary=()=>{
        const parts=[(data().pcName??'').trim(),savedDomain()].filter(Boolean);
        if(tunnelOnline() && tunnelActiveConnections()>0){
          parts.push(tunnelActiveConnections()+' 条连接');
        }
        return parts.join(' - ');
      };
      const inviteToken=()=>data().invite?.pairToken ?? data().pairToken ?? '';

      function NetworkSave(){
        return <View class="gap-2 pt-3">
          <Failure scope="config"/>
          <View class="flex-row flex-wrap items-center justify-end gap-2">
            <If when={configTouched() || data().enabled}>
              <View class="flex-1 gap-1" style={{minWidth:160}}>
                <If when={configTouched()}>
                  <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-warning`}>{'未保存：'+changedSections()}</Text>
                </If>
                <If when={data().enabled}>
                  <Text class={captionClass}>
                    {data().invite || data().pending?'重连会断开当前连接并取消本机邀请和待授权请求。':'重连会断开当前连接。'}
                  </Text>
                </If>
              </View>
            </If>
            <Action variant={data().pending?'secondary':'primary'} centered disabled={locked('config')}
              busy={operation('config')==='enable' || operation('config')==='reconnect'}
              busyLabel={data().enabled?(configTouched()?'保存中':'重连中'):'开启中'}
              label={data().enabled?(configTouched()?'保存并重连':'重新连接'):(configTouched()?'保存并开启远程访问':'开启远程访问')}
              onPress={()=>void configure(true)}/>
          </View>
        </View>;
      }

      return <>
        <View class="gap-2">
          <View class="flex-row flex-wrap items-center justify-between gap-2 px-1">
            <Text role="header" accessibilityLevel={3} class={headingClass}>访问状态</Text>
            <Action variant="ghost" size="sm" centered leadingIcon="refresh"
              label={loadError()?'重试刷新':'刷新状态'} busy={refreshing()} busyLabel="刷新中"
              disabled={writing()} onPress={()=>void refresh()}/>
          </View>
          <View class={sectionClass}>
            <If when={loadError()}>{message=>
              <Text accessibilityLiveRegion="polite" class="text-destructive pb-2" style={typeScale.caption}>
                {'刷新失败，已保留上次的状态。'+message()}
              </Text>
            }</If>
            <View class="flex-row flex-wrap items-center justify-between gap-3">
              <View selectable class="flex-1 gap-1" style={{minWidth:180}}>
                <View class="flex-row flex-wrap items-center gap-3">
                  <View class="flex-row items-center gap-2">
                    <StatusDot tone={lanReady()?'success':data().enabled?'danger':'muted'}/>
                    <Text class="text-foreground" style={dialogStyles.label}>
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
                  <Text class={captionClass} style={tabular}>{summary()}</Text>
                </If>
                <If when={!data().enabled}>
                  <Text class={captionClass}>局域网可直接访问，跨网需配置 Cloudflare Tunnel。</Text>
                </If>
              </View>
              <If when={data().enabled}>
                <View class="flex-row flex-wrap items-center gap-2">
                  <Action variant="ghost" size="sm" centered
                    expanded={showConfig()}
                    label={configOpen()?'收起配置':'编辑配置'}
                    trailingIcon={configOpen()?'chevronUp':'chevronDown'}
                    disabled={busy('config')} onPress={()=>configOpen.set(!configOpen())}/>
                  <Action variant="danger-chip" size="sm" centered disabled={locked('config')}
                    busy={operation('config')==='disable'} busyLabel="正在关闭"
                    label="关闭远程访问" onPress={()=>void configure(false)}/>
                </View>
              </If>
            </View>

            <Failure scope="disable"/>
            <If when={data().enabled && !lanReady()}>
              <Text class="text-destructive pt-2" style={typeScale.caption}>请检查高级设置中的直连端口后重连。</Text>
            </If>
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
              <View testID="cloudflared-status-card" class="mt-3 border-t border-border/60 pt-3 gap-2">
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
                        <View class="shrink-0">
                          <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>
                            {binarySourceLabel(tunnelBinary().source)}
                          </Text>
                        </View>
                      </If>
                    </View>
                    <If when={!binaryInstalling() && tunnelBinary().available?tunnelBinary().path:null}>{path=>
                      <Text class={captionClass}
                        style={codeFont}>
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
                      disabled={locked('install') || binaryInstalling()}
                      label={binaryInstalling()?'下载中':tunnelInstallError()?'重试下载':'下载 cloudflared'}
                      onPress={()=>void installCloudflared()}/>
                  </If>
                </View>
                <Failure scope="install"/>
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
                  <AppInput accessibilityLabel="PC 名称" readonly={busy('config')} value={draft().pcName} onChange={e=>editConfig({pcName:e.value})}/>
                </View>
                <If when={!hasTunnel()}>
                  <View class="items-start">
                    <Action variant="ghost" size="sm" expanded={showTunnel()} disabled={busy('config')}
                      label={tunnelChanged() && !showTunnel()?'跨网访问未保存':'配置跨网访问'} trailingIcon={showTunnel()?'chevronUp':'chevronDown'}
                      onPress={()=>tunnelOpen.set(!tunnelOpen())}/>
                  </View>
                </If>
                <Collapsible open={showTunnel()} content={
                  <View class={layoutSpace.cardGap}>
                    <View class="gap-2">
                      <Text class="text-foreground" style={dialogStyles.label}>Cloudflare Tunnel 域名（可选）</Text>
                      <AppInput autoCorrect={false} spellCheck={false} accessibilityLabel="Cloudflare Tunnel 域名" placeholder="例如 pc.example.com"
                        readonly={busy('config')} value={draft().tunnelDomain} onChange={e=>editConfig({tunnelDomain:e.value})}/>
                    </View>
                    <View class="gap-2">
                      <Text class="text-foreground" style={dialogStyles.label}>Tunnel Token</Text>
                      <AppInput masked autoCorrect={false} spellCheck={false} accessibilityLabel="Tunnel Token"
                        placeholder={hasTunnelToken()?'留空沿用已保存的 Token':'配置域名时必填，来自 Cloudflare Zero Trust'}
                        readonly={busy('config')} value={draft().tunnelToken} onChange={e=>editConfig({tunnelToken:e.value})}/>
                    </View>
                  </View>
                }/>
              </View>
            }/>
            <If when={saveInAdvanced()} else={
              <If when={showSave()} else={<Failure scope="config"/>}><NetworkSave/></If>
            }>
              <Text class={`${typeClass.caption} text-warning pt-2`}>{'未保存：'+changedSections()+'。请在高级设置中一并保存。'}</Text>
            </If>
          </View>
        </View>

        <View class="gap-2">
          <View class="px-1">
            <Text role="header" accessibilityLevel={3} class={headingClass}>配对与授权</Text>
          </View>
          <View class={`${sectionClass} ${layoutSpace.cardGap}`}>
            <If when={!data().pending}>
              <View class={rowClass}>
                <Text class={`flex-1 ${captionClass}`} style={{minWidth:160}}>
                  {!canInvite()?'开启远程访问并连接网络后可生成邀请。'
                    :data().invite?(inviteHasMobileQr()?'手机扫码，其他 PC 使用配对口令。':'在其他 PC 上粘贴配对口令。')
                    :tunnelOnline()?'邀请手机或其他 PC 访问本机。':'同一局域网的手机可从 "附近的 PC" 申请配对。'}
                </Text>
                <If when={!data().invite}>
                  <Action variant={canInvite() && !showSave()?'primary':'secondary'} centered
                    disabled={locked('inbound') || !canInvite()}
                    busy={operation('inbound')==='remotePair'} busyLabel="生成中"
                    label={tunnelOnline()?'生成配对邀请':'生成 PC 配对口令'} onPress={()=>void command('remotePair')}/>
                </If>
              </View>
            </If>

            <Failure scope="inbound"/>
            <Each of={data().pending?[data().pending!]:[]} key={request=>request.transcript}>{pending=>{
              const mode=()=>pendingDeviceMode(pending());
              return <View testID="pairing-approval-card" class={layoutSpace.cardGap}>
                <View class="gap-1">
                  <View class="flex-row items-center gap-2">
                    <View style={{flexShrink:0}}><StatusDot tone="warning" activity="waiting" intensity="strong"/></View>
                    <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0}}>
                      {'待授权 - '+pending().deviceName}
                    </Text>
                    <View class="shrink-0">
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
                <View class="rounded-md bg-sidebar/55 px-4 py-3 items-center">
                  <Text accessibilityLabel={'校验码 '+pending().code.split('').join(' ')}
                    class={`${typeClass.display} text-foreground`}
                    style={{...codeFont,...tabular,letterSpacing:5,numberOfLines:1}}>
                    {formatSas(pending().code)}
                  </Text>
                </View>

                <View style={dialogStyles.actions}>
                  <Action variant="primary" centered disabled={locked('inbound',pending().deviceId)}
                    busy={operation('inbound')==='remoteApprove'} busyLabel="正在授权"
                    label="确认一致并授权"
                    onPress={()=>void command('remoteApprove',pending())}/>
                  <Action variant="secondary" centered disabled={locked('inbound',pending().deviceId)}
                    busy={operation('inbound')==='remoteReject'} busyLabel="正在拒绝"
                    label="拒绝配对"
                    onPress={()=>void command('remoteReject',pending())}/>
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
                <If when={invite().shortCode}>{code=><View class="gap-2">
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
                  {tok=><View class="gap-2">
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
                  <Action variant="ghost" size="sm" centered disabled={locked('inbound')}
                    busy={operation('inbound')==='remoteCancel'} busyLabel="正在取消"
                    label="取消邀请" onPress={()=>void command('remoteCancel')}/>
                </View>
              </View>
            </View>}</If>
            <View class={pairingClass}>
              <If when={outboundPending()} else={
                <View class="gap-2">
                  <Text class="text-foreground" style={dialogStyles.label}>连接其他 PC</Text>
                  <View class={rowClass}>
                    <AppInput masked autoCorrect={false} spellCheck={false} class="flex-1" style={{minWidth:160}} accessibilityLabel="配对口令"
                      placeholder="粘贴其他 PC 的配对口令"
                      submitBehavior="submit" onSubmit={()=>void connectByToken()}
                      readonly={busy('outbound')} value={pairInput()} onChange={e=>{if(!busy('outbound'))pairInput.set(e.value);}}/>
                    <Action variant="secondary" centered
                      disabled={locked('outbound') || !pairInput().trim()}
                      busy={operation('outbound')==='connectPair'} busyLabel="正在连接"
                      label="连接" onPress={()=>void connectByToken()}/>
                  </View>
                </View>
              }>
                {out=><View testID="outbound-sas-card" class={layoutSpace.cardGap}>
                  <View class={rowClass}>
                    <View class="flex-row items-center gap-2 flex-1" style={{minWidth:160}}>
                      <StatusDot tone="warning" activity="waiting" intensity="strong"/>
                      <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0}}>
                        {'等待确认 - '+out().peerName}
                      </Text>
                    </View>
                    <View class="shrink-0">
                      <Action variant="ghost" size="sm" centered disabled={locked('outbound',out().peerId)} busy={operation('outbound')==='cancelOutbound'}
                        busyLabel="正在取消" label="取消配对" onPress={()=>void cancelOutbound()}/>
                    </View>
                  </View>
                  <View class="rounded-md bg-sidebar/55 px-4 py-3 items-center">
                    <Text accessibilityLabel={'配对校验码 '+out().code.split('').join(' ')}
                      class={`${typeClass.display} text-foreground`}
                      style={{...codeFont,...tabular,letterSpacing:5}}>
                      {formatSas(out().code)}
                    </Text>
                  </View>
                  <Text class={captionClass}>请在目标 PC 核对校验码，一致后再授权。</Text>
                </View>}
              </If>
              <If when={errors().outbound}>{message=>
                <Text accessibilityLiveRegion="polite" class="text-destructive" style={typeScale.caption}>
                  {(lanTarget()?'无法配对 '+lanTarget()+'。':'')+message()}
                </Text>
              }</If>
            </View>
            <If when={lanReady() && lanPeers().length>0}>
              <View testID="lan-discovery-list" class="gap-2">
                <Text class="text-foreground" style={dialogStyles.label}>局域网内的 PC</Text>
                <Each of={lanPeers()} key={item=>item.pcId}>
                  {(lan,index)=><View class={index()?rowClass+' border-t border-border/60 pt-2':rowClass}>
                    <View selectable class="flex-1 gap-1" style={{minWidth:160}}>
                      <Text class="text-foreground" style={dialogStyles.label}>{lan().name}</Text>
                      <Text class={captionClass} style={codeFont}>
                        {lan().endpoint+(lan().pkFingerprint?' - '+lan().pkFingerprint:'')}
                      </Text>
                    </View>
                    <Action variant="secondary" size="sm" centered
                      disabled={locked('outbound',lan().pcId) || !!outboundPending()}
                      busy={operation('outbound')==='lanPair:'+lan().pcId} busyLabel="正在配对"
                      label="申请配对" onPress={()=>void pairLanPeer(lan())}/>
                  </View>}
                </Each>
              </View>
            </If>
            <If when={introductions().length>0}>
              <View testID="peer-intro-banner" class={pairingClass}>
                <View class="flex-row items-center gap-2">
                  <StatusDot tone="warning"/>
                  <Text class="flex-1 text-foreground" style={{...dialogStyles.label,minWidth:0}}>自有 PC 推荐的设备</Text>
                </View>
                <Each of={introductions()} key={item=>item.peerPc}>
                  {(intro,index)=>{
                    const scope=()=>'intro:'+intro().peerPc;
                    return <View class={index()?'gap-2 border-t border-border/60 pt-3':'gap-2'}>
                      <View class={rowClass}>
                        <View selectable class="flex-1 gap-1" style={{minWidth:160}}>
                          <Text class="text-foreground" style={dialogStyles.label}>{intro().peerName}</Text>
                          <Text class={captionClass} style={codeFont}>{'设备指纹：'+intro().peerPk.slice(0,16)}</Text>
                        </View>
                        <Action variant="tonal" size="sm" centered
                          disabled={locked(scope(),intro().peerPc)} busy={busy(scope())} busyLabel="连接中"
                          label="信任并连接" onPress={()=>void acceptIntroduction(intro())}/>
                      </View>
                      <Failure scope={scope()}/>
                    </View>;
                  }}
                </Each>
              </View>
            </If>
          </View>
        </View>

        <View class="gap-2">
          <View class="flex-row flex-wrap items-center justify-between gap-2 px-1">
            <Text role="header" accessibilityLevel={3} class={headingClass}>设备管理</Text>
            <If when={data().devices.length>0}>
              <Text class={captionClass} style={{...dialogStyles.description,...tabular}}>
                {data().onlineDevices.length+' / '+data().devices.length+' 在线'}
              </Text>
            </If>
          </View>
          <View testID="multi-pc-panel" class={`${sectionClass} ${layoutSpace.cardGap}`}>
            <If when={peers().length>0}>
              <View testID="paired-peers-list" class="gap-2">
                <Text role="header" accessibilityLevel={4} class={headingClass}>已配对 PC</Text>
                <Each of={peers()} key={item=>item.pcId}>
                  {(peer,index)=>{
                    const id=()=>peer().pcId;
                    const scope=()=>'peer:'+id();
                    const nameScope=()=>'name:'+id();
                    const mappingScope=()=>'mapping:'+id();
                    const nameLocked=()=>locked(nameScope(),id());
                    const mappingLocked=()=>locked(mappingScope(),id());
                    const meta=()=>peerLinkMeta(peer());
                    const jobs=()=>peer().activeJobs??0;
                    const expanded=()=>!!expandedPeers()[peer().pcId];
                    const nameDraft=()=>peerNameDrafts()[peer().pcId]??peer().name;
                    const overrides=()=>peer().repoOverrides??[];
                    const selectedLocal=()=>mappings()[id()]?.local??localRepos()[0]??'';
                    const remoteDraft=()=>mappings()[id()]?.remote??'';
                    const validLocal=()=>!!selectedLocal() && localRepos().includes(selectedLocal());
                    function editMapping(local:string,remote:string){
                      if(!mappingLocked())mappings.update(prev=>({...prev,[id()]:{local,remote}}));
                    }
                    const nameUnchanged=()=>!nameDraft().trim() || nameDraft().trim()===peer().name;

                    return <View testID={'peer-row-'+id()} class={index()?'gap-2 border-t border-border/60 pt-3':'gap-2'}>
                      <View class={rowClass}>
                        <View selectable class="flex-1 gap-1" style={{minWidth:160}}>
                          <Text class="text-foreground" style={dialogStyles.label}>{peer().name}</Text>
                          <View class="flex-row flex-wrap items-center gap-2">
                            <StatusDot tone={meta().dotTone}/>
                            <Text class={`${typeClass.caption} ${meta().textClass}`}>{meta().label}</Text>
                            <If when={jobs()>0}>
                              <Text class={`${typeClass.caption} text-primary`} style={tabular}>{jobs()+' 个活跃任务'}</Text>
                            </If>
                          </View>
                          <If when={peer().activeEndpoint}>{endpoint=>
                            <Text class={captionClass} style={codeFont}>{endpoint()}</Text>
                          }</If>
                        </View>
                        <View class="flex-row flex-wrap items-center gap-1">
                          <View testID={'peer-manage-toggle-'+peer().pcId}>
                            <Action variant="ghost" size="sm" centered
                              expanded={expanded()}
                              label={expanded()?'收起':'管理'}
                              trailingIcon={expanded()?'chevronUp':'chevronDown'}
                              onPress={()=>togglePeerManage(peer())}/>
                          </View>
                          <View testID={'peer-remove-'+peer().pcId}>
                            <Action variant="danger-chip" size="sm" centered
                              disabled={locked(scope(),id()) || !!confirming()}
                              busy={operation(scope())==='remove'} busyLabel="移除中"
                              label="移除" onPress={()=>void removePeer(peer())}/>
                          </View>
                        </View>
                      </View>

                      <Failure scope={scope()}/>
                      <If when={!expanded()}>
                        <Failure scope={nameScope()}/>
                        <Failure scope={mappingScope()}/>
                      </If>
                      <Collapsible open={expanded()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                        <View testID={'peer-manage-panel-'+peer().pcId} class={layoutSpace.cardGap}>
                          <View class="gap-2">
                            <Text class="text-foreground" style={dialogStyles.label}>显示名称</Text>
                            <View class="flex-row flex-wrap items-center gap-2">
                              <AppInput class="flex-1" style={{minWidth:160}} accessibilityLabel={'修改 '+peer().name+' 显示名称'}
                                readonly={nameLocked()} value={nameDraft()}
                                submitBehavior="submit" onSubmit={()=>{if(!nameUnchanged())void savePeerName(peer());}}
                                onChange={e=>{if(!nameLocked())peerNameDrafts.update(prev=>({...prev,[id()]:e.value}));}}/>
                              <Action variant="secondary" centered
                                disabled={nameLocked() || nameUnchanged()}
                                busy={busy(nameScope())} busyLabel="保存中"
                                label="保存名称" onPress={()=>void savePeerName(peer())}/>
                            </View>
                            <Failure scope={nameScope()}/>
                          </View>

                          <View class="gap-2">
                            <View class="gap-1">
                              <Text class="text-foreground" style={dialogStyles.label}>仓库路径映射</Text>
                              <Text class={captionClass} style={dialogStyles.description}>
                                为跨机操作指定本机仓库对应的远端路径。
                              </Text>
                            </View>

                            <If when={overrides().length>0} else={
                              <EmptyState testID={'peer-repo-mappings-empty-'+id()} compact align="start" class="p-0"
                                title="暂无手动路径映射" description="默认按仓库自动匹配。远端目录不同时可添加映射。"/>
                            }>
                              <Each of={overrides()} key={item=>item.localRoot}>
                                {(mapping,i)=><View class={i()?rowClass+' border-t border-border/60 pt-2':rowClass}>
                                  <View selectable class="flex-1 gap-1" style={{minWidth:180}}>
                                    <Text class={`${typeClass.caption} text-foreground`} style={codeFont}>
                                      {'本机  '+mapping().localRoot}
                                    </Text>
                                    <Text class={captionClass} style={codeFont}>{'远端  '+mapping().remoteRoot}</Text>
                                  </View>
                                  <Action variant="danger-text" size="sm" centered disabled={mappingLocked()}
                                    busy={operation(mappingScope())==='unmap:'+mapping().localRoot}
                                    busyLabel="删除中" label="删除"
                                    onPress={()=>void saveRepoMapping(id(),mapping().localRoot,true)}/>
                                </View>}
                              </Each>
                            </If>

                            <If when={localRepos().length>0 || !!mappings()[id()]} else={
                              <Text class={captionClass}>先在侧栏添加本机仓库后再配置映射。</Text>
                            }>
                              <View class="gap-2">
                                <Text class="text-foreground" style={dialogStyles.label}>本机仓库</Text>
                                <AppSelect compact accessibilityLabel="选择本机仓库"
                                  placeholder="选择本机仓库" disabled={mappingLocked() || !localRepos().length}
                                  items={localRepos().map(repo=>({value:repo,title:repo}))}
                                  value={validLocal()?selectedLocal():null} minWidth={220}
                                  trigger={<View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
                                    <Text class={`flex-1 ${typeClass.label} text-foreground`} style={{...codeFont,minWidth:0}}>
                                      {selectedLocal() || '选择本机仓库'}
                                    </Text>
                                    <Glyph name="chevronDown" size={14} tone="muted"/>
                                  </View>}
                                  renderItem={item=><Text class={`flex-1 ${typeClass.caption} text-foreground`} style={{...codeFont,minWidth:0}}>{item.title}</Text>}
                                  onChange={e=>editMapping(e.value??'',remoteDraft())}/>
                                <If when={!validLocal()}>
                                  <Text class="text-destructive" style={typeScale.caption}>
                                    {localRepos().length?'请重新选择可用的本机仓库。':'请在侧栏添加本机仓库。'}
                                  </Text>
                                </If>
                                <Text class="text-foreground" style={dialogStyles.label}>远端仓库路径</Text>
                                <View class="flex-row flex-wrap items-center gap-2">
                                  <AppInput autoCorrect={false} spellCheck={false} class="flex-1" style={{minWidth:160,...codeFont}}
                                    accessibilityLabel="远端仓库路径" readonly={mappingLocked()}
                                    placeholder="例如 D:\projects\my-app"
                                    value={remoteDraft()} submitBehavior="submit"
                                    onSubmit={()=>void saveRepoMapping(id(),selectedLocal())}
                                    onChange={e=>editMapping(selectedLocal(),e.value)}/>
                                  <Action variant="secondary" centered
                                    disabled={mappingLocked() || !validLocal() || !remoteDraft().trim()}
                                    busy={operation(mappingScope())==='map'} busyLabel="保存中"
                                    label="保存映射" onPress={()=>void saveRepoMapping(id(),selectedLocal())}/>
                                </View>
                              </View>
                            </If>
                            <Failure scope={mappingScope()}/>
                          </View>
                        </View>
                      }/>
                    </View>;
                  }}
                </Each>
              </View>
            </If>
            <If when={data().devices.length>0}>
              <Text role="header" accessibilityLevel={4} class={headingClass}>已授权设备</Text>
              <Each of={data().devices} key={device=>device.id}>{(device,index)=>{
                const online=()=>data().onlineDevices.includes(device().id);
                const scope=()=>'device:'+device().id;
                return <View class={index()?'gap-2 border-t border-border/60 pt-3':'gap-2'}>
                  <View class={rowClass}>
                    <View selectable class="flex-1 gap-1" style={{minWidth:160}}>
                      <Text class="text-foreground" style={dialogStyles.label}>{device().name}</Text>
                      <View class="flex-row flex-wrap items-center gap-2">
                        <StatusDot tone={online()?'success':'muted'}/>
                        <Text class={captionClass}>{online()?'在线':'离线'}</Text>
                        <If when={deviceKindLabel(device().kind)}>{role=><Text class={captionClass}>{role()}</Text>}</If>
                      </View>
                      <Text class={captionClass} style={codeFont}>{device().id}</Text>
                    </View>
                    <Action variant="danger-chip" size="sm" centered
                      disabled={locked(scope(),device().id) || !!confirming()} busy={busy(scope())} busyLabel="正在吊销"
                      label="吊销授权" onPress={()=>void revokeDevice(device())}/>
                  </View>
                  <Failure scope={scope()}/>
                </View>;
              }}</Each>
            </If>
            <If when={!peers().length && !data().devices.length}>
              <EmptyState compact align="start" icon="remote" class="p-0" title="暂无已配对设备"/>
            </If>
          </View>
        </View>

        <View class="gap-2">
          <View class={sectionClass}>
            <Button testID="remote-advanced-toggle"
              accessibilityLabel="高级设置"
              expanded={showAdvanced()}
              disabled={busy('config')}
              onPress={()=>showAdvanced.set(!showAdvanced())}
              class={'w-full flex-row items-center justify-between gap-3 rounded-lg bg-transparent hover:bg-muted/55 active:bg-accent/65 disabled:opacity-50 '+focusRingClass}
              activeStyle={busy('config')?undefined:pressScale()}
              style={{minHeight:dialogStyles.control.minHeight,...pressTransition()}}>
              <View class="flex-1 gap-1" style={{minWidth:0}}>
                <Text role="header" accessibilityLevel={3} class={headingClass}>高级设置</Text>
                <Text class={captionClass}>端口、虚拟内网直连、cloudflared 路径和后台运行</Text>
                <If when={advancedChanged() && !showAdvanced()}>
                  <Text class={`${typeClass.caption} text-warning`}>高级网络未保存，请在访问状态中保存。</Text>
                </If>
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

            <If when={!!errors().login}>
              <View class="gap-1 pt-2">
                <Failure scope="login"/>
                <View style={dialogStyles.actions}>
                  <Action variant="ghost" size="sm" leadingIcon="refresh" label="重新读取启动设置"
                    busy={readingLogin()} busyLabel="读取中" onPress={()=>void readLogin()}/>
                </View>
              </View>
            </If>
            <Failure scope="preventSleep"/>

            <Collapsible open={showAdvanced()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
              <View class="pt-3 mt-3 border-t border-border/60 gap-3">
                <View class="gap-2">
                  <Text class="text-foreground" style={dialogStyles.label}>局域网直连端口</Text>
                  <View class="flex-row flex-wrap items-center gap-2">
                    <AppInput testID="direct-port-input" autoCorrect={false} spellCheck={false}
                      style={{width:112,fontFamily:codeFont.fontFamily,...tabular}}
                      accessibilityLabel="局域网直连端口"
                      placeholder={String(DEFAULT_DIRECT_PORT)}
                      readonly={busy('config')} value={draft().directPort}
                      onChange={e=>editConfig({directPort:e.value})}/>
                    <Text class={`flex-1 ${captionClass}`} style={{...dialogStyles.description,minWidth:180}}>
                      默认 41821，填 0 自动分配，冲突时自动回退。
                    </Text>
                  </View>
                </View>

                <If when={lanReady()}>
                  <View selectable class="gap-1">
                    <Text class="text-foreground" style={dialogStyles.label}>本机直连地址</Text>
                    <Each of={data().directEndpoints}>
                      {endpoint=><Text class={captionClass} style={codeFont}>{endpoint()}</Text>}
                    </Each>
                  </View>
                </If>
                <View testID="allow-cgnat-direct-switch" class="pt-1">
                  <AppSwitch
                    disabled={busy('config')}
                    checked={draft().allowCgnatDirect}
                    accessibilityLabel="允许虚拟内网直连"
                    onChange={e=>editConfig({allowCgnatDirect:e.checked})}>
                    <View class="flex-1 gap-1" style={{minWidth:0}}>
                      <Text class="text-foreground" style={dialogStyles.label}>允许虚拟内网直连</Text>
                      <Text class={captionClass} style={dialogStyles.description}>
                        支持 Tailscale、ZeroTier 等虚拟内网地址（100.64.0.0/10）；关闭则仅走局域网或隧道。
                      </Text>
                    </View>
                  </AppSwitch>
                </View>

                <View class="gap-2">
                  <Text class="text-foreground" style={dialogStyles.label}>本机回环端口</Text>
                  <View class="flex-row flex-wrap items-center gap-2">
                    <AppInput autoCorrect={false} spellCheck={false} style={{width:112,fontFamily:codeFont.fontFamily,...tabular}} accessibilityLabel="本机回环端口"
                      placeholder={String(DEFAULT_TUNNEL_PORT)}
                      readonly={busy('config')} value={draft().tunnelPort} onChange={e=>editConfig({tunnelPort:e.value})}/>
                    <View testID="tunnel-origin-hint" class="flex-1 flex-row flex-wrap items-center justify-between gap-2"
                      style={{minWidth:180}}>
                      <View class="flex-1 gap-1" style={{minWidth:120}}>
                        <Text class={captionClass}>Cloudflare Public Hostname 回源地址</Text>
                        <Text class="text-foreground" style={{...typeScale.caption,...codeFont}}>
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
                    readonly={busy('config')} value={draft().cloudflaredPath} onChange={e=>editConfig({cloudflaredPath:e.value})}/>
                </View>
                <If when={saveInAdvanced()}><NetworkSave/></If>

                <View class="border-t border-border/60 pt-3 gap-2">
                  <View class="gap-1">
                    <Text class="text-foreground" style={dialogStyles.label}>后台运行</Text>
                    <Text class={captionClass} style={dialogStyles.description}>关闭窗口后留在系统托盘，可从托盘重新打开或退出。</Text>
                  </View>
                  <If when={showReadingLogin() && !errors().login}>
                    <View class="flex-row items-center justify-between gap-2 pt-1">
                      <Text accessibilityLiveRegion="polite" class={captionClass} style={dialogStyles.description}>{loginLabel}</Text>
                      <Spinner size={12} tone="muted"/>
                    </View>
                  </If>
                  <If when={login()!==null}>
                    <View class="flex-row items-center justify-between gap-2 pt-1">
                      <View class="flex-1" style={{minWidth:0}}>
                        <AppSwitch disabled={busy('login') || readingLogin()} checked={!!login()} accessibilityLabel={loginLabel}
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
                        <AppSwitch disabled={locked('preventSleep')} checked={data().preventSleep} accessibilityLabel="防自动睡眠"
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
