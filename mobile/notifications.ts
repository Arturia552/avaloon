import {batch,effect,Notifications,signal,Storage,untracked,type NotificationPermission} from 'nsh';
import {AppSettings} from 'nsh/mobile';
import {MobileNative} from 'avaloon-mobile-native';
import appIcon from './notification-icon.png';
import type {RemoteNotice} from '../shared/remote-protocol';
import {formatAccessError,isAccessDeniedError} from '../shared/request';

export const NOTIFICATIONS_ENABLED_KEY='mobile-notifications-enabled';
export const NOTIFICATIONS_ASKED_KEY='mobile-notifications-asked';

export type NoticeSessionTarget={pc:string;root:string;req:string};

export type NoticeViewState={
  active:boolean;
  pairing?:boolean;
  sessionVisible?:boolean;
  pc?:string;
  root?:string;
  req?:string;
};

export type NotificationsApi=Pick<typeof Notifications,'permission'|'requestPermission'|'show'|'close'|'on'>;
export type AppSettingsApi=Pick<typeof AppSettings,'available'|'open'>;
export type NotificationStorage=Pick<typeof Storage,'getItem'|'setItem'>;
export type NotificationIcon=NonNullable<Parameters<NotificationsApi['show']>[0]['icon']>;

export type NotificationControllerOptions={
  notifications?:NotificationsApi;
  appSettings?:AppSettingsApi;
  storage?:NotificationStorage;
  icon?:NotificationIcon;
};

export function sessionNoticeId(target:NoticeSessionTarget):string{
  return MobileNative.formatRemoteLink({kind:'repo',pc:target.pc,root:target.root,req:target.req});
}

export function shouldShowNotice(notice:RemoteNotice,view:NoticeViewState):boolean{
  if(!view.active)return true;
  if(view.pairing)return true;
  if(view.sessionVisible===false)return true;
  return view.pc!==notice.pc || view.root!==notice.root || view.req!==notice.req;
}

export function createNotificationController(options:NotificationControllerOptions={}){
  const api:NotificationsApi=options.notifications??Notifications;
  const settings:AppSettingsApi=options.appSettings??AppSettings;
  const storage:NotificationStorage=options.storage??Storage;
  const icon:NotificationIcon=options.icon??appIcon;

  const enabled=signal(true);
  const preferenceReady=signal(false);
  const saving=signal(false);
  const permission=signal<NotificationPermission|null>(null);
  const settingsAvailable=signal(false);
  const requesting=signal(false);
  const accessError=signal('');
  const requestError=signal('');

  let closed=false;
  let asked=false;
  let confirmedEnabled=true;
  let pendingSave:Promise<void>|undefined;
  let permissionRevision=0;
  let autoPrompted=false;
  let inFlightRequest:Promise<NotificationPermission>|undefined;
  let inFlightAuto:Promise<NotificationPermission|null>|undefined;

  let resolveStorageReady!:()=>void;
  const storageReady=new Promise<void>(resolve=>{resolveStorageReady=resolve;});
  let resolveReady!:()=>void;
  const ready=new Promise<void>(resolve=>{resolveReady=resolve;});

  function refreshPermission(){
    return inFlightRequest??readPermission();
  }

  async function readPermission():Promise<NotificationPermission>{
    const revision=++permissionRevision;
    try{
      const next=await api.permission();
      if(!closed && revision===permissionRevision)batch(()=>{
        permission.set(next);
        accessError.set('');
        if(next==='granted')requestError.set('');
      });
      return next;
    }catch(err){
      if(isAccessDeniedError(err)){
        if(!closed && revision===permissionRevision)batch(()=>{permission.set('denied');accessError.set(formatAccessError(err));});
        throw err;
      }
      if(!closed && revision===permissionRevision)batch(()=>{
        permission.set('unavailable');
        accessError.set('检查通知权限失败。'+formatAccessError(err));
      });
      return 'unavailable';
    }
  }

  let initialized=false;
  effect(()=>{
    if(initialized || closed)return;
    initialized=true;
    let active=true;
    queueMicrotask(()=>{
      if(!active || closed){
        resolveStorageReady();
        resolveReady();
        return;
      }
      const loadStorage=(async()=>{
        try{
          const [rawEnabled,rawAsked]=await Promise.allSettled([
            storage.getItem(NOTIFICATIONS_ENABLED_KEY),
            storage.getItem(NOTIFICATIONS_ASKED_KEY)
          ]);
          if(closed)return;
          if(rawEnabled.status==='fulfilled'){
            confirmedEnabled=rawEnabled.value!=='0';
            if(!pendingSave)enabled.set(confirmedEnabled);
          }
          if(rawAsked.status==='fulfilled' && rawAsked.value==='1')asked=true;
        }catch{
          // Keep default settings if local storage read fails.
        }finally{
          if(!closed)preferenceReady.set(true);
          resolveStorageReady();
        }
      })();
      const loadSettings=(async()=>{
        try{
          const available=await settings.available();
          if(!closed)settingsAvailable.set(Boolean(available));
        }catch(err){
          if(!closed){
            settingsAvailable.set(false);
            if(isAccessDeniedError(err) && !untracked(accessError))accessError.set(formatAccessError(err));
          }
        }
      })();
      void Promise.all([loadStorage,refreshPermission().catch(()=>{}),loadSettings]).then(()=>{resolveReady();});
    });
    return ()=>{active=false;};
  });

  async function markAsked(){
    asked=true;
    try{await storage.setItem(NOTIFICATIONS_ASKED_KEY,'1');}catch{}
  }

  function setEnabled(next:boolean):Promise<void>{
    if(closed)return Promise.resolve();
    if(pendingSave && next===untracked(enabled))return pendingSave;
    const save=(pendingSave?.catch(()=>{})??storageReady).then(async()=>{
      if(closed)return;
      await storage.setItem(NOTIFICATIONS_ENABLED_KEY,next?'1':'0');
      confirmedEnabled=next;
    }).finally(()=>{
      if(pendingSave!==save)return;
      pendingSave=undefined;
      if(!closed)batch(()=>{enabled.set(confirmedEnabled);saving.set(false);});
    });
    pendingSave=save;
    batch(()=>{enabled.set(next);saving.set(true);});
    return save;
  }

  async function requestPermission():Promise<NotificationPermission>{
    if(inFlightRequest)return inFlightRequest;
    permissionRevision++;
    const run=(async()=>{
      if(!closed)batch(()=>{requesting.set(true);requestError.set('');});
      try{
        await markAsked();
        const next=await api.requestPermission();
        if(!closed)batch(()=>{permission.set(next);accessError.set('');});
        return next;
      }catch(err){
        if(isAccessDeniedError(err)){
          if(!closed)batch(()=>{permission.set('denied');accessError.set('请求通知权限失败。'+formatAccessError(err));});
          throw err;
        }
        if(!closed)requestError.set('请求通知权限失败。'+formatAccessError(err));
        return await readPermission();
      }finally{
        inFlightRequest=undefined;
        if(!closed)requesting.set(false);
      }
    })();
    inFlightRequest=run;
    return run;
  }

  async function requestOnFirstConnect():Promise<NotificationPermission|null>{
    if(inFlightAuto)return inFlightAuto;
    const run=(async()=>{
      try{
        await storageReady;
        if(closed || asked || autoPrompted || !enabled())return null;
        autoPrompted=true;
        const current=await refreshPermission();
        if(closed || asked || !enabled())return null;
        if(current==='default')return await requestPermission();
        if(current==='granted' || current==='denied')await markAsked();
        return current;
      }finally{
        inFlightAuto=undefined;
      }
    })();
    inFlightAuto=run;
    return run;
  }

  async function openSettings():Promise<boolean>{
    try{
      const result=await settings.open();
      return Boolean(result?.opened);
    }catch(err){
      if(isAccessDeniedError(err))throw err;
      return false;
    }
  }

  async function handleNotice(notice:RemoteNotice,view:NoticeViewState):Promise<boolean>{
    if(closed)return false;
    if(!shouldShowNotice(notice,view))return true;
    await storageReady;
    if(closed || !enabled())return false;
    try{
      const id=sessionNoticeId(notice);
      const title=notice.title.trim() || 'Avaloon';
      return Boolean(await api.show({
        id,
        title,
        body:notice.body,
        icon,
        actions:[{id:'open',label:'打开会话'}]
      }));
    }catch(err){
      if(isAccessDeniedError(err)){
        if(!closed)accessError.set(formatAccessError(err));
        throw err;
      }
      return false;
    }
  }

  async function clearSession(target:NoticeSessionTarget):Promise<void>{
    if(closed || !target.pc || !target.root || !target.req)return;
    try{
      await api.close(sessionNoticeId(target));
    }catch(err){
      if(isAccessDeniedError(err)){
        if(!closed)accessError.set(formatAccessError(err));
        throw err;
      }
      // Ignore close failures when no notification is currently shown.
    }
  }

  function onPress(listener:(id:string,action?:string)=>void):()=>void{
    try{
      return api.on('press',event=>{
        if(!closed && event?.id)listener(event.id,event.action??undefined);
      });
    }catch(err){
      if(isAccessDeniedError(err) && !closed){
        const message=formatAccessError(err);
        queueMicrotask(()=>{if(!closed)accessError.set(message);});
      }
      return ()=>{};
    }
  }

  function dispose(){
    closed=true;
    resolveStorageReady();
    resolveReady();
  }

  return {
    enabled:()=>enabled(),
    preferenceReady:()=>preferenceReady(),
    saving:()=>saving(),
    permission:()=>permission(),
    settingsAvailable:()=>settingsAvailable(),
    requesting:()=>requesting(),
    accessError:()=>accessError(),
    requestError:()=>requestError(),
    ready,
    setEnabled,
    refreshPermission,
    requestPermission,
    requestOnFirstConnect,
    openSettings,
    handleNotice,
    clearSession,
    onPress,
    dispose
  };
}

export type NotificationController=ReturnType<typeof createNotificationController>;
