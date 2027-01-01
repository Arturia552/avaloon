import {cleanup,effect,ErrorBoundary,Image,mount,Notifications,platform,reduceMotion,signal,Storage,Text,untracked,View,type NotificationPermission} from 'nsh';
import {Application,Tray,Window,type WindowRef} from 'nsh/desktop';
import {createDesktopTrayController,WorkbenchApp,type WorkbenchNavigation} from './WorkbenchApp';
import {desktopRequest} from './client';
import {createWindowsUpdate,WindowsUpdateTitleBarButton} from './windowsUpdate';
import {createRemotePanel,remoteRequest} from './RemotePanel';
import * as workbenchNative from 'avaloon-native';
import {DiffIndex,FederationSnapshotStore,SkillCatalog,SnapshotEngine,TerminalClientEngine,TerminalKeyEncoder,TextEngine,Workbench} from 'avaloon-native';
import {
  registerNativeEngines,
  type NativeCanvasEngine,
  type NativeCanvasStageEngineConstructor
} from '../shared/nativeEngines';
import type {RemotePeerSummary} from '../shared/remote-protocol';
import {isTerminalStreamEvent} from '../shared/terminal';
import {
  Action,MotionScope,TitleBar,captionClass,easeOutCurve,headingClass,motion,
  pushToast,restoreAppFontScale,typeClass
} from '../shared/ui';
import appIcon from './icon.png';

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
  TextEngine
});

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
  let window:WindowRef|undefined;
  let disposed=false;
  let notificationAsked:boolean|null=null;
  let notificationRequest:Promise<NotificationPermission>|undefined;
  let missedTrayNotice=false;
  let guidedDeniedNotice=false;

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
    beforeClose:()=>navigation?.beforeClose()??Promise.resolve(true),
    onHideWindow:()=>{
      window=undefined;
      mainMinimized.set(false);
      void ensureNotificationPermission(true).catch(()=>{});
    },
    onReopenWindow:()=>{
      mainMinimized.set(false);
      window?.show();window?.restore();window?.focus();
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
      if(topic==='attention' && !window?.state()?.focused){
        if(window)window.requestAttention();
        else void notifyTrayAttention('avaloon-attention','Avaloon','会话有新结果待查看。',[{id:'open',label:'查看结果'}]);
      }else if((topic==='peer-attention' || (topic.startsWith('peer:') && topic.endsWith(':attention'))) && !window?.state()?.focused){
        const pcId=topic.startsWith('peer:')?topic.slice(5,topic.lastIndexOf(':')):'';
        const label=pcId?(trayCtrl.peerNames.get(pcId)||pcId):'其他 PC';
        if(window)window.requestAttention();
        else void notifyTrayAttention('avaloon-peer-attention','Avaloon - 跨机待办',label+' 有会话待确认或审查。',[{id:'open',label:'查看跨机待办'}]);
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

  cleanup(()=>{disposed=true;for(const stop of stops)stop();trayCtrl.dispose();windowsUpdate?.dispose();});
  return <Window open={trayCtrl.visible()} ref={w=>{
    window=w;
    mainMinimized.set(Boolean(w.state()?.minimized));
    Tray.set(null);
  }} closeOnPress={false} onClosePress={trayCtrl.close}
    onModeChange={e=>{
      mainMinimized.set(e.minimized);
    }}
    onFocusChange={e=>{
      windowFocused.set(e.focused);
      if(e.focused)mainMinimized.set(false);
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
              <Text class={`${typeClass.caption} font-semibold text-foreground`}>Avaloon</Text>
            </View>
            <If when={windowsUpdate}>
              {update=><WindowsUpdateTitleBarButton update={update()} focused={windowFocused()} onOpenDetails={()=>navigation?.openSettings('runtime')}/>}
            </If>
          </View>
        </TitleBar>
        <View class="flex-1" style={{minHeight:0}}>
          <ErrorBoundary fallback={(err,reset)=><View accessibilityLiveRegion="polite" class="flex-1 items-center justify-center p-6 gap-3 bg-background">
            <Text role="header" accessibilityLevel={1} class={`${headingClass} text-center`}>界面出错</Text>
            <Text class={`${captionClass} text-center`}>数据已自动保存。请重新加载界面。</Text>
            <Text class={captionClass} style={{maxWidth:520,textAlign:'center'}}>{err instanceof Error && err.message ? err.message : String(err)}</Text>
            <Action variant="primary" centered label="重新加载" onPress={reset}/>
          </View>}>
            <WorkbenchApp request={request} createRemoteSettings={createRemotePanel} layoutStorage={layoutStorage}
              windowsUpdate={windowsUpdate} onQuit={trayCtrl.quit} onNavigation={nav=>{navigation=nav;}}/>
          </ErrorBoundary>
        </View>
      </View>
    </MotionScope>
  </Window>;
}

mount(App);
