import {cleanup,computed,effect,ErrorBoundary,Image,keymap,mount,Notifications,platform,reduceMotion,signal,Storage,Text,untracked,View,type Bounds,type ContextMenuEvent,type NotificationPermission} from 'nsh';
import {Button} from 'nsh/base';
import {Application,GlobalShortcut,Menu as DesktopMenu,Tray,Window,isAvailable as desktopAvailable,type MenuItem,type WindowRef} from 'nsh/desktop';
import {createDesktopTrayController,WorkbenchApp,type WorkbenchNavigation} from './WorkbenchApp';
import {desktopRequest} from './client';
import {
  PetFloatingWindow,
  escapePetToDesktop,
  returnPetToMainWindow,
  type PetFloatingAttention
} from './components/PetFloatingWindow';
import type {PetStore} from './store/petStore';
import {createWindowsUpdate,WindowsUpdateTitleBarButton} from './windowsUpdate';
import {RemotePanel,remoteRequest} from './RemotePanel';
import * as workbenchNative from 'avaloon-native';
import {DiffIndex,FederationSnapshotStore,SkillCatalog,SnapshotEngine,TerminalClientEngine,TerminalKeyEncoder,TextEngine,Workbench} from 'avaloon-native';
import {
  registerNativeEngines,
  type NativeCanvasEngine,
  type NativeCanvasStageEngineConstructor,
  type NativePetDesktopSensor,
  type NativePetSimulationEngineConstructor
} from '../shared/nativeEngines';
import {petFocusModeLabel,type PetFocusMode} from '../shared/pet';
import type {RemotePeerSummary} from '../shared/remote-protocol';
import {isTerminalStreamEvent} from '../shared/terminal';
import {
  Action,MotionScope,StatusDot,TitleBar,captionClass,easeOutCurve,focusRingClass,headingClass,motion,
  pressScale,pressTransition,pushToast,restoreAppFontScale,tooltip,typeClass
} from '../shared/ui';
import {PetMiniAvatar} from '../shared/ui/PetCanvas';
import appIcon from './icon.png';

const petNative=workbenchNative as typeof workbenchNative & {
  PetSimulationEngine?:NativePetSimulationEngineConstructor;
  PetDesktopSensor?:NativePetDesktopSensor;
};
const canvasNative=workbenchNative as unknown as {
  CanvasEngine?:NativeCanvasEngine;
  CanvasStageEngine?:NativeCanvasStageEngineConstructor;
};
registerNativeEngines({
  CanvasEngine:canvasNative.CanvasEngine,
  CanvasStageEngine:canvasNative.CanvasStageEngine,
  DiffIndex,
  FederationSnapshotStore,
  SkillCatalog,
  SnapshotEngine,
  TerminalClientEngine,
  TerminalKeyEncoder,
  TextEngine,
  PetSimulationEngine:petNative.PetSimulationEngine,
  PetDesktopSensor:petNative.PetDesktopSensor
});

const PET_GLOBAL_TOGGLE_SHORTCUT='alt+shift+p';
const PET_GLOBAL_MINI_WHISPER_SHORTCUT='alt+shift+w';

const DESKTOP_NOTIFICATIONS_ASKED_KEY='desktop-notifications-asked';
const request=desktopRequest;
const layoutStorage={
  read:(key:string)=>Storage.getItem('chat-layout/'+key),
  write:(key:string,value:string)=>Storage.setItem('chat-layout/'+key,value)
};
type TerminalWorkbench={
  activeTerminals?:()=>number;
  onTerminal?:(listener:(event:unknown)=>void)=>()=>void;
};
const terminalWorkbench=Workbench as typeof Workbench & TerminalWorkbench;
function readActiveTerminals():number{
  return typeof terminalWorkbench.activeTerminals==='function'?terminalWorkbench.activeTerminals():0;
}
function bindNotificationPress(onPress:(event:{id:string;action?:string})=>void):()=>void{
  try{
    return Notifications.on('press',event=>{
      onPress({id:event.id,action:event.action??undefined});
    });
  }
  catch{return ()=>{};}
}

function PetTitleBarButton(p:{pet:PetStore;focused:boolean;onToggleEscape:()=>void}){
  const isAlert=computed(()=>p.pet.frame().mood==='alert');
  const handleContextMenu=(e:ContextMenuEvent)=>{
    if(!desktopAvailable)return;
    const mode=untracked(p.pet.focusMode);
    const modeItem=(target:PetFocusMode):MenuItem=>({
      label:petFocusModeLabel(target),
      checked:mode===target,
      onSelect:()=>p.pet.setFocusMode(target)
    });
    void DesktopMenu.popup([
      {label:'打开耳语与猫灵手账',onSelect:()=>p.pet.openInteraction('whisper')},
      {label:untracked(p.pet.escaped)?'跳回 Avaloon 窗内':'破壁跃出到桌面悬浮',onSelect:p.onToggleEscape},
      {type:'separator'},
      modeItem('active'),
      modeItem('edge'),
      modeItem('hidden')
    ],e.pagePosition);
  };
  return <If when={p.pet.enabled()}>
    <Button
      testID="pet-titlebar-toggle"
      desktop={{windowDrag:false}}
      accessibilityLabel={`共生猫灵：${petFocusModeLabel(p.pet.focusMode())}，点击切换专注姿态，右键打开菜单`}
      tooltip={tooltip(`猫灵：${petFocusModeLabel(p.pet.focusMode())} (${keymap.label(PET_GLOBAL_TOGGLE_SHORTCUT)} 一键隐匿)`)}
      onPress={()=>{p.pet.cycleFocusMode();}}
      onContextMenu={handleContextMenu}
      activeStyle={pressScale(true)}
      class={'flex-row items-center gap-1.5 px-2 py-0.5 rounded-full hover:bg-muted/80 active:bg-accent '+focusRingClass}
      style={{
        minHeight:24,
        flexShrink:0,
        opacity:p.focused?1:0.65,
        ...(reduceMotion()?{}:{...pressTransition(true)})
      }}>
      <PetMiniAvatar size={15} active={p.pet.focusMode()!=='hidden'} alert={isAlert()}/>
      <Text class={`${typeClass.micro} font-medium text-muted-foreground`} style={{numberOfLines:1}}>
        {petFocusModeLabel(p.pet.focusMode())}
      </Text>
      <If when={p.pet.unackedGiftCount()>0 && p.pet.focusMode()!=='hidden'}>
        <StatusDot tone="success"/>
      </If>
    </Button>
  </If>;
}

function App(){
  void restoreAppFontScale();
  let navigation:WorkbenchNavigation|undefined;
  const windowsUpdate=platform.os==='windows'?createWindowsUpdate(request,{
    activeTasks:()=>Workbench.active(),
    activeTerminals:readActiveTerminals,
    quit:()=>Application.quit()
  }):undefined;
  effect(()=>{untracked(()=>{windowsUpdate?.start();});});
  const windowFocused=signal(true);
  const mainMinimized=signal(false);
  const petStore=signal<PetStore|null>(null);
  const mainBounds=signal<Bounds|null>(null);
  const floatingDisplayId=signal<string|null>(null);
  const floatingMiniWhisperOpen=signal(false);
  const floatingAttention=signal<PetFloatingAttention|null>(null);
  let window:WindowRef|undefined;
  let disposed=false;
  let autoEscapedByTray=false;
  let lastNonHiddenMode:PetFocusMode='active';
  let attentionSeq=0;
  let notificationAsked:boolean|null=null;
  let notificationRequest:Promise<NotificationPermission>|undefined;
  let missedTrayNotice=false;
  let guidedDeniedNotice=false;

  function readMainBounds():Bounds|null{
    const st=window?.state();
    return st?.contentBounds??st?.bounds??untracked(mainBounds);
  }

  function showFloatingAttention(att:Omit<PetFloatingAttention,'id'>){
    const pet=untracked(petStore);
    if(!pet || !untracked(pet.enabled) || untracked(pet.focusMode)==='hidden')return;
    if(!untracked(trayCtrl.visible) && untracked(pet.config).autoEscapeOnTray && !untracked(pet.escaped)){
      autoEscapedByTray=true;
      escapePetToDesktop(pet,readMainBounds(),floatingDisplayId);
    }
    if(untracked(pet.escaped)){
      floatingAttention.set({...att,id:`pet-att-${++attentionSeq}`});
    }
  }

  function togglePetEscape(){
    const pet=untracked(petStore);
    if(!pet || !desktopAvailable)return;
    if(untracked(pet.escaped)){
      autoEscapedByTray=false;
      floatingAttention.set(null);
      floatingMiniWhisperOpen.set(false);
      if(!untracked(trayCtrl.visible))trayCtrl.reopen();
      returnPetToMainWindow(pet,readMainBounds(),floatingDisplayId);
    }else{
      autoEscapedByTray=false;
      escapePetToDesktop(pet,readMainBounds(),floatingDisplayId);
    }
  }

  function recallMainWindow(target?:{root?:string;requirement?:string}){
    floatingAttention.set(null);
    floatingMiniWhisperOpen.set(false);
    mainMinimized.set(false);
    if(!untracked(trayCtrl.visible)){
      trayCtrl.reopen();
    }else{
      window?.show();window?.restore();window?.focus();
    }
    const pet=untracked(petStore);
    if(pet && autoEscapedByTray && untracked(pet.escaped)){
      autoEscapedByTray=false;
      returnPetToMainWindow(pet,readMainBounds(),floatingDisplayId);
    }
    if(target?.root && target.requirement){
      void navigation?.open({kind:'repo',pc:'',root:target.root,req:target.requirement},()=>!disposed);
    }
  }

  function toggleFloatingMiniWhisper(){
    const pet=untracked(petStore);
    if(!pet || !untracked(pet.enabled) || !untracked(pet.escaped) || untracked(pet.focusMode)==='hidden' || untracked(pet.fullscreenDuck)){
      return;
    }
    floatingAttention.set(null);
    floatingMiniWhisperOpen.update(open=>!open);
  }

  function togglePetGlobalHide(){
    const pet=untracked(petStore);
    if(!pet || !untracked(pet.enabled))return;
    const cur=untracked(pet.focusMode);
    if(cur==='hidden'){
      pet.setFocusMode(lastNonHiddenMode==='hidden'?'active':lastNonHiddenMode);
    }else{
      lastNonHiddenMode=cur;
      pet.setFocusMode('hidden');
    }
  }

  async function ensureNotificationPermission(prompt:boolean):Promise<NotificationPermission>{
    if(notificationRequest)return await notificationRequest;
    const current=await Notifications.permission();
    if(current!=='default' || !prompt || disposed)return current;
    if(notificationRequest)return await notificationRequest;
    if(notificationAsked===null){
      notificationAsked=(await Storage.getItem(DESKTOP_NOTIFICATIONS_ASKED_KEY).catch(()=>null))==='1';
    }
    if(notificationRequest)return await notificationRequest;
    if(notificationAsked || disposed)return current;
    notificationAsked=true;
    void Storage.setItem(DESKTOP_NOTIFICATIONS_ASKED_KEY,'1').catch(()=>{});
    notificationRequest=Notifications.requestPermission()
      .catch(()=>Notifications.permission().catch(()=>'unavailable' as const))
      .finally(()=>{notificationRequest=undefined;});
    return await notificationRequest;
  }

  async function notifyTrayAttention(id:string,title:string,body:string,actions?:Array<{id:string;label:string}>){
    try{
      const permission=await ensureNotificationPermission(true);
      if(disposed)return;
      if(permission==='granted'){
        missedTrayNotice=false;
        await Notifications.show({
          id,
          title,
          body,
          icon:appIcon,
          ...(actions?.length?{actions}:{})
        });
      }else if(permission==='denied'){
        missedTrayNotice=true;
      }
    }catch{
      // Ignore notification failures when system notifications are unavailable.
    }
  }

  const trayCtrl=createDesktopTrayController({
    initialVisible:!Workbench.trayLaunch(),
    activeTasks:()=>Workbench.active(),
    activeTerminals:readActiveTerminals,
    activity:()=>Workbench.activity(),
    fetchRemoteStatus:()=>remoteRequest('remoteStatus'),
    fetchPeers:()=>request<RemotePeerSummary[]|{peers?:RemotePeerSummary[]}>('/peers/list',{}),
    setTray:cfg=>Tray.set(cfg),
    quit:()=>Application.quit(),
    onHideWindow:()=>{
      const lastBounds=readMainBounds();
      if(lastBounds)mainBounds.set(lastBounds);
      window=undefined;
      mainMinimized.set(false);
      const pet=untracked(petStore);
      if(pet && desktopAvailable && untracked(pet.enabled) && untracked(pet.config).autoEscapeOnTray && untracked(pet.focusMode)!=='hidden' && !untracked(pet.escaped)){
        autoEscapedByTray=true;
        escapePetToDesktop(pet,lastBounds,floatingDisplayId);
      }
      void ensureNotificationPermission(true).catch(()=>{});
    },
    onReopenWindow:()=>{
      mainMinimized.set(false);
      window?.show();window?.restore();window?.focus();
      floatingAttention.set(null);
      const pet=untracked(petStore);
      if(pet && autoEscapedByTray && untracked(pet.escaped)){
        autoEscapedByTray=false;
        returnPetToMainWindow(pet,readMainBounds(),floatingDisplayId);
      }
      if(missedTrayNotice && !guidedDeniedNotice){
        guidedDeniedNotice=true;
        missedTrayNotice=false;
        pushToast('系统通知权限未开启，后台托盘提醒未能送达，请在系统设置中允许 Avaloon 发送通知。','warning');
      }
    },
    onWindowProgress:progress=>{window?.set({progress});}
  });
  const stops=[
    Application.on('reopen',trayCtrl.reopen),
    Application.on('secondInstance',trayCtrl.reopen),
    bindNotificationPress(event=>{
      if(!event.action || event.action==='open')trayCtrl.reopen();
    }),
    Workbench.on('remote',()=>void trayCtrl.refreshRemote().catch(()=>{})),
    Workbench.on('change',topic=>{
      const pet=untracked(petStore);
      if(topic==='attention' && !window?.state()?.focused){
        if(window)window.requestAttention();
        else void notifyTrayAttention('avaloon-attention','Avaloon','会话有新结果待查看。',[{id:'open',label:'查看结果'}]);
        showFloatingAttention({
          title:'会话有新进展',
          body:'后台任务已完成或等待你的确认，点此唤回工作台。',
          tone:'success',
          root:pet?untracked(pet.activeRepo)||undefined:undefined,
          requirement:pet?untracked(pet.activeRequirement)||undefined:undefined
        });
      }else if((topic==='peer-attention' || (topic.startsWith('peer:') && topic.endsWith(':attention'))) && !window?.state()?.focused){
        const pcId=topic.startsWith('peer:')?topic.slice(5,topic.lastIndexOf(':')):'';
        const label=pcId?(trayCtrl.peerNames.get(pcId)||pcId):'其他 PC';
        if(window)window.requestAttention();
        else void notifyTrayAttention('avaloon-peer-attention','Avaloon - 跨机待办',label+' 有会话待确认或审查。',[{id:'open',label:'查看跨机待办'}]);
        showFloatingAttention({
          title:'跨机待办提醒',
          body:label+' 有会话待确认或审查。',
          tone:'warning'
        });
      }
      if(topic==='peers')void trayCtrl.refreshRemote().catch(()=>{});
      void trayCtrl.updateProgress().catch(()=>{});
    })
  ];
  if(typeof terminalWorkbench.onTerminal==='function'){
    stops.push(terminalWorkbench.onTerminal(raw=>{
      if(isTerminalStreamEvent(raw) && raw.kind!=='output'){
        trayCtrl.onTerminalLifecycleEvent();
      }
    }));
  }
  if(desktopAvailable){
    void GlobalShortcut.register(PET_GLOBAL_TOGGLE_SHORTCUT,togglePetGlobalHide).then(registered=>{
      if(disposed){
        if(registered)GlobalShortcut.unregister(PET_GLOBAL_TOGGLE_SHORTCUT);
        return;
      }
      if(!registered){
        stops.push(keymap.bind(PET_GLOBAL_TOGGLE_SHORTCUT,togglePetGlobalHide,{when:'always'}));
      }
    }).catch(()=>{
      if(!disposed){
        stops.push(keymap.bind(PET_GLOBAL_TOGGLE_SHORTCUT,togglePetGlobalHide,{when:'always'}));
      }
    });
    stops.push(()=>GlobalShortcut.unregister(PET_GLOBAL_TOGGLE_SHORTCUT));
  }

  // Dynamically register global Alt+Shift+W only while escaped to desktop so main-window keymap never double-fires.
  effect(()=>{
    if(!desktopAvailable)return;
    const pet=petStore();
    const shouldBind=Boolean(
      pet
      && pet.enabled()
      && pet.escaped()
      && pet.focusMode()!=='hidden'
      && !pet.fullscreenDuck()
    );
    if(!shouldBind)return;
    let active=true;
    let registeredGlobal=false;
    void GlobalShortcut.register(PET_GLOBAL_MINI_WHISPER_SHORTCUT,toggleFloatingMiniWhisper).then(ok=>{
      if(!active || disposed){
        if(ok)GlobalShortcut.unregister(PET_GLOBAL_MINI_WHISPER_SHORTCUT);
        return;
      }
      registeredGlobal=ok;
    }).catch(()=>{});
    return ()=>{
      active=false;
      if(registeredGlobal){
        GlobalShortcut.unregister(PET_GLOBAL_MINI_WHISPER_SHORTCUT);
      }
    };
  });

  const petAlert=computed(()=>petStore()?.frame().mood==='alert');
  let wasTrayAlert=false;
  effect(()=>{
    const pet=petStore();
    if(!pet)return;
    const mode=pet.focusMode();
    if(mode!=='hidden')lastNonHiddenMode=mode;
  });
  effect(()=>{
    const pet=petStore();
    const alert=petAlert();
    const hiddenInTray=!trayCtrl.visible();
    if(pet && hiddenInTray && alert && !wasTrayAlert){
      untracked(()=>{
        showFloatingAttention({
          title:'Watchdog / 任务告警',
          body:'猫灵检测到阻塞或告警信号，点击立即查看会话。',
          tone:'danger',
          root:untracked(pet.activeRepo)||undefined,
          requirement:untracked(pet.activeRequirement)||undefined
        });
      });
    }
    wasTrayAlert=alert;
  });

  cleanup(()=>{disposed=true;for(const stop of stops)stop();trayCtrl.dispose();windowsUpdate?.dispose();});
  return <>
    <Window open={trayCtrl.visible()} ref={w=>{
      window=w;
      const st=w.state();
      if(st)mainBounds.set(st.contentBounds??st.bounds);
      mainMinimized.set(Boolean(st?.minimized));
      Tray.set(null);
    }} closeOnPress={false} onClosePress={trayCtrl.close}
      onBoundsChange={e=>{mainBounds.set(e.bounds);}}
      onModeChange={e=>{
        mainMinimized.set(e.minimized);
        const pet=untracked(petStore);
        if(!pet || !desktopAvailable)return;
        if(e.minimized){
          if(untracked(pet.enabled) && untracked(pet.config).autoEscapeOnTray && untracked(pet.focusMode)!=='hidden' && !untracked(pet.escaped)){
            autoEscapedByTray=true;
            escapePetToDesktop(pet,readMainBounds(),floatingDisplayId);
          }
        }else if(autoEscapedByTray && untracked(pet.escaped)){
          autoEscapedByTray=false;
          floatingAttention.set(null);
          returnPetToMainWindow(pet,readMainBounds(),floatingDisplayId);
        }
      }}
      onFocusChange={e=>{
        windowFocused.set(e.focused);
        if(e.focused){
          mainMinimized.set(false);
          floatingAttention.set(null);
        }
      }}
      id="main" title="Avaloon" titleBar={{style:'hidden',height:36}} minSize={{width:380,height:420}} defaultSize={{width:1180,height:780}} restoreBounds smoothWheel>
      <MotionScope active={()=>trayCtrl.visible() && !mainMinimized()}>
        <View class="flex-1 bg-background" style={{flexDirection:'column',minHeight:0}}>
          <TitleBar testID="app-titlebar" class="items-center bg-sidebar" style={{minHeight:36}}>
            <View class="flex-1 flex-row items-center px-3"
              classList={{'justify-center':platform.os==='macos','justify-between gap-2':platform.os!=='macos'}}
              style={{minWidth:0}}>
              <View testID="app-titlebar-brand" class="flex-row items-center gap-2"
                style={{
                  flexShrink:0,
                  opacity:windowFocused()?1:0.55,
                  ...(reduceMotion()?{}:{transitionProperty:'opacity',transitionDuration:motion.instant,transitionTimingFunction:easeOutCurve})
                }}>
                <Image accessible={false} src={appIcon} style={{width:16,height:16,borderRadius:4}}/>
                <Text class="text-xs font-semibold text-foreground" style={{lineHeight:16}}>Avaloon</Text>
              </View>
              <View class="flex-row items-center gap-1.5" style={{flexShrink:0}}>
                <If when={petStore()}>
                  {pet=><PetTitleBarButton pet={pet()} focused={windowFocused()} onToggleEscape={togglePetEscape}/>}
                </If>
                <If when={windowsUpdate}>
                  {update=><WindowsUpdateTitleBarButton update={update()} focused={windowFocused()} onOpenDetails={()=>navigation?.openSettings('runtime')}/>}
                </If>
              </View>
            </View>
          </TitleBar>
          <View class="flex-1" style={{minHeight:0}}>
            <ErrorBoundary fallback={(err,reset)=><View class="flex-1 items-center justify-center p-6 gap-3 bg-background">
              <Text class={headingClass}>界面出错</Text>
              <Text class={captionClass}>数据已自动保存。请重新加载界面。</Text>
              <Text class={captionClass} style={{maxWidth:520,textAlign:'center'}}>{err instanceof Error && err.message ? err.message : String(err)}</Text>
              <Action variant="primary" label="重新加载" onPress={reset}/>
            </View>}>
              <WorkbenchApp request={request} remoteSettings={()=><RemotePanel/>} layoutStorage={layoutStorage}
                windowsUpdate={windowsUpdate} onQuit={trayCtrl.quit} onNavigation={nav=>{navigation=nav;}}
                petSuspended={()=>Boolean(petStore()?.escaped())}
                onTogglePetEscape={togglePetEscape}
                onPetReady={s=>{petStore.set(s);}}/>
            </ErrorBoundary>
          </View>
        </View>
      </MotionScope>
    </Window>
    <If when={petStore()}>
      {pet=><PetFloatingWindow
        store={pet()}
        mainWindowBounds={mainBounds}
        mainWindowVisible={trayCtrl.visible}
        activeDisplayId={floatingDisplayId}
        miniWhisperOpen={floatingMiniWhisperOpen}
        attention={floatingAttention}
        onDismissAttention={()=>floatingAttention.set(null)}
        onRecallMain={recallMainWindow}
        onReturnToWindow={togglePetEscape}/>}
    </If>
  </>;
}

mount(App);
