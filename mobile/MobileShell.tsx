import {Animated,batch,cleanup,computed,createAnimatedValue,effect,keyboardFrame,lifecycle,network,platform,reduceMotion,safeArea,signal,Storage,Text,untracked,UrlScheme,View,type CompositeAnimation,type JSX} from 'nsh';
import {BackHandler} from 'nsh/mobile';
import {Button} from 'nsh/base';
import {
  APP_SHEET_DETENTS,Action,AppScroll,AppSheet,AppSheetHeader,AppSwitch,AppToaster,EmptyState,FontScaleSettings,Glyph,IconButton,MotionScope,
  codeFont,confirmAlert,createDelayedReveal,focusRingClass,hapticNotify,hapticSelection,headingClass,layoutSpace,
  mobileFloatingHeaderOffset,mobileMinimalCardSurface,mobileTouchSize,pressScale,pressTransition,pushToast,radius,space,spring,StatusDot,
  tabular,textScale,toneTextClass,typeClass,typeScale,type SemanticTone
} from '../shared/ui';
import {isDisconnectErrorMessage} from '../desktop/store/repoStore';
import {MobileNative} from 'avaloon-mobile-native';
import type {LanDiscoveredPeer,PairLink,NotificationLink} from '../shared/remote-protocol';
import {formatAccessError} from '../shared/request';
import {createApkUpdate} from './apkUpdate';
import {MobileActivity} from './MobileActivity';
import {createNotificationController,type NotificationController} from './notifications';
import {PairingView,type PairingStage} from './PairingView';
import {albumLink,parsePairingToken,redeem,scanLink} from './pairing';
import {runPairingClient,type RemoteClientFactory} from './remoteClient';
import type {ActiveRoute,Binding,Identity} from './session';
import {Workspace} from './Workspace';
import {OfflineCache} from './offlineCache';
import {TextShareBar,type TextShares} from './TextShares';

export function MobileShell(p:{shares:TextShares;remoteClient?:RemoteClientFactory;scannerPreview?:Parameters<typeof scanLink>[1];notifications?:NotificationController;checkApkUpdate?:typeof MobileNative.checkApkUpdate}){
  const bindings=signal<Binding[]>([]),selected=signal(''),loaded=signal(false);
  const apk=platform.os==='android'?createApkUpdate(p.checkApkUpdate?{checkUpdate:p.checkApkUpdate}:undefined):undefined;
  const appSettings=signal(false);
  const pairing=signal(false),pending=signal(''),stage=signal<PairingStage>('');
  const scanner=signal<(()=>JSX.Element)|null>(null);
  const cameraReady=signal(false),cameraError=signal('');
  const forgetting=signal<string[]>([]);
  const forgetErrors=signal<{pc:string;name:string;removed:boolean;detail:string}[]>([]);
  const cleanupErrors=()=>forgetErrors().filter(e=>e.removed);
  function presentScanner(render:()=>JSX.Element){
    scanner.set(render);
    return ()=>scanner.set(null);
  }
  const status=signal('离线只读'),message=signal(''),link=signal<NotificationLink|null>(null);
  const activeRoute=signal<ActiveRoute|undefined>(undefined);
  const handoffTarget=signal<{pc:string;root?:string;req?:string}|null>(null);
  const ownedNotifications=!p.notifications;
  const notifications=p.notifications??createNotificationController();
  const settingsError=signal('');
  let identity:Identity;
  let work:AbortController|undefined;
  let back:()=>boolean=()=>false,closed=false;
  const caches=new Map<string,Promise<OfflineCache>>();
  const clearing=new Map<string,Promise<void>>();
  function cacheFor(pc:string){
    let cache=caches.get(pc);
    if(!cache){
      const pendingClear=clearing.get(pc);
      const open=()=>OfflineCache.openNative(pc);
      cache=pendingClear?pendingClear.catch(()=>{}).then(open):open();
      caches.set(pc,cache);
      void cache.catch(()=>{if(caches.get(pc)===cache)caches.delete(pc);});
    }
    return cache;
  }
  let init:Promise<void>=Promise.resolve();
  const initLoading=signal(false);
  function loadInitial(){
    if(untracked(initLoading) || untracked(loaded))return init;
    let resolveInit!:()=>void;
    let rejectInit!:(error:unknown)=>void;
    const attempt=new Promise<void>((resolve,reject)=>{resolveInit=resolve;rejectInit=reject;});
    void attempt.catch(()=>{});
    init=attempt;
    batch(()=>{
      initLoading.set(true);
      message.set('');
    });
    void (async()=>{
      const [raw,pcs,last]=await Promise.all(['mobile-identity','mobile-pcs','mobile-selected'].map(k=>Storage.getItem(k)));
      identity=raw?JSON.parse(raw):{id:MobileNative.randomHex(16),seed:MobileNative.randomHex(32)};
      if(!raw)await Storage.setItem('mobile-identity',JSON.stringify(identity));
      if(closed)return;
      const records:Binding[]=pcs?JSON.parse(pcs):[];
      const pc=records.find(p=>p.pc===last)?.pc??(last==null && records.length===1?records[0].pc:'');
      batch(()=>{
        bindings.set(records);
        selected.set(pc);
        pairing.set(!pc);
        loaded.set(true);
        initLoading.set(false);
      });
    })().then(resolveInit,e=>{
      if(!closed){
        batch(()=>{
          message.set(formatAccessError(e) || '读取配对记录失败，请重试');
          initLoading.set(false);
        });
      }
      rejectInit(e);
    });
    return attempt;
  }
  let initStarted=false;
  effect(()=>{
    if(initStarted)return;
    initStarted=true;
    untracked(()=>{void loadInitial();});
  });
  const showInitialLoading=createDelayedReveal(()=>!loaded() && initLoading());
  function endAttempt(){
    work?.abort();work=undefined;
    batch(()=>{pending.set('');stage.set('');cameraReady.set(false);cameraError.set('');});
  }
  function cancel(){
    batch(()=>{endAttempt();pairing.set(!selected());message.set('');});
  }
  let writes=Promise.resolve();
  function saveBindings(change:(records:Binding[])=>Binding[]|undefined,onSaved?:()=>void){
    const save=writes.then(async()=>{
      if(closed)return;
      const next=change(bindings());
      if(!next)return;
      await Storage.setItem('mobile-pcs',JSON.stringify(next));
      if(!closed){
        batch(()=>{
          bindings.set(next);
          onSaved?.();
        });
      }
    });
    writes=save.catch(()=>{});
    return save;
  }
  function updateBinding(record:Binding){
    void saveBindings(records=>{
      const prev=records.find(b=>b.pc===record.pc && b.host_pk===record.host_pk);
      if(!prev || selected()!==record.pc || JSON.stringify(prev)===JSON.stringify(record))return;
      return records.map(b=>b===prev?record:b);
    }).catch(()=>message.set('无法保存 PC 连接地址'));
  }
  function select(pc:string,target?:{root?:string;req?:string}){
    if(pc && !bindings().some(b=>b.pc===pc))return;
    batch(()=>{
      endAttempt();
      message.set('');
      if(pc!==selected()){
        back=()=>false;
        handleWorkspaceStatus('离线只读');
      }
      selected.set(pc);
      pairing.set(!pc);
      link.set(null);
      handoffTarget.set(target?.req?{pc,root:target.root,req:target.req}:null);
    });
    hapticSelection();
    void Storage.setItem('mobile-selected',pc).catch(e=>message.set(formatAccessError(e) || '无法记住所选 PC，请重试'));
  }
  async function choosePaired(){
    const list=bindings();
    if(!list.length)return;
    const result=await confirmAlert({
      title:'选择已配对 PC',
      presentation:'actionSheet',
      actions:[...list.map(b=>({id:'pc-'+b.pc,label:b.name})),{id:'cancel',label:'取消',role:'cancel'}]
    });
    if(closed || !result?.action)return;
    const picked=list.find(b=>'pc-'+b.pc===result.action);
    if(picked)select(picked.pc);
  }
  async function start(initial:Exclude<PairingStage,''>,getRoute:(signal:AbortSignal)=>Promise<PairLink|LanDiscoveredPeer|undefined>){
    const controller=new AbortController();
    batch(()=>{
      endAttempt();
      work=controller;
      message.set('');
      pairing.set(true);
      stage.set(initial);
    });
    let errorReason='';
    let errorInScan=false;
    try{
      await init;
      controller.signal.throwIfAborted();
      const route=await getRoute(controller.signal);
      if(!route || controller.signal.aborted)return;
      const pc='pcId' in route?route.pcId:route.pc;
      if(!('pcId' in route))stage.set('connecting');
      const pinnedHostPk=bindings().find(p=>p.pc===pc)?.host_pk;
      await runPairingClient({
        factory:p.remoteClient,
        identity,
        route,
        pinnedHostPk,
        active:lifecycle()==='active',
        signal:controller.signal,
        pending:code=>{if(work===controller)pending.set(code);},
        online:async binding=>{
          if(work!==controller)return;
          let selectedNow=false;
          await saveBindings(
            records=>work===controller?[...records.filter(b=>b.pc!==binding.pc),binding]:undefined,
            ()=>{
              if(work!==controller)return;
              selectedNow=true;
              forgetErrors.set(forgetErrors().filter(e=>e.pc!==binding.pc));
              select(binding.pc);
            }
          );
          if(!selectedNow || closed)return;
          pushToast(binding.name+' 已授权连接','success');hapticNotify('success');
        }
      });
    }catch(e){
      if(work===controller){
        errorReason=formatAccessError(e);
        errorInScan=untracked(stage)==='scan';
        hapticNotify('error');
      }
    }
    finally{
      if(work===controller){
        work=undefined;
        batch(()=>{
          if(errorReason){
            if(errorInScan)cameraError.set(errorReason);
            else message.set(errorReason);
          }
          pending.set('');
          stage.set('');
          cameraReady.set(false);
        });
      }
    }
  }
  async function open(url:string){
    await init;if(closed)return;
    const token=parsePairingToken(url);
    if(token?.kind==='short_code'){await start('code',signal=>redeem(token.host,token.code,signal));return;}
    const target=MobileNative.parseRemoteLink(url) as PairLink|NotificationLink;
    if(!('kind' in target)){await start('connecting',async()=>target);return;}
    if(!bindings().some(b=>b.pc===target.pc))throw Error('该通知来自未配对的 PC，请先配对后再查看');
    batch(()=>{
      if(target.pc!==selected())select(target.pc);
      else if(pairing())cancel();
      message.set('');
      link.set(target);
    });
  }
  function openLink(url:string){
    void open(url).catch(e=>{message.set(formatAccessError(e));hapticNotify('error');});
  }
  const stopLinks=UrlScheme.on('open',event=>openLink(event.url));
  const stopNotices=notifications.onPress((id,action)=>{
    if(action && action!=='open')return;
    openLink(id);
  });
  const stopBack=BackHandler.on('press',()=>{
    if(apk?.prompt()){void apk.dismiss();return true;}
    if(appSettings()){appSettings.set(false);return true;}
    if(stage()==='scan'){endAttempt();return true;}
    if(pairing()){if(!stage() && !selected())return false;cancel();return true;}
    return back();
  });
  const backScale=createAnimatedValue(1);
  const backShift=createAnimatedValue(0);
  let backRebound:CompositeAnimation|undefined;
  const stopBackProgress=BackHandler.on('progress',event=>{
    backRebound?.stop();
    backRebound=undefined;
    if(reduceMotion()){
      backScale.set(1);backShift.set(0);
      return;
    }
    if(event.phase==='start' || event.phase==='move'){
      const p=Math.max(0,Math.min(1,event.progress));
      const dir=event.edge==='right'?-1:1;
      backScale.set(1-p*0.055);
      backShift.set(dir*p*16);
      return;
    }
    backRebound=Animated.parallel([
      Animated.spring(backScale,{toValue:1,...spring.snappy}),
      Animated.spring(backShift,{toValue:0,...spring.snappy})
    ]);
    void backRebound.start();
  });
  effect(()=>{
    if(!reduceMotion())return;
    backRebound?.stop();
    backRebound=undefined;
    queueMicrotask(()=>{
      if(!closed){
        backScale.set(1);
        backShift.set(0);
      }
    });
  });
  let wasActive=untracked(lifecycle)==='active';
  effect(()=>{
    const active=lifecycle()==='active';
    const resumed=active && !wasActive;
    wasActive=active;
    if(!resumed)return;
    let current=true;
    queueMicrotask(()=>{
      if(current && !closed)void notifications.refreshPermission().then(permission=>{
        if(current && !closed && permission==='granted')settingsError.set('');
      }).catch(()=>{});
    });
    return ()=>{current=false;};
  });
  effect(()=>{
    const currentStage=stage();
    if(currentStage && currentStage!=='lan' && !network().online){
      let active=true;
      queueMicrotask(()=>{
        if(!active || closed)return;
        const latestStage=untracked(stage);
        if(latestStage && latestStage!=='lan' && !untracked(network).online){
          batch(()=>{endAttempt();message.set('网络已断开，请联网后重新配对');});
        }
      });
      return ()=>{active=false;};
    }
  });
  async function clearLocalData(pc:string){
    const existing=caches.get(pc);
    caches.delete(pc);
    if(existing)await existing.then(cache=>cache.discard()).catch(()=>{});
    try{
      await MobileNative.clearOfflineCache(pc);
    }finally{
      const prefixes=['mobile-draft/','mobile-layout/'].map(k=>k+pc+'/');
      const keys=(await Storage.keys()).filter(k=>k==='mobile-cache/'+pc || prefixes.some(prefix=>k.startsWith(prefix)));
      const deletes=await Promise.allSettled(keys.map(k=>Storage.removeItem(k)));
      const failed=deletes.find(r=>r.status==='rejected');
      if(failed)throw failed.reason;
    }
  }
  async function forget(binding:Binding|{pc:string;name:string;removed:true}){
    const {pc,name}=binding;
    if(closed || forgetting().includes(pc))return;
    const cleanupOnly='removed' in binding;
    if(cleanupOnly && (bindings().some(b=>b.pc===pc) || !cleanupErrors().some(e=>e.pc===pc)))return;
    let removed=cleanupOnly;
    forgetting.set([...forgetting(),pc]);
    const clearError=()=>forgetErrors.set(forgetErrors().filter(e=>e.pc!==pc));
    try{
      if(!cleanupOnly){
        const result=await confirmAlert({
          title:'移除 '+name+'？',
          description:'仅清除此手机上的配对记录、本地草稿与缓存，不影响 PC 上的数据。再次连接需重新配对。',
          actions:[{id:'cancel',label:'取消',role:'cancel'},{id:'remove',label:'移除 PC',role:'destructive'}]
        });
        if(result?.action!=='remove' || closed)return;
        clearError();
        await saveBindings(
          records=>records.some(b=>b.pc===pc && b.host_pk===binding.host_pk)?records.filter(b=>b.pc!==pc):undefined,
          ()=>{removed=true;if(selected()===pc)select('');}
        );
        if(closed || !removed)return;
      }
      const cleanupTask=clearLocalData(pc);
      clearing.set(pc,cleanupTask);
      await cleanupTask;
      if(!closed)clearError();
    }catch(err){
      if(!closed && (!removed || !bindings().some(b=>b.pc===pc))){
        forgetErrors.set([...forgetErrors().filter(e=>e.pc!==pc),{pc,name,removed,detail:formatAccessError(err)}]);
      }
    }finally{
      clearing.delete(pc);
      if(!closed)forgetting.set(forgetting().filter(id=>id!==pc));
    }
  }
  cleanup(()=>{
    closed=true;
    work?.abort();
    work=undefined;
    backRebound?.stop();
    stopLinks();
    stopNotices();
    stopBack();
    stopBackProgress();
    if(ownedNotifications)notifications.dispose();
    for(const cachePromise of caches.values()){
      void cachePromise.then(cache=>cache.discard()).catch(()=>{});
    }
    caches.clear();
  });
  const current=()=>bindings().find(b=>b.pc===selected());
  const statusTone=():SemanticTone=>status()==='已加密连接'?'success':status().startsWith('正在')?'warning':'muted';
  const saveError=signal<{next:boolean;detail:string}|null>(null);
  async function saveNotifications(next:boolean){
    if(closed || !notifications.preferenceReady() || notifications.saving())return;
    saveError.set(null);
    try{
      await notifications.setEnabled(next);
    }catch(err){
      if(!closed)saveError.set({next,detail:formatAccessError(err)});
    }
  }
  const noticeAction=signal<''|'request'|'settings'|'refresh'>('');
  const noticeBusy=()=>!!noticeAction() || notifications.requesting();
  async function runNoticeAction(action:'request'|'settings'|'refresh'){
    if(closed || noticeBusy())return;
    noticeAction.set(action);
    try{
      if(action==='settings'){
        settingsError.set('');
        const opened=await notifications.openSettings();
        if(!closed && !opened)settingsError.set('无法打开系统设置，请重试或手动开启通知。');
      }else if(action==='request'){
        await notifications.requestPermission();
      }else{
        await notifications.refreshPermission();
      }
    }catch(err){
      if(!closed && action==='settings')settingsError.set('打开系统设置失败。'+formatAccessError(err));
    }finally{
      if(!closed)noticeAction.set('');
    }
  }
  const noticeSummary=():{tone:SemanticTone;badge:string;detail:string}=>{
    const accessErr=notifications.accessError();
    if(accessErr){
      return {tone:'danger',badge:'通知权限异常',detail:accessErr};
    }
    switch(notifications.permission()){
      case 'denied':
        return {
          tone:'danger',
          badge:'权限已拒绝',
          detail:'请在系统设置中允许 Avaloon 通知。'
        };
      case 'default':
        return {
          tone:'warning',
          badge:notifications.requesting()?'等待授权':'未授权',
          detail:notifications.requesting()?'请在系统弹窗中确认是否允许通知。':notifications.enabled()
            ?'授权后，切到其他会话或后台也能收到提醒。'
            :'本地通知已关闭。'
        };
      case 'granted':{
        const enabled=notifications.enabled();
        return {
          tone:enabled?'success':'muted',
          badge:enabled?'已授权':'已关闭',
          detail:enabled
            ?'切到其他会话或后台时提醒任务进展。'
            :'系统已允许，当前已关闭提醒。'
        };
      }
      case 'unavailable':
        return {tone:'muted',badge:'不可用',detail:'当前系统不支持本地通知。'};
      default:
        return {tone:'muted',badge:'检查中',detail:'正在检查通知权限。'};
    }
  };
  const routeHost=(url:string)=>{try{return new URL(url).host;}catch{return '';}};
  type RemoteStatus={name:string;status:string;tone:SemanticTone};
  const remoteStatus=computed<RemoteStatus>((previous:RemoteStatus|undefined)=>{
    const name=current()?.name||'未选择 PC';
    const currentStatus=status();
    const tone=statusTone();
    if(previous && previous.name===name && previous.status===currentStatus && previous.tone===tone)return previous;
    return {name,status:currentStatus,tone};
  });
  const keyboardHeight=()=>keyboardFrame().height;
  const keyboardOpen=computed(()=>keyboardHeight()>0);
  const keyboardBottomInset=computed(()=>{
    const kb=keyboardHeight();
    return kb>0?Math.max(safeArea().bottom,kb):0;
  });
  const shellErrorBannerVisible=computed(()=>Boolean(message()));
  const headerHeight=signal(0);
  function handleWorkspaceStatus(next:string,route?:ActiveRoute){
    batch(()=>{
      activeRoute.set(route);
      status.set(next);
      if(next==='已加密连接' && isDisconnectErrorMessage(message()))message.set('');
    });
  }
  const renderCleanupErrors=()=><Each of={cleanupErrors()} key={e=>e.pc}>{error=>
    <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`} style={mobileMinimalCardSurface({tone:'danger',radius:radius.bubble})}>
      <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>
        {error().name+' 已移除，本地数据未完全清理。'+error().detail}
      </Text>
      <Action size="md" touch fullWidth variant="secondary" shape="card" label="重试清理" busyLabel="清理中"
        busy={forgetting().includes(error().pc)}
        onPress={()=>void forget({pc:error().pc,name:error().name,removed:true})}/>
    </View>
  }</Each>;
  const renderRemoteSettings=(close:()=>void)=><View class={layoutSpace.sectionGapMobile}>
    <View class={layoutSpace.inlineGap}>
      <View class="px-1">
        <Text role="header" accessibilityLevel={3} class={headingClass}>已配对 PC</Text>
      </View>
      {renderCleanupErrors()}
      <If when={bindings().length} else={
        <View style={mobileMinimalCardSurface()}>
          <EmptyState
            testID="paired-pcs-empty"
            icon="remote"
            compact
            title="暂无已配对 PC"
            description="扫码或输入短码配对后，可在此切换设备与查看连接状态。"
            actionLabel="配对 PC"
            actionVariant="primary"
            onAction={()=>{
              hapticSelection();batch(()=>{close();pairing.set(true);message.set('');});
            }}/>
        </View>
      }>
        <>
          <View class={layoutSpace.cardPadMobile} style={mobileMinimalCardSurface()}>
            <Each of={bindings()} key={b=>b.pc}>{(b,idx)=>{
              const isCurrent=()=>b().pc===selected();
              const isConnecting=()=>status().startsWith('正在');
              const busy=()=>forgetting().includes(b().pc);
              const error=()=>forgetErrors().find(e=>!e.removed && e.pc===b().pc);
              const address=()=>{
                const route=isCurrent()?activeRoute():undefined;
                const host=routeHost(route?.url??b().url);
                return route?[(route.mode==='direct'?'直连':'隧道'),host].filter(Boolean).join(' - '):host;
              };
              return <View class={layoutSpace.inlineGap} classList={{'border-t border-border/60 pt-3 mt-3':idx()>0}}>
                <View class={`flex-row flex-wrap items-center justify-end ${layoutSpace.inlineGap}`}>
                  <Button accessibilityLabel={[b().name,address(),isCurrent()?status():''].filter(Boolean).join('，')}
                    accessibilityHint={isCurrent()?'关闭设置':'切换到 '+b().name} selected={isCurrent()} disabled={busy()}
                    onPress={()=>{
                      if(busy())return;
                      batch(()=>{
                        if(!isCurrent())select(b().pc);
                        close();
                      });
                    }}
                    class={`flex-col justify-center ${layoutSpace.tightGap} ${layoutSpace.rowPad} hover:bg-muted/60 active:bg-accent ${focusRingClass}`}
                    classList={{'bg-accent':isCurrent()}}
                    activeStyle={pressScale()}
                    style={{minWidth:0,flexGrow:1,flexShrink:1,flexBasis:Math.round(168*textScale()),borderRadius:radius.dialog,minHeight:mobileTouchSize()??44,...pressTransition()}}>
                    <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
                      <Text class="flex-1 text-foreground" style={{minWidth:0,...typeScale.heading,fontWeight:isCurrent()?600:500}}>{b().name}</Text>
                      <If when={isCurrent()}><View class="shrink-0"><Glyph name="check" size={16} tone="default"/></View></If>
                    </View>
                    <If when={address()}>
                      {h=><Text class={`${typeClass.label} text-muted-foreground`} style={{...codeFont,...tabular,minWidth:0}}>{h()}</Text>}
                    </If>
                    <If when={isCurrent()}>
                      <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
                        <View class="shrink-0"><StatusDot tone={statusTone()} activity={isConnecting()?'running':'static'}/></View>
                        <Text accessibilityLiveRegion="polite" class={`${typeClass.label} ${toneTextClass(statusTone())}`} style={{minWidth:0,flexShrink:1}}>{status()}</Text>
                      </View>
                    </If>
                  </Button>
                  <Action size="lg" touch centered variant="danger-text" label={error()?'重试移除':'移除'} accessibilityLabel={'移除已配对的 '+b().name}
                    busy={busy()} busyLabel="移除中" onPress={()=>void forget(b())}/>
                </View>
                <If when={error()}>
                  {err=><View class={layoutSpace.rowPad} style={mobileMinimalCardSurface({tone:'danger',radius:radius.bubble,shadow:false})}>
                    <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>{'移除失败。'+err().detail}</Text>
                  </View>}
                </If>
              </View>;
            }}</Each>
          </View>
          <View class="pt-1">
            <Action size="lg" touch fullWidth centered variant="tonal" leadingIcon="plus" label="配对其他 PC" onPress={()=>{
              hapticSelection();batch(()=>{close();pairing.set(true);message.set('');});
            }}/>
          </View>
        </>
      </If>
    </View>
    <View class={layoutSpace.inlineGap}>
      <View class="px-1">
        <Text role="header" accessibilityLevel={3} class={headingClass}>通知提醒</Text>
      </View>
      <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`} style={mobileMinimalCardSurface()}>
        <View class={`flex-row items-center ${layoutSpace.cardGap}`} style={{minHeight:mobileTouchSize()??44}}>
          <Text class={`flex-1 ${headingClass}`} style={{minWidth:0}}>本地通知</Text>
          <If when={!notifications.preferenceReady() || notifications.saving()}>
            <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-muted-foreground`}>{notifications.saving()?'保存中':'读取中'}</Text>
          </If>
          <View class="shrink-0">
            <AppSwitch accessibilityLabel="本地通知" checked={notifications.enabled()} disabled={!notifications.preferenceReady() || notifications.saving()}
              onChange={e=>void saveNotifications(e.checked)}/>
          </View>
        </View>
        <If when={saveError()}>
          {err=><View class={`${layoutSpace.rowPad} ${layoutSpace.inlineGap}`} style={mobileMinimalCardSurface({tone:'danger',radius:radius.bubble,shadow:false})}>
            <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>{'通知偏好未保存。'+err().detail}</Text>
            <Action size="md" touch fullWidth variant="secondary" shape="card" label={err().next?'重试开启':'重试关闭'}
              onPress={()=>void saveNotifications(err().next)}/>
          </View>}
        </If>
        <View class={layoutSpace.tightGap}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
            <View class="shrink-0">
              <StatusDot tone={noticeSummary().tone} activity={notifications.requesting()?'waiting':notifications.permission()===null && !notifications.accessError()?'running':'static'}/>
            </View>
            <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} ${toneTextClass(noticeSummary().tone)}`} style={{minWidth:0}}>{noticeSummary().badge}</Text>
          </View>
          <Text accessibilityLiveRegion="polite" class={`${typeClass.label} ${noticeSummary().tone==='danger'?'text-destructive':'text-muted-foreground'}`}>
            {noticeSummary().detail}
          </Text>
        </View>
        <If when={notifications.requestError()}>
          {err=><Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>{err()}</Text>}
        </If>
        <If when={notifications.permission()==='default'}>
          <Action size="lg" touch fullWidth variant="tonal" disabled={noticeBusy()} busy={notifications.requesting()} busyLabel="正在请求权限"
            label={notifications.requestError()?'重试请求权限':'授予通知权限'} onPress={()=>void runNoticeAction('request')}/>
        </If>
        <If when={notifications.permission()==='denied' && settingsError()}>
          {err=><Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>{err()}</Text>}
        </If>
        <If when={notifications.permission()==='denied' && notifications.settingsAvailable()}>
          <Action size="lg" touch fullWidth variant="secondary" shape="card" label="前往系统设置"
            disabled={noticeBusy()} busy={noticeAction()==='settings'} busyLabel="正在打开"
            onPress={()=>void runNoticeAction('settings')}/>
        </If>
        <If when={notifications.accessError() || notifications.permission()==='unavailable'}>
          <Action size="md" touch fullWidth variant="ghost" leadingIcon="refresh" label="重新检查权限"
            disabled={noticeBusy()} busy={noticeAction()==='refresh'} busyLabel="正在检查"
            onPress={()=>void runNoticeAction('refresh')}/>
        </If>
      </View>
    </View>
  </View>;
  return <View class="flex-1 bg-background" style={{minHeight:0,
    ...(reduceMotion()?{}:{transform:[{translateX:backShift},{scale:backScale}]})}}>
    <If when={loaded()} else={<View class="flex-1 items-center justify-center" style={{
      paddingTop:`calc(env(safe-area-inset-top) + ${space.lg}px)`,
      paddingBottom:`calc(env(safe-area-inset-bottom) + ${space.lg}px)`,
      paddingLeft:`calc(env(safe-area-inset-left) + ${space.lg}px)`,
      paddingRight:`calc(env(safe-area-inset-right) + ${space.lg}px)`
    }}>
      <If when={message()} else={
        <If when={showInitialLoading()}>
          <MobileActivity label="正在加载已配对 PC" description="读取本地保存的配对记录。"/>
        </If>
      }>
        {err=><View class={`w-full ${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`} style={{maxWidth:360,...mobileMinimalCardSurface({tone:'danger',radius:16})}}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
            <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
            <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>{err()}</Text>
          </View>
          <Action size="md" touch fullWidth centered variant="secondary" shape="card" leadingIcon="refresh"
            label="重试" busy={initLoading()} busyLabel="正在重试" onPress={()=>void loadInitial()}/>
        </View>}
      </If>
    </View>}>
      <>
        <If when={pairing()}>
          <View testID="pairing-container" class="flex-1" style={{minHeight:0,paddingBottom:keyboardBottomInset()}}>
            <PairingView stage={stage()} pending={pending()} message={message()} scanner={scanner()} cameraReady={cameraReady()} cameraError={cameraError()}
              paired={pc=>bindings().some(b=>b.pc===pc)} nearby={peer=>void start('lan',async()=>peer)}
              scan={()=>void start('scan',signal=>scanLink(signal,p.scannerPreview,presentScanner,()=>cameraReady.set(true)))}
              album={()=>void start('album',albumLink)} redeem={(domain,code)=>void start('code',signal=>redeem(domain,code,signal))}
              cancelable={!!selected()} cancel={()=>stage()==='scan'?endAttempt():cancel()}/>
            <If when={!stage()}>
              <TextShareBar shares={p.shares}/>
            </If>
            <If when={!stage()}>
              <View class={`pt-2 ${layoutSpace.cardGap}`} style={{
                paddingBottom:keyboardOpen()?space.sm:`calc(env(safe-area-inset-bottom) + ${space.sm}px)`,
                paddingLeft:'env(safe-area-inset-left)',
                paddingRight:'env(safe-area-inset-right)'
              }}>
                <If when={!selected() && bindings().length>0}>
                  <Action touch centered variant="secondary" label="选择已配对 PC" onPress={()=>void choosePaired().catch(e=>message.set(formatAccessError(e)))}/>
                </If>
                <Action touch centered variant="ghost" label={cleanupErrors().length?'本地数据清理失败，前往应用设置':'应用设置'} onPress={()=>appSettings.set(true)}/>
              </View>
            </If>
          </View>
        </If>
        <MotionScope active={()=>!pairing()}>
          <View class="flex-1"
            accessibilityElementsHidden={pairing()}
            importantForAccessibility={pairing()?'no-hide-descendants':'auto'}
            style={{display:pairing()?'none':'flex',flexDirection:'column',minWidth:0,minHeight:0,paddingLeft:'env(safe-area-inset-left)',paddingRight:'env(safe-area-inset-right)',paddingBottom:keyboardBottomInset(),position:'relative'}}>
            <Each of={bindings().filter(b=>b.pc===selected())} key={b=>[b.pc,b.host_pk].join('\0')}>
              {b=><Workspace binding={b()} identity={identity} remoteClient={p.remoteClient} cache={cacheFor(b().pc)} cacheFor={cacheFor} remembered={()=>bindings().some(record=>record.pc===b().pc)} pairedBindings={bindings} onSwitchPc={select} onBinding={updateBinding} handoffTarget={handoffTarget} consumeHandoffTarget={val=>{if(handoffTarget()===val)handoffTarget.set(null);}} pairing={pairing} suppressErrorBanner={shellErrorBannerVisible} notifications={notifications} status={handleWorkspaceStatus} error={v=>message.set(v)}
                headerHeight={headerHeight} shares={p.shares} apk={apk} remoteSettings={renderRemoteSettings} remoteStatus={remoteStatus} back={fn=>{back=fn;}} link={link} consume={value=>{if(link()===value)link.set(null);}}/>}
            </Each>
            <If when={message()}>{err=><View style={{position:'absolute',top:(headerHeight() || mobileFloatingHeaderOffset(safeArea().top))+space.sm,left:safeArea().left+space.md,right:safeArea().right+space.md,zIndex:30,pointerEvents:'box-none'}}>
              <View accessibilityLiveRegion="polite"
                class={`flex-row items-center justify-between ${layoutSpace.inlineGap} ${layoutSpace.rowPad}`}
                style={mobileMinimalCardSurface({tone:'danger',radius:16})}>
                <View class={`flex-row items-center ${layoutSpace.inlineGap} flex-1`} style={{minWidth:0}}>
                  <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
                  <Text class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>{err()}</Text>
                </View>
                <IconButton size="sm" touch icon="close" label="关闭提示" onPress={()=>message.set('')}/>
              </View>
            </View>}</If>
          </View>
        </MotionScope>
      </>
    </If>
    <AppSheet open={appSettings()} side="bottom" surface="canvas" detents={APP_SHEET_DETENTS.compact} accessibilityLabel="应用设置" onOpenChange={e=>appSettings.set(e.open)}>
      <AppSheetHeader title="应用设置" showClose closeLabel="关闭设置" onClose={()=>appSettings.set(false)}/>
      <AppScroll style={{flex:1,minHeight:0}}>
        <View class={`${layoutSpace.sheetPad} pt-1 ${layoutSpace.sectionGapMobile}`}>
          {renderCleanupErrors()}
          <FontScaleSettings/>
          <If when={!!apk}>
            {apk?.render()}
          </If>
        </View>
      </AppScroll>
    </AppSheet>
    {apk?.renderPrompt()}
    <AppToaster mobileHeaderHeight={pairing()?undefined:headerHeight()}/>
  </View>;
}
