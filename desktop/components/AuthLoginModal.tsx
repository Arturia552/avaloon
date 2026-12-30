import {
  Animated,batch,cleanup,Clipboard,computed,createAnimatedValue,createMotion,effect,linkedSignal,motions,platform,reduceMotion,Text,untracked,View,windowSize,
  type CompositeAnimation,type JSX
} from 'nsh';
import {
  authAccountFingerprint,
  authProviderFullLabel,
  defaultAuthLoginMethods,
  formatAuthAccountSummary,
  formatAuthModeDetail,
  isAuthLoginActive,
  type AuthLoginMethod,
  type AuthLoginSession,
  type AuthProviderId,
  type ProviderAuthStatus
} from '../../shared/auth';
import {formatAccessError} from '../../shared/request';
import {
  APP_SHEET_DETENTS,Action,AppDialog,AppInput,AppScroll,AppSheet,AppSheetHeader,Glyph,IconButton,MotionScope,ProviderGlyph,Spinner,StatusDot,
  captionClass,codeFont,color,createRetainedValue,dialogStyles,hapticImpact,hapticNotify,hapticSelection,headingClass,layoutSpace,
  mobileMinimalCardSurface,mobileTouchSize,pushToast,radius,space,spring,tabular,typeClass
} from '../../shared/ui';
import type {AuthStore} from '../store/authStore';
import {openExternalLink} from '../WorkbenchUI';

export interface AuthLoginModalProps{
  open:boolean;
  targetProvider:AuthProviderId|null;
  targetMachineName?:string;
  remoteOnly?:boolean;
  switchAccount?:boolean;
  store:AuthStore;
  compact?:boolean;
  initialMethod?:AuthLoginMethod;
  onClose:()=>void;
  onSuccess?:(status:ProviderAuthStatus)=>void;
  onOpenExternalLink?:(url:string)=>Promise<void>|void;
  readClipboardText?:()=>Promise<string|null|undefined>;
}

type LoginModalTarget={
  provider:AuthProviderId;
  machineName:string;
  remoteOnly:boolean;
  switchAccount:boolean;
  initialMethod?:AuthLoginMethod;
};

type CycleBaseline={
  seq:number;
  initialAuthenticated:boolean;
  checkedAt:number;
  accountKey:string;
  sawServerActiveLogin:boolean;
  directCompletion:boolean;
};

type PrimaryActionSpec={
  label:string;
  busy?:boolean;
  busyLabel?:string;
  disabled?:boolean;
  onPress:()=>void;
};

const COPY_FEEDBACK_MS=1800;

/** Strips all whitespace characters from a pasted or typed authorization code. */
export function sanitizeAuthCode(raw:string):string{
  return raw.replace(/\s+/g,'');
}

/** Resolves the non-browser fallback login method for a provider. */
export function resolveFallbackAuthLoginMethod(
  provider:AuthProviderId,
  supportedMethods?:readonly AuthLoginMethod[]
):AuthLoginMethod|null{
  const methods=supportedMethods?.length?supportedMethods:defaultAuthLoginMethods(provider);
  const preferred:AuthLoginMethod=provider==='codex'?'device_code':'code';
  if(methods.includes(preferred))return preferred;
  const alt=methods.find(m=>m==='device_code' || m==='code');
  return alt??null;
}

/** Resolves the default login method based on provider, remote-only constraint, and supported methods. */
export function resolveDefaultAuthLoginMethod(
  provider:AuthProviderId,
  options?:{
    remoteOnly?:boolean;
    supportedMethods?:readonly AuthLoginMethod[];
    initialMethod?:AuthLoginMethod;
  }
):AuthLoginMethod{
  const methods=options?.supportedMethods?.length?options.supportedMethods:defaultAuthLoginMethods(provider);
  const remoteOnly=Boolean(options?.remoteOnly);
  const fallback=resolveFallbackAuthLoginMethod(provider,methods);
  const initial=options?.initialMethod;
  if(initial && initial!=='api_key' && methods.includes(initial) && (!remoteOnly || initial!=='browser')){
    return initial;
  }
  if(remoteOnly){
    return fallback??(provider==='codex'?'device_code':'code');
  }
  if(methods.includes('browser'))return 'browser';
  return fallback??(provider==='codex'?'device_code':'code');
}

function sessionLinkUrl(session?:AuthLoginSession|null):string{
  if(!session)return '';
  if(session.method==='device_code'){
    return (session.verificationUrl || session.authUrl || '').trim();
  }
  return (session.authUrl || session.verificationUrl || '').trim();
}

function resolveSessionMethod(session:AuthLoginSession):'browser'|'device_code'|'code'{
  if(session.requiresCode || session.method==='code')return 'code';
  if(session.method==='device_code' || (session.userCode && session.method!=='browser'))return 'device_code';
  return 'browser';
}

function modalHeading(target:LoginModalTarget):string{
  const name=authProviderFullLabel(target.provider);
  return target.switchAccount?`切换 ${name} 账号`:`登录 ${name}`;
}

export function AuthLoginModal(p:AuthLoginModalProps){
  const sheetMode=computed(()=>!platform.desktop || !!p.compact);
  const touch=sheetMode;

  const activeTarget=computed<LoginModalTarget|null>(()=>{
    if(!p.open || !p.targetProvider)return null;
    const remoteOnly=p.remoteOnly??p.store.remote();
    const machineName=p.targetMachineName?.trim() || (remoteOnly?p.store.machineName().trim():'');
    return {
      provider:p.targetProvider,
      machineName,
      remoteOnly,
      switchAccount:!!p.switchAccount,
      initialMethod:p.initialMethod
    };
  });
  const isOpen=computed(()=>!!activeTarget());
  const retained=createRetainedValue(activeTarget);

  const cycleKey=computed(()=>{
    const t=activeTarget();
    if(!t)return '';
    return `${t.provider}\0${t.remoteOnly?1:0}\0${t.switchAccount?1:0}\0${t.initialMethod??''}`;
  });
  let prevCycleKey='';
  const openSeq=computed<number>((prev:number|undefined)=>{
    const current=prev??0;
    const key=cycleKey();
    const opened=!!key && key!==prevCycleKey;
    prevCycleKey=key;
    return opened?current+1:current;
  });

  const selectedMethodOverride=linkedSignal<AuthLoginMethod|null>(()=>{void openSeq();return null;});
  const codeInput=linkedSignal<string>(()=>{void openSeq();return '';});
  const localError=linkedSignal<string>(()=>{void openSeq();return '';});
  const errorSeq=linkedSignal<number>(()=>{void openSeq();return 0;});
  const copiedKind=linkedSignal<''|'code'|'url'>(()=>{void openSeq();return '';});
  const copyingKind=linkedSignal<''|'code'|'url'>(()=>{void openSeq();return '';});
  const pasting=linkedSignal<boolean>(()=>{void openSeq();return false;});
  const completedStatus=linkedSignal<ProviderAuthStatus|null>(()=>{void openSeq();return null;});
  const hadLoginAttempt=linkedSignal<boolean>(()=>{void openSeq();return false;});
  const cancelledByUser=linkedSignal<boolean>(()=>{void openSeq();return false;});
  const autoOpenedOnce=linkedSignal<boolean>(()=>{void openSeq();return false;});

  let closed=false;
  let startedOpenSeq=0;
  let notifiedSuccessSeq=0;
  let resumedLoginId='';
  let lastObservedFailKey='';
  let copyTimer:ReturnType<typeof setTimeout>|undefined;
  const autoOpenedKeys=new Set<string>();
  let baseline:CycleBaseline={
    seq:0,
    initialAuthenticated:false,
    checkedAt:0,
    accountKey:'',
    sawServerActiveLogin:false,
    directCompletion:false
  };

  const errorMotion=createMotion();
  const codeScale=createAnimatedValue(1);
  const codeOpacity=createAnimatedValue(1);
  const copyUrlPop=createAnimatedValue(1);
  const copyCodePop=createAnimatedValue(1);
  const successScale=createAnimatedValue(1);
  let errorMotionActive=false;

  cleanup(()=>{
    closed=true;
    if(errorMotionActive){
      errorMotionActive=false;
      queueMicrotask(()=>errorMotion.stop());
    }
    autoOpenedKeys.clear();
    if(copyTimer!==undefined){
      clearTimeout(copyTimer);
      copyTimer=undefined;
    }
  });

  const displayTarget=computed(()=>retained.value());
  const providerStatus=computed<ProviderAuthStatus|null>(()=>{
    const t=displayTarget();
    return t?p.store.provider(t.provider):null;
  });
  const currentLogin=computed<AuthLoginSession|null>(()=>{
    const t=displayTarget();
    return t?p.store.loginFor(t.provider):null;
  });
  const supportedMethods=computed<AuthLoginMethod[]>(()=>{
    const t=displayTarget();
    if(!t)return [];
    const list=providerStatus()?.supportedMethods;
    return list?.length?list:defaultAuthLoginMethods(t.provider);
  });
  const busyAction=computed(()=>{
    const t=displayTarget();
    return t?p.store.busyAction(t.provider):null;
  });
  const starting=computed(()=>busyAction()==='login');
  const submitting=computed(()=>busyAction()==='submit_code');
  const cancelling=computed(()=>busyAction()==='cancel');

  const activeSession=computed<AuthLoginSession|null>(()=>{
    const session=currentLogin();
    return isAuthLoginActive(session)?session:null;
  });

  const activeMethod=computed<'browser'|'device_code'|'code'>(()=>{
    const t=displayTarget();
    if(!t)return 'browser';
    const override=selectedMethodOverride();
    if(override==='browser' || override==='device_code' || override==='code'){
      return override;
    }
    const session=activeSession();
    if(session)return resolveSessionMethod(session);
    const resolved=resolveDefaultAuthLoginMethod(t.provider,{
      remoteOnly:t.remoteOnly,
      supportedMethods:supportedMethods(),
      initialMethod:t.initialMethod
    });
    return resolved==='api_key'?(t.provider==='codex'?'device_code':'code'):resolved;
  });

  const fallbackMethod=computed<AuthLoginMethod|null>(()=>{
    const t=displayTarget();
    return t?resolveFallbackAuthLoginMethod(t.provider,supportedMethods()):null;
  });
  const canUseBrowser=computed(()=>{
    const t=displayTarget();
    return !!t && !t.remoteOnly && supportedMethods().includes('browser');
  });

  const isNotInstalled=computed(()=>providerStatus()?.installed===false);
  const isUnsupported=computed(()=>p.store.unsupported());
  const isOffline=computed(()=>p.store.offline());
  const isBlocked=computed(()=>!completedStatus() && (isNotInstalled() || isUnsupported()));

  const linkUrl=computed(()=>{
    const session=activeSession();
    if(session)return sessionLinkUrl(session);
    return sessionLinkUrl(currentLogin());
  });
  const userCode=computed(()=>{
    const session=activeSession();
    return (session?.userCode??'').trim();
  });

  const visibleError=computed(()=>{
    if(completedStatus())return '';
    const err=localError().trim();
    if(err)return err;
    const t=displayTarget();
    if(!t)return '';
    const login=currentLogin();
    if(login?.state==='failed')return (login.error || login.message || '登录失败，请重试').trim();
    return p.store.actionError(t.provider).trim();
  });

  function clearCopyTimer(){
    if(copyTimer!==undefined){
      clearTimeout(copyTimer);
      copyTimer=undefined;
    }
  }

  function markCopied(kind:'code'|'url',seqAtStart:number){
    if(closed || seqAtStart!==untracked(openSeq))return;
    copiedKind.set(kind);
    hapticNotify('success');
    clearCopyTimer();
    copyTimer=setTimeout(()=>{
      copyTimer=undefined;
      if(!closed && seqAtStart===untracked(openSeq))copiedKind.set('');
    },COPY_FEEDBACK_MS);
  }

  function triggerErrorFeedback(message:string,seqAtStart:number){
    if(closed || seqAtStart!==untracked(openSeq))return;
    const msg=message.trim() || '操作失败，请重试';
    batch(()=>{
      localError.set(msg);
      errorSeq.set(untracked(errorSeq)+1);
    });
    hapticNotify('error');
  }

  async function openLink(url:string){
    const cleaned=url.trim();
    if(!cleaned)return;
    const opener=p.onOpenExternalLink??openExternalLink;
    await opener(cleaned);
  }

  async function copyValue(kind:'code'|'url',value:string,toastText?:string):Promise<boolean>{
    const text=value.trim();
    if(!text || untracked(copyingKind))return false;
    const seqAtStart=untracked(openSeq);
    copyingKind.set(kind);
    try{
      await Clipboard.writeText(text);
    }catch(err){
      if(!closed)pushToast('复制失败：'+formatAccessError(err),'danger');
      return false;
    }finally{
      if(!closed && seqAtStart===untracked(openSeq))copyingKind.set('');
    }
    markCopied(kind,seqAtStart);
    if(toastText)pushToast(toastText,'success');
    return true;
  }

  function maybeAutoOpenBrowser(session:AuthLoginSession|null|undefined,seq:number,remoteOnly:boolean){
    if(closed || remoteOnly || !session || session.method!=='browser' || !isAuthLoginActive(session))return;
    if(session.loginId && session.loginId===resumedLoginId)return;
    const url=sessionLinkUrl(session);
    if(!url)return;
    const key=session.loginId?`${session.loginId}:${url}`:`${seq}:anon:${url}`;
    if(autoOpenedKeys.has(key))return;
    autoOpenedKeys.add(key);
    autoOpenedOnce.set(true);
    void openLink(url);
  }

  function recordSuccess(status:ProviderAuthStatus,seq:number){
    if(closed || seq!==untracked(openSeq) || notifiedSuccessSeq===seq || untracked(cancelledByUser))return;
    notifiedSuccessSeq=seq;
    batch(()=>{
      localError.set('');
      completedStatus.set(status);
    });
    hapticNotify('success');
    p.onSuccess?.(status);
  }

  async function triggerStartLogin(
    provider:AuthProviderId,
    method:AuthLoginMethod,
    seq:number,
    remoteOnly:boolean
  ){
    if(closed || seq!==untracked(openSeq))return;
    batch(()=>{
      selectedMethodOverride.set(method);
      localError.set('');
      cancelledByUser.set(false);
      hadLoginAttempt.set(true);
    });
    const res=await p.store.startLogin(provider,{method,openBrowser:false});
    if(closed || seq!==untracked(openSeq))return;
    if(!res.ok){
      if(res.code!=='ABORT_ERR'){
        triggerErrorFeedback(res.error || '发起登录失败，请重试',seq);
      }
      return;
    }
    if(res.session && isAuthLoginActive(res.session)){
      if(baseline.seq===seq)baseline.sawServerActiveLogin=true;
      selectedMethodOverride.set(resolveSessionMethod(res.session));
      maybeAutoOpenBrowser(res.session,seq,remoteOnly);
      return;
    }
    const nextStatus=res.snapshot?.providers.find(item=>item.provider===provider)??untracked(()=>p.store.provider(provider));
    if(nextStatus?.authenticated && (!res.session || res.session.state==='completed')){
      if(baseline.seq===seq)baseline.directCompletion=true;
      recordSuccess(nextStatus,seq);
    }
  }

  async function handleSwitchMethod(nextMethod:AuthLoginMethod){
    const target=untracked(activeTarget);
    if(!target || untracked(starting) || untracked(submitting) || untracked(cancelling) || untracked(isOffline))return;
    hapticSelection();
    const seq=untracked(openSeq);
    resumedLoginId='';
    await triggerStartLogin(target.provider,nextMethod,seq,target.remoteOnly);
  }

  async function handleRetryStart(){
    const target=untracked(activeTarget);
    if(!target || untracked(starting) || untracked(cancelling) || untracked(isOffline))return;
    const seq=untracked(openSeq);
    const method=untracked(activeMethod);
    resumedLoginId='';
    await triggerStartLogin(target.provider,method,seq,target.remoteOnly);
  }

  async function handleCopyAndOpenDeviceCode(){
    const code=untracked(userCode);
    const url=untracked(linkUrl);
    if(!code && !url)return;
    if(code){
      await copyValue('code',code,url?'已复制设备码，正在打开授权页':'已复制设备码');
    }
    if(url){
      await openLink(url);
    }
  }

  async function handlePasteCode(){
    if(closed || untracked(pasting) || untracked(submitting))return;
    const seq=untracked(openSeq);
    pasting.set(true);
    try{
      const readText=p.readClipboardText??(()=>Clipboard.readText());
      const raw=await readText();
      if(closed || seq!==untracked(openSeq))return;
      const cleaned=sanitizeAuthCode(typeof raw==='string'?raw:'');
      if(!cleaned){
        pushToast('剪贴板为空，请先复制授权码','warning');
        return;
      }
      const target=untracked(activeTarget);
      batch(()=>{
        codeInput.set(cleaned);
        if(untracked(localError))localError.set('');
      });
      if(target)p.store.clearActionError(target.provider);
      hapticSelection();
    }catch(err){
      if(!closed)pushToast('读取剪贴板失败：'+formatAccessError(err),'danger');
    }finally{
      if(!closed && seq===untracked(openSeq))pasting.set(false);
    }
  }

  async function handleSubmitCode(){
    const target=untracked(activeTarget);
    if(!target || untracked(submitting) || untracked(cancelling) || untracked(isOffline))return;
    const seq=untracked(openSeq);
    const cleaned=sanitizeAuthCode(untracked(codeInput));
    if(!cleaned){
      triggerErrorFeedback('请输入授权码',seq);
      return;
    }
    batch(()=>{
      localError.set('');
      hadLoginAttempt.set(true);
    });
    const loginId=untracked(activeSession)?.loginId;
    const res=await p.store.submitCode(target.provider,cleaned,loginId);
    if(closed || seq!==untracked(openSeq))return;
    if(!res.ok){
      if(res.code!=='ABORT_ERR'){
        triggerErrorFeedback(res.error || '授权码验证失败，请检查后重试',seq);
      }
      return;
    }
    const nextStatus=res.snapshot?.providers.find(item=>item.provider===target.provider)??untracked(()=>p.store.provider(target.provider));
    if(nextStatus?.authenticated && !isAuthLoginActive(res.session)){
      if(baseline.seq===seq)baseline.directCompletion=true;
      recordSuccess(nextStatus,seq);
    }
  }

  async function handleCancelLogin(){
    const target=untracked(activeTarget);
    if(!target || untracked(cancelling) || untracked(isOffline))return;
    const seq=untracked(openSeq);
    cancelledByUser.set(true);
    const loginId=untracked(currentLogin)?.loginId;
    const res=await p.store.cancelLogin(target.provider,loginId);
    if(closed || seq!==untracked(openSeq))return;
    if(!res.ok){
      cancelledByUser.set(false);
      if(res.code!=='ABORT_ERR'){
        triggerErrorFeedback(res.error || '取消登录失败，请重试',seq);
      }
      return;
    }
    p.onClose();
  }

  function handleDismiss(){
    clearCopyTimer();
    p.onClose();
  }

  // Start or resume login once per modal open cycle.
  effect(()=>{
    const seq=openSeq();
    const target=activeTarget();
    if(!target || seq===startedOpenSeq)return;
    startedOpenSeq=seq;
    clearCopyTimer();
    lastObservedFailKey='';
    const existingSync=untracked(()=>p.store.loginFor(target.provider));
    resumedLoginId=isAuthLoginActive(existingSync)?(existingSync?.loginId??''):'';
    queueMicrotask(()=>{
      if(closed || seq!==untracked(openSeq))return;
      const liveTarget=untracked(activeTarget);
      if(!liveTarget)return;
      const status=untracked(()=>p.store.provider(liveTarget.provider));
      const existing=untracked(()=>p.store.loginFor(liveTarget.provider));
      baseline={
        seq,
        initialAuthenticated:Boolean(status?.authenticated || liveTarget.switchAccount),
        checkedAt:status?.checkedAt??0,
        accountKey:authAccountFingerprint(status),
        sawServerActiveLogin:isAuthLoginActive(existing),
        directCompletion:false
      };
      p.store.clearActionError(liveTarget.provider);
      if(isAuthLoginActive(existing)){
        resumedLoginId=existing?.loginId??'';
        batch(()=>{
          hadLoginAttempt.set(true);
          if(existing)selectedMethodOverride.set(resolveSessionMethod(existing));
        });
        return;
      }
      if(status?.installed===false || untracked(p.store.unsupported) || untracked(p.store.offline)){
        return;
      }
      if(untracked(()=>p.store.busy(liveTarget.provider)))return;
      const methods=status?.supportedMethods?.length?status.supportedMethods:defaultAuthLoginMethods(liveTarget.provider);
      const method=resolveDefaultAuthLoginMethod(liveTarget.provider,{
        remoteOnly:liveTarget.remoteOnly,
        supportedMethods:methods,
        initialMethod:liveTarget.initialMethod
      });
      void triggerStartLogin(liveTarget.provider,method,seq,liveTarget.remoteOnly);
    });
  });

  // Track server-pushed login updates: auto-open browser URL if arrived async, detect failure or completion.
  effect(()=>{
    const seq=openSeq();
    const target=activeTarget();
    const status=providerStatus();
    const login=currentLogin();
    const attempted=hadLoginAttempt();
    const cancelled=cancelledByUser();
    const done=completedStatus();
    const isBusy=!!busyAction();
    if(!target || done || cancelled)return;

    if(isAuthLoginActive(login)){
      if(baseline.seq===seq)baseline.sawServerActiveLogin=true;
      if(!target.remoteOnly && login?.method==='browser' && sessionLinkUrl(login) && login.loginId!==resumedLoginId){
        const snap=login;
        queueMicrotask(()=>maybeAutoOpenBrowser(snap,seq,target.remoteOnly));
      }
      return;
    }

    if(login?.state==='failed'){
      const msg=(login.error || login.message || '登录失败，请重试').trim();
      const failKey=`${seq}:${login.loginId}:${msg}`;
      if(failKey!==lastObservedFailKey){
        lastObservedFailKey=failKey;
        queueMicrotask(()=>triggerErrorFeedback(msg,seq));
      }
      return;
    }

    if(login?.state==='cancelled')return;
    if(!attempted || isBusy || !status?.authenticated)return;
    const serverActionErr=untracked(()=>p.store.actionError(target.provider));
    if(serverActionErr)return;

    const isCompleted=
      login?.state==='completed'
      || !baseline.initialAuthenticated
      || (baseline.seq===seq && (
        baseline.directCompletion
        || baseline.sawServerActiveLogin
        || authAccountFingerprint(status)!==baseline.accountKey
        || status.checkedAt>baseline.checkedAt
      ));

    if(isCompleted){
      const finalStatus=status;
      queueMicrotask(()=>recordSuccess(finalStatus,seq));
    }
  });

  // Animate Codex userCode arrival with spring.snappy + mobile rigid haptic.
  let lastAnnouncedCode='';
  let codeAnimDirty=false;
  let codeAnimSeq=0;
  effect(()=>{
    const target=displayTarget();
    const code=activeMethod()==='device_code'?userCode():'';
    const key=target && code && !completedStatus()?`${openSeq()}:${code}`:'';
    if(!key){
      lastAnnouncedCode='';
      if(codeAnimDirty){
        const seq=++codeAnimSeq;
        queueMicrotask(()=>{
          if(closed || seq!==codeAnimSeq)return;
          codeAnimDirty=false;
          codeScale.set(1);
          codeOpacity.set(1);
        });
      }
      return;
    }
    if(key===lastAnnouncedCode)return;
    lastAnnouncedCode=key;
    hapticImpact('rigid');
    if(reduceMotion()){
      if(codeAnimDirty){
        const seq=++codeAnimSeq;
        queueMicrotask(()=>{
          if(closed || seq!==codeAnimSeq)return;
          codeAnimDirty=false;
          codeScale.set(1);
          codeOpacity.set(1);
        });
      }
      return;
    }
    const seq=++codeAnimSeq;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(closed || seq!==codeAnimSeq)return;
      codeAnimDirty=true;
      codeScale.set(0.92);
      codeOpacity.set(0);
      anim=Animated.parallel([
        Animated.timing(codeOpacity,{toValue:1,duration:160,easing:'easeOut'}),
        Animated.spring(codeScale,{toValue:1,...spring.snappy})
      ]);
      void anim.start();
    });
    return ()=>{
      if(seq===codeAnimSeq)codeAnimSeq++;
      anim?.stop();
    };
  });

  // Play headShake (280ms) on error unless reduceMotion() is enabled.
  let lastShakeSeq=0;
  let shakeAnimSeq=0;
  effect(()=>{
    const seq=errorSeq();
    const hasErr=!!visibleError();
    if(!seq || !hasErr){
      lastShakeSeq=seq;
      if(errorMotionActive){
        const run=++shakeAnimSeq;
        queueMicrotask(()=>{
          if(closed || run!==shakeAnimSeq || !errorMotionActive)return;
          errorMotionActive=false;
          errorMotion.stop();
          errorMotion.reset();
        });
      }
      return;
    }
    if(seq===lastShakeSeq)return;
    lastShakeSeq=seq;
    if(reduceMotion()){
      if(errorMotionActive){
        const run=++shakeAnimSeq;
        queueMicrotask(()=>{
          if(closed || run!==shakeAnimSeq || !errorMotionActive)return;
          errorMotionActive=false;
          errorMotion.stop();
          errorMotion.reset();
        });
      }
      return;
    }
    const run=++shakeAnimSeq;
    queueMicrotask(()=>{
      if(closed || run!==shakeAnimSeq)return;
      errorMotionActive=true;
      void errorMotion.play(motions.headShake,{duration:280});
    });
    return ()=>{
      if(run===shakeAnimSeq)shakeAnimSeq++;
      if(errorMotionActive){
        errorMotionActive=false;
        queueMicrotask(()=>errorMotion.stop());
      }
    };
  });

  // Tactile pop feedback when copy succeeds.
  let lastCopied=untracked(copiedKind);
  let copyAnimSeq=0;
  effect(()=>{
    const next=copiedKind();
    const justCopied=!!next && next!==lastCopied;
    lastCopied=next;
    if(!justCopied || reduceMotion())return;
    const pop=next==='code'?copyCodePop:copyUrlPop;
    const seq=++copyAnimSeq;
    let anim:CompositeAnimation|null=null;
    let started=false;
    queueMicrotask(()=>{
      if(closed || seq!==copyAnimSeq)return;
      started=true;
      pop.set(0.8);
      anim=Animated.spring(pop,{toValue:1,...spring.tactile});
      void anim.start();
    });
    return ()=>{
      if(seq===copyAnimSeq)copyAnimSeq++;
      anim?.stop();
      if(started)queueMicrotask(()=>{if(!closed)pop.set(1);});
    };
  });

  // Tactile entrance for success checkmark.
  let lastSuccess=Boolean(untracked(completedStatus));
  let successAnimDirty=false;
  let successAnimSeq=0;
  effect(()=>{
    const ok=Boolean(completedStatus());
    const justSucceeded=ok && !lastSuccess;
    lastSuccess=ok;
    if(!justSucceeded || reduceMotion()){
      if(successAnimDirty){
        const seq=++successAnimSeq;
        queueMicrotask(()=>{
          if(closed || seq!==successAnimSeq)return;
          successAnimDirty=false;
          successScale.set(1);
        });
      }
      return;
    }
    const seq=++successAnimSeq;
    let anim:CompositeAnimation|null=null;
    let started=false;
    queueMicrotask(()=>{
      if(closed || seq!==successAnimSeq)return;
      started=true;
      successAnimDirty=true;
      successScale.set(0.78);
      anim=Animated.spring(successScale,{toValue:1,...spring.tactile});
      void anim.start();
    });
    return ()=>{
      if(seq===successAnimSeq)successAnimSeq++;
      anim?.stop();
      if(started){
        successAnimDirty=false;
        queueMicrotask(()=>{if(!closed)successScale.set(1);});
      }
    };
  });

  const primaryAction=computed<PrimaryActionSpec|null>(()=>{
    const target=displayTarget();
    if(!target)return null;

    if(completedStatus()){
      return {
        label:'完成',
        onPress:handleDismiss
      };
    }

    if(isBlocked()){
      return {
        label:'关闭',
        onPress:handleDismiss
      };
    }

    const mode=activeMethod();
    const hasActive=!!activeSession();
    const hasErr=!!visibleError();

    if(!hasActive && hasErr && !starting()){
      return {
        label:mode==='code'?'重新获取授权链接':mode==='device_code'?'重新获取设备码':'重试登录',
        disabled:isOffline(),
        onPress:()=>void handleRetryStart()
      };
    }

    if(mode==='code'){
      return {
        label:'提交授权码',
        busy:submitting(),
        busyLabel:'正在验证授权码',
        disabled:submitting() || starting() || cancelling() || isOffline() || !sanitizeAuthCode(codeInput()),
        onPress:()=>void handleSubmitCode()
      };
    }

    if(mode==='device_code'){
      return {
        label:'复制设备码并打开授权页',
        busy:starting() || copyingKind()==='code',
        busyLabel:starting()?'正在获取设备码':'正在复制',
        disabled:starting() || cancelling() || (!userCode() && !linkUrl()),
        onPress:()=>void handleCopyAndOpenDeviceCode()
      };
    }

    return {
      label:autoOpenedOnce()?'重新打开浏览器':'在浏览器中打开',
      busy:starting(),
      busyLabel:'正在准备链接',
      disabled:starting() || cancelling() || !linkUrl(),
      onPress:()=>void openLink(linkUrl())
    };
  });

  const showCancelLogin=computed(()=>{
    if(!displayTarget() || completedStatus() || isBlocked())return false;
    return Boolean(activeSession() || starting() || submitting());
  });

  function stepCardClass(){
    return sheetMode()
      ? `${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`
      : `rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;
  }

  function stepCardStyle(){
    return sheetMode()?mobileMinimalCardSurface():undefined;
  }

  function mutedSubCardClass(){
    return sheetMode()
      ? 'px-3 py-2'
      : 'rounded-lg bg-sidebar/55 border border-border/70 px-3 py-2';
  }

  function mutedSubCardStyle(){
    return sheetMode()?mobileMinimalCardSurface({tone:'muted',radius:14}):undefined;
  }

  function renderErrorCard(){
    return <If when={visibleError()}>
      {msg=>{
        const isReduced=()=>reduceMotion();
        const showRetry=()=>!activeSession() && !starting() && !isOffline() && !isBlocked();
        return <View testID={isReduced()?'auth-login-error-static':'auth-login-error-shake'}
          style={isReduced()?undefined:errorMotion.style}>
          <View testID="auth-login-error"
            class={sheetMode()
              ? `${layoutSpace.rowPad} ${layoutSpace.inlineGap}`
              : `rounded-[10px] bg-destructive/10 ${layoutSpace.cardPadDesktop} ${layoutSpace.inlineGap}`}
            style={sheetMode()
              ? mobileMinimalCardSurface({tone:'danger',radius:14})
              : {borderRadius:radius.sheet,borderWidth:1,borderColor:color.tintDangerBorder}}>
            <View class={`flex-row items-start ${layoutSpace.inlineGap}`}>
              <View style={{paddingTop:6,flexShrink:0}}><StatusDot tone="danger"/></View>
              <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>
                {msg()}
              </Text>
              <If when={showRetry()}>
                <View style={{flexShrink:0}}>
                  <Action size="sm" touch={touch()} variant="ghost" label="重试" onPress={()=>void handleRetryStart()}/>
                </View>
              </If>
            </View>
          </View>
        </View>;
      }}
    </If>;
  }

  function renderUrlPreview(url:()=>string){
    return <View class={mutedSubCardClass()} style={mutedSubCardStyle()}>
      <Text class={captionClass}
        style={{...codeFont,numberOfLines:1,textOverflow:'ellipsis'}}>
        {url()}
      </Text>
    </View>;
  }

  function renderCopyUrlButton(label='复制链接'){
    const isCopied=()=>copiedKind()==='url';
    const isCopying=()=>copyingKind()==='url';
    return <View style={reduceMotion()?undefined:{transform:[{scale:copyUrlPop}]}}>
      <Action size={sheetMode()?'md':'sm'} touch={touch()} variant="secondary" shape={sheetMode()?'card':'default'}
        leadingIcon={isCopied()?'check':'copy'}
        label={isCopied()?'已复制链接':label}
        busy={isCopying()} busyLabel="复制中"
        disabled={!linkUrl() || starting()}
        onPress={()=>void copyValue('url',linkUrl(),'已复制授权链接')}/>
    </View>;
  }

  function renderBrowserBody(target:()=>LoginModalTarget){
    return <View testID="auth-mode-browser" class={layoutSpace.cardGap}>
      <View class={stepCardClass()} style={stepCardStyle()}>
        <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
          <View style={{flexShrink:0}}>
            <If when={starting() && !activeSession()} else={<StatusDot tone="warning" activity="waiting" intensity="strong"/>}>
              <Spinner size={14} tone="warning"/>
            </If>
          </View>
          <Text accessibilityLiveRegion="polite" class={`flex-1 ${headingClass}`} style={{minWidth:0}}>
            {starting() && !activeSession()?'正在准备授权链接...':'等待浏览器完成授权'}
          </Text>
        </View>
        <Text class={captionClass}>
          {activeSession()?.message
            || (autoOpenedOnce()
              ? `已在默认浏览器中打开 ${authProviderFullLabel(target().provider)} 授权页面，完成后将自动同步账号状态。`
              : `点击下方按钮在默认浏览器中打开 ${authProviderFullLabel(target().provider)} 授权页面，完成后将自动更新。`)}
        </Text>
        <If when={linkUrl()}>
          {url=><View class={layoutSpace.inlineGap}>
            {renderUrlPreview(url)}
            <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`}>
              {renderCopyUrlButton('复制链接')}
            </View>
          </View>}
        </If>
      </View>
      <If when={fallbackMethod()}>
        {next=><View class="items-center">
          <Action size={sheetMode()?'md':'sm'} touch={touch()} centered variant="text"
            label={next()==='device_code'?'无法打开浏览器？改用设备码登录':'无法打开浏览器？改用无浏览器授权码'}
            disabled={starting() || cancelling() || isOffline()}
            onPress={()=>void handleSwitchMethod(next())}/>
        </View>}
      </If>
    </View>;
  }

  function renderDeviceCodeBody(){
    const isCodeCopied=()=>copiedKind()==='code';
    const isCodeCopying=()=>copyingKind()==='code';
    return <View testID="auth-mode-device-code" class={layoutSpace.cardGap}>
      <View class={stepCardClass()} style={stepCardStyle()}>
        <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
          <View style={{flexShrink:0}}>
            <If when={starting() && !userCode()} else={<StatusDot tone="warning" activity="waiting" intensity="strong"/>}>
              <Spinner size={14} tone="warning"/>
            </If>
          </View>
          <Text accessibilityLiveRegion="polite" class={`flex-1 ${headingClass}`} style={{minWidth:0}}>
            {starting() && !userCode()?'正在获取设备码...':'在浏览器中输入以下设备码'}
          </Text>
        </View>
        <Text class={captionClass}>
          {activeSession()?.message || '打开授权页并输入上方设备码，完成后此窗口将自动同步。'}
        </Text>
        <View class={`${mutedSubCardClass()} items-center justify-center py-4`} style={mutedSubCardStyle()}>
          <If when={userCode()} else={
            <View class={`flex-row items-center ${layoutSpace.inlineGap} py-1`}>
              <Spinner size={16} tone="muted"/>
              <Text class={captionClass}>等待生成一次性设备码</Text>
            </View>
          }>
            {code=><View testID="auth-device-code" style={reduceMotion()?undefined:{opacity:codeOpacity,transform:[{scale:codeScale}]}}>
              <Text
                accessibilityLabel={'设备码 '+code()}
                class="text-foreground text-center"
                style={{
                  ...codeFont,
                  ...tabular,
                  fontSize:sheetMode()?28:26,
                  lineHeight:sheetMode()?36:34,
                  fontWeight:600,
                  letterSpacing:3
                }}>
                {code()}
              </Text>
            </View>}
          </If>
        </View>
        <If when={linkUrl()}>
          {url=><Text class={captionClass}
            style={{...codeFont,numberOfLines:1,textOverflow:'ellipsis'}}>
            {url()}
          </Text>}
        </If>
        <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`}>
          <View style={reduceMotion()?undefined:{transform:[{scale:copyCodePop}]}}>
            <Action size={sheetMode()?'md':'sm'} touch={touch()} variant="secondary" shape={sheetMode()?'card':'default'}
              leadingIcon={isCodeCopied()?'check':'copy'}
              label={isCodeCopied()?'已复制设备码':'复制设备码'}
              busy={isCodeCopying()} busyLabel="复制中"
              disabled={!userCode() || starting()}
              onPress={()=>void copyValue('code',userCode(),'已复制设备码')}/>
          </View>
          <Action size={sheetMode()?'md':'sm'} touch={touch()} variant="secondary" shape={sheetMode()?'card':'default'}
            label="打开授权页"
            disabled={!linkUrl() || starting()}
            onPress={()=>void openLink(linkUrl())}/>
        </View>
      </View>
      <If when={canUseBrowser()}>
        <View class="items-center">
          <Action size={sheetMode()?'md':'sm'} touch={touch()} centered variant="text"
            label="改用本机浏览器自动授权"
            disabled={starting() || cancelling() || isOffline()}
            onPress={()=>void handleSwitchMethod('browser')}/>
        </View>
      </If>
    </View>;
  }

  function renderStepBadge(num:string){
    return <View class="w-5 h-5 rounded-full bg-action-soft items-center justify-center" style={{flexShrink:0}}>
      <Text class={`${typeClass.caption} font-semibold text-action-soft-foreground`} style={tabular}>{num}</Text>
    </View>;
  }

  function renderAuthCodeBody(){
    return <View testID="auth-mode-code" class={layoutSpace.cardGap}>
      <View testID="auth-code-step-1" class={stepCardClass()} style={stepCardStyle()}>
        <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
          {renderStepBadge('1')}
          <Text class={`flex-1 ${headingClass}`} style={{minWidth:0}}>打开 Google 授权页</Text>
          <If when={starting() && !linkUrl()}>
            <Spinner size={14} tone="muted"/>
          </If>
        </View>
        <Text class={captionClass}>
          在浏览器中完成 Google 登录授权后，复制页面给出的授权码。
        </Text>
        <If when={linkUrl()}>
          {url=>renderUrlPreview(url)}
        </If>
        <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`}>
          <Action size={sheetMode()?'md':'sm'} touch={touch()} variant="tonal"
            label="打开授权页"
            busy={starting() && !linkUrl()} busyLabel="正在生成链接"
            disabled={!linkUrl() || starting()}
            onPress={()=>void openLink(linkUrl())}/>
          {renderCopyUrlButton('复制链接')}
        </View>
      </View>

      <View testID="auth-code-step-2" class={stepCardClass()} style={stepCardStyle()}>
        <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap} flex-1`} style={{minWidth:0}}>
            {renderStepBadge('2')}
            <Text class={`flex-1 ${headingClass}`} style={{minWidth:0}}>输入授权码</Text>
          </View>
          <Action size="sm" touch={touch()} variant="tonal" leadingIcon="copy"
            label="粘贴"
            hint="从剪贴板粘贴授权码并自动去除空白"
            busy={pasting()} busyLabel="粘贴中"
            disabled={submitting() || cancelling()}
            onPress={()=>void handlePasteCode()}/>
        </View>
        <View testID="auth-code-input-wrap" class={layoutSpace.tightGap}>
          <AppInput
            accessibilityLabel="授权码"
            placeholder="粘贴 Google 返回的授权码"
            value={codeInput()}
            onChange={e=>{
              codeInput.set(e.value);
              if(untracked(localError))localError.set('');
              const target=untracked(activeTarget);
              if(target && untracked(()=>p.store.actionError(target.provider))){
                p.store.clearActionError(target.provider);
              }
            }}
            keyboardType="ascii-capable"
            autoCapitalize="none"
            autoCorrect={false}
            spellCheck={false}
            readonly={submitting() || cancelling()}
            submitBehavior="submit"
            onSubmit={()=>void handleSubmitCode()}
            style={{
              fontFamily:codeFont.fontFamily,
              ...(sheetMode()?{minHeight:mobileTouchSize()??44}:{})
            }}/>
          <Text class={captionClass}>支持一键粘贴自动去除空格与换行，按回车可直接提交。</Text>
        </View>
      </View>

      <If when={canUseBrowser()}>
        <View class="items-center">
          <Action size={sheetMode()?'md':'sm'} touch={touch()} centered variant="text"
            label="改用本机浏览器自动授权"
            disabled={starting() || submitting() || cancelling() || isOffline()}
            onPress={()=>void handleSwitchMethod('browser')}/>
        </View>
      </If>
    </View>;
  }

  function renderSuccessBody(target:()=>LoginModalTarget,status:()=>ProviderAuthStatus){
    const summary=()=>formatAuthAccountSummary(status());
    const modeDetail=()=>formatAuthModeDetail(status());
    const showModeDetail=()=>{
      const detail=modeDetail();
      return Boolean(detail && !summary().toLowerCase().includes(detail.toLowerCase()));
    };
    return <View testID="auth-login-success" class={`${stepCardClass()} items-center py-5`} style={stepCardStyle()}>
      <View style={reduceMotion()?undefined:{transform:[{scale:successScale}]}}>
        <View class="w-12 h-12 rounded-full items-center justify-center"
          style={{
            backgroundColor:color.tintSuccess,
            borderWidth:1,
            borderColor:color.tintSuccessBorder
          }}>
          <Glyph name="check" size={24} tone="success" strokeWidth={2.4}/>
        </View>
      </View>
      <View class={`items-center ${layoutSpace.tightGap}`}>
        <Text accessibilityLiveRegion="polite" class={`${typeClass.title} text-foreground text-center`}>
          {target().switchAccount
            ? `已切换 ${authProviderFullLabel(target().provider)} 账号`
            : `${authProviderFullLabel(target().provider)} 登录成功`}
        </Text>
        <If when={target().machineName}>
          {name=><Text class={`${captionClass} text-center`}>{`已同步至 ${name()}`}</Text>}
        </If>
      </View>
      <View testID="auth-success-account" class={`${mutedSubCardClass()} w-full items-center ${layoutSpace.tightGap} py-3`} style={mutedSubCardStyle()}>
        <Text class={`${typeClass.label} font-semibold text-foreground text-center`} style={{userSelect:'text'}}>
          {summary()}
        </Text>
        <If when={showModeDetail()}>
          <Text class={`${captionClass} text-center`}>{modeDetail()}</Text>
        </If>
      </View>
    </View>;
  }

  function renderBlockedBody(target:()=>LoginModalTarget){
    const title=()=>isNotInstalled()
      ? `${authProviderFullLabel(target().provider)} 未安装`
      : '暂不支持在线登录';
    const description=()=>isNotInstalled()
      ? `请先在${target().machineName || '本机'}安装 ${authProviderFullLabel(target().provider)} 后再进行登录。`
      : '当前目标端版本暂不支持在线账号管理，请升级后重试。';
    return <View testID="auth-login-blocked" class={stepCardClass()} style={stepCardStyle()}>
      <Text class={headingClass}>{title()}</Text>
      <Text class={captionClass}>{description()}</Text>
    </View>;
  }

  function renderMainContent(target:()=>LoginModalTarget){
    return <>
      <If when={target().machineName && !completedStatus()}>
        <View class={`flex-row items-center ${layoutSpace.inlineGap} px-1`}>
          <Text class={captionClass}>
            {target().remoteOnly?`目标主机：${target().machineName} · 远程授权模式`:`目标主机：${target().machineName}`}
          </Text>
        </View>
      </If>

      <If when={isOffline() && !completedStatus()}>
        <View testID="auth-login-offline" class={stepCardClass()} style={stepCardStyle()}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
            <StatusDot tone="warning"/>
            <Text class={`flex-1 ${typeClass.label} text-warning`} style={{minWidth:0}}>
              当前处于离线状态，联网后可继续登录。
            </Text>
          </View>
        </View>
      </If>

      <If when={completedStatus()} else={
        <If when={isBlocked()} else={
          <>
            <If when={activeMethod()==='browser'}>{renderBrowserBody(target)}</If>
            <If when={activeMethod()==='device_code'}>{renderDeviceCodeBody()}</If>
            <If when={activeMethod()==='code'}>{renderAuthCodeBody()}</If>
            {renderErrorCard()}
            <If when={showCancelLogin()}>
              <View class={sheetMode()?'items-center pt-1':''}>
                <Text class={sheetMode()?`${captionClass} text-center`:captionClass}>
                  关闭此窗口不会中断后台授权。
                </Text>
                <If when={sheetMode()}>
                  <View class="pt-1">
                    <Action size="md" touch centered variant="danger-text"
                      label="取消登录"
                      busy={cancelling()} busyLabel="正在取消"
                      disabled={isOffline()}
                      onPress={()=>void handleCancelLogin()}/>
                  </View>
                </If>
              </View>
            </If>
          </>
        }>
          {renderBlockedBody(target)}
        </If>
      }>
        {status=>renderSuccessBody(target,status)}
      </If>
    </>;
  }

  function renderSheetFooter():JSX.Element{
    return <If when={primaryAction()}>
      {action=><View testID="auth-login-footer" class="border-t border-border/60 bg-background px-4 py-3">
        <Action size="lg" touch fullWidth centered variant="primary"
          label={action().label}
          busy={action().busy}
          busyLabel={action().busyLabel}
          disabled={action().disabled}
          onPress={action().onPress}/>
      </View>}
    </If>;
  }

  const label=computed(()=>{
    const t=displayTarget();
    return t?modalHeading(t):'账号登录';
  });

  return <MotionScope active={isOpen}>
    <If when={sheetMode()} else={
      <AppDialog
        open={isOpen()}
        testID={isOpen()?'auth-login-dialog':undefined}
        accessibilityLabel={label()}
        onOpenChange={e=>{if(!e.open)handleDismiss();}}
        onClose={retained.clear}
        cardStyle={{
          width:Math.min(440,Math.max(300,windowSize().width-space.gutter)),
          maxHeight:'86%',
          overflow:'hidden',
          flexDirection:'column'
        }}>
        <If when={displayTarget()}>
          {target=><View testID="auth-login-dialog-content" style={{flexDirection:'column',flexShrink:1,minHeight:0}}>
            <View class="border-b border-border/70 py-2" style={dialogStyles.header}>
              <View class={`flex-1 flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
                <View style={{flexShrink:0}}>
                  <ProviderGlyph provider={target().provider} size={17} tone="default"/>
                </View>
                <Text role="header" accessibilityLevel={2} class="text-foreground"
                  style={{...dialogStyles.title,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {modalHeading(target())}
                </Text>
              </View>
              <IconButton size="sm" touch={false} icon="close" label="关闭登录窗口" onPress={handleDismiss}/>
            </View>

            <AppScroll style={{flexShrink:1,minHeight:0}}>
              <View class="py-4" style={dialogStyles.body}>
                {renderMainContent(target)}
              </View>
            </AppScroll>

            <View testID="auth-login-actions"
              class="flex-row flex-wrap items-center justify-between gap-2 border-t border-border/70 px-5 py-3"
              style={{flexShrink:0}}>
              <View style={{flexShrink:0}}>
                <If when={showCancelLogin()}>
                  <Action variant="danger-text"
                    label="取消登录"
                    busy={cancelling()} busyLabel="正在取消"
                    disabled={isOffline()}
                    onPress={()=>void handleCancelLogin()}/>
                </If>
              </View>
              <View style={{...dialogStyles.actions,paddingTop:0,flexShrink:1}}>
                <If when={primaryAction()}>
                  {action=><Action variant="primary"
                    label={action().label}
                    busy={action().busy}
                    busyLabel={action().busyLabel}
                    disabled={action().disabled}
                    onPress={action().onPress}/>}
                </If>
              </View>
            </View>
          </View>}
        </If>
      </AppDialog>
    }>
      <AppSheet
        side="bottom"
        surface="canvas"
        avoidKeyboard
        detents={APP_SHEET_DETENTS.medium}
        open={isOpen()}
        accessibilityLabel={label()}
        onOpenChange={e=>{if(!e.open)handleDismiss();}}
        onClose={retained.clear}
        footerClass="w-full"
        footerStyle={{flexShrink:0}}
        footer={renderSheetFooter()}>
        <If when={displayTarget()}>
          {target=><View testID="auth-login-sheet" style={{flex:1,flexDirection:'column',minHeight:0}}>
            <AppSheetHeader
              title={modalHeading(target())}
              titleLeading={<ProviderGlyph provider={target().provider} size={17} tone="default"/>}
              closeLabel="关闭登录窗口"
              onClose={handleDismiss}/>
            <AppScroll style={{flex:1,minHeight:0}}>
              <View class={`${layoutSpace.sheetPad} pt-1 ${layoutSpace.cardGap}`}>
                {renderMainContent(target)}
              </View>
            </AppScroll>
          </View>}
        </If>
      </AppSheet>
    </If>
  </MotionScope>;
}
