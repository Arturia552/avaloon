import {batch,cleanup,computed,effect,signal,Storage,untracked} from 'nsh';
import type {CanvasDetail} from '../../shared/canvas';
import {newId} from '../../shared/chat';
import {getNativePetDesktopSensor} from '../../shared/nativeEngines';
import {
  DEFAULT_PET_CONFIG,
  DEFAULT_PET_PROFILE,
  PET_NAME_MAX_CHARS,
  PET_ROUTES,
  PET_TOPIC,
  PET_WHISPER_HISTORY_MAX,
  cyclePetFocusMode,
  isPetFocusMode,
  normalizePetConfig,
  normalizePetFeedResponse,
  normalizePetForageResponse,
  normalizePetProfile,
  normalizePetState,
  normalizePetThinkResponse,
  normalizePetWhisperResponse,
  samePetConfig,
  type PetAvoidZone,
  type PetConfig,
  type PetConfigPatch,
  type PetDesktopSensorSnapshot,
  type PetDiaryEntry,
  type PetFeedKind,
  type PetFocusMode,
  type PetFrameSnapshot,
  type PetGift,
  type PetInteractKind,
  type PetInteractRequest,
  type PetLandmark,
  type PetMood,
  type PetProfile,
  type PetQuoteRef,
  type PetRepoImpression,
  type PetSignalInput,
  type PetSimConfig,
  type PetThinkContext,
  type PetThinkTrigger,
  type PetToyKind,
  type PetToySnapshot,
  type PetWhisperHistoryItem,
  type PetWhisperTurn,
  type PetWispInput,
  type PetWorkspaceKind
} from '../../shared/pet';
import {createPetAudioEngine,type PetSoundCue} from '../../shared/petAudio';
import {createPetSimulation,type PetSimulationAdapter} from '../../shared/petEngine';
import {errorCode,formatAccessError,isAbortError,type RequestFn} from '../../shared/request';
import {taskWorkspace} from '../../shared/tasks';
import type {RepoStore} from './repoStore';
import type {TaskRow} from './repoTypes';

export type PetInteractionTab='whisper'|'gifts'|'diary';

export type PetDigestCanvasKind='markdown'|'chart';

export type PetBubbleKind='thought'|'whisper'|'feed'|'gift'|'alert';

export type PetBubble={
  id:string;
  text:string;
  mood:PetMood;
  kind:PetBubbleKind;
  draftSuggestion?:string|null;
  quoteRef?:PetQuoteRef|null;
  giftId?:string|null;
  createdAt:number;
  expiresAt:number;
};

export type PetNudgeTarget={
  id:string;
  seq:number;
  dx:number;
  dy:number;
};

export type PetMemoryKind='architecture'|'contract'|'decision'|'convention'|'pitfall'|'workflow';

export type PetMemoryPrefill={
  kind?:PetMemoryKind;
  title:string;
  body:string;
  tags?:string[];
  pinned?:boolean;
  sourceLabel?:string;
};

export type PetWispTaskMeta={
  id:string;
  title:string;
  stage:string;
  state:string;
  workspace:PetWorkspaceKind;
  sleeping:boolean;
  error?:string|null;
};

export type PetRetroMilestoneInput={
  root:string;
  requirement:string;
  title:string;
  succeededTasks:number;
  taskCount:number;
  wallMs:number;
};

export type PetBridgeCallbacks={
  onJumpToSource?:(target:{root:string;path:string;line?:number})=>void;
  onJumpToCanvas?:(target:{root:string;canvasId:string;requirement?:string})=>void;
  onJumpToBoardPost?:(target:{root:string;postId:number;requirement?:string})=>void;
  onOpenRepoMemory?:(target:{root:string;memoryId?:string;prefill?:PetMemoryPrefill})=>void;
  onInspectTask?:(target:{root:string;requirement?:string;taskId:string})=>void;
  onFillComposerDraft?:(payload:{text?:string;quoteRef?:PetQuoteRef|null})=>void;
  onOpenSession?:(target:{root:string;requirement?:string})=>void;
};

export type CreatePetStoreOptions={
  request:RequestFn;
  getRequest?:()=>RequestFn;
  repo?:()=>RepoStore|null;
  offline?:()=>boolean;
  isMobile?:boolean;
  reduceMotion?:()=>boolean;
  storage?:Pick<typeof Storage,'getItem'|'setItem'>;
  bridge?:()=>PetBridgeCallbacks|null;
  seed?:number;
};

const FOCUS_MODE_STORAGE_KEY='pet/focus-mode';
const HIDE_IN_CAPTURE_STORAGE_KEY='pet/hide-in-capture';
const EYE_CARE_STORAGE_KEY='pet/eye-care-enabled';
const DIGEST_MARKDOWN_SLUG='pet-repo-digest';
const DIGEST_CHART_SLUG='pet-activity-chart';
const OFFLINE_ERROR='当前处于离线状态，猫灵先在本地静歇陪伴';
const DEFAULT_BUBBLE_MS=7_500;
const AUTO_FORAGE_INTERVAL_MS=12*60*1_000;
const IDLE_NAP_THRESHOLD_MS=180_000;
const LATE_NIGHT_CHECK_MS=60_000;
const EYE_CARE_TICK_MS=30_000;
const EYE_CARE_THRESHOLD_MS=50*60*1_000;
const EYE_CARE_IDLE_RESET_MS=5*60*1_000;
const WATCHDOG_RE=/watchdog|告警|停滞|死锁|阻塞|卡住/i;
const CONTROL_CHAR_RE=/[\u0000-\u001F\u007F]/;

const ACCESSORY_NAMES:Record<string,string>={
  'aurora-collar':'极光项圈',
  'star-pin':'星核耳饰',
  'code-glasses':'极简圆镜',
  'night-cap':'守夜绒帽',
  'constellation-halo':'星轨光环'
};

function isLateNightNow(now=new Date()):boolean{
  const hour=now.getHours();
  return hour>=23 || hour<5;
}

function formatDigestTime(ts:number):string{
  if(!ts || !Number.isFinite(ts))return '';
  const d=new Date(ts);
  const yyyy=d.getFullYear();
  const mm=String(d.getMonth()+1).padStart(2,'0');
  const dd=String(d.getDate()).padStart(2,'0');
  const hh=String(d.getHours()).padStart(2,'0');
  const min=String(d.getMinutes()).padStart(2,'0');
  return `${yyyy}-${mm}-${dd} ${hh}:${min}`;
}

function repoShortName(root:string):string{
  const normalized=root.replace(/[\\/]+$/,'');
  if(!normalized)return '当前仓库';
  const parts=normalized.split(/[\\/]/);
  return parts[parts.length-1] || normalized;
}

function isTransientOfflineError(err:unknown,offlineNow:boolean):boolean{
  if(offlineNow)return true;
  const code=errorCode(err);
  if(code==='ERR_OFFLINE_UNCACHED' || code==='ERR_SESSION_CLOSED')return true;
  const msg=err instanceof Error && err.message?err.message:String(err??'');
  return !code && msg==='离线只读';
}

function wispStateForTask(task:TaskRow):PetWispInput['state']|null{
  if(task.state==='sleeping' || Boolean(task.view?.sleep))return 'sleeping';
  if(task.state==='failed' || Boolean(task.error))return 'error';
  if(task.state==='running' || task.state==='starting' || task.state==='waiting')return 'running';
  return null;
}

function formatShortDuration(ms:number):string{
  if(!Number.isFinite(ms) || ms<=0)return '不足 1 秒';
  const totalSec=Math.max(1,Math.round(ms/1000));
  if(totalSec<60)return `${totalSec} 秒`;
  const mins=Math.floor(totalSec/60);
  const secs=totalSec%60;
  if(mins<60)return secs>0?`${mins} 分 ${secs} 秒`:`${mins} 分钟`;
  const hrs=Math.floor(mins/60);
  const remMins=mins%60;
  return remMins>0?`${hrs} 小时 ${remMins} 分`:`${hrs} 小时`;
}

function memoryKindForGift(gift:PetGift):PetMemoryKind{
  switch(gift.kind){
    case 'contract':return 'contract';
    case 'todo':
    case 'hotspot':return 'pitfall';
    case 'commit':return 'decision';
    default:return 'convention';
  }
}

export function createPetStore(options:CreatePetStoreOptions){
  const fallbackRequest=options.request;
  const storage=options.storage??Storage;
  const isMobile=Boolean(options.isMobile);
  const sim:PetSimulationAdapter=createPetSimulation(options.seed??null);

  const config=signal<PetConfig>({...DEFAULT_PET_CONFIG});
  const profile=signal<PetProfile>({...DEFAULT_PET_PROFILE});
  const impression=signal<PetRepoImpression|null>(null);
  const gifts=signal<PetGift[]>([]);
  const diary=signal<PetDiaryEntry[]>([]);
  const frame=signal<PetFrameSnapshot>(sim.step(0));
  const bubble=signal<PetBubble|null>(null);
  const interactionOpen=signal(false);
  const interactionTab=signal<PetInteractionTab>('whisper');
  const escaped=signal(false);
  const fullscreenDuck=signal(false);
  const hideInCapture=signal(true);
  const eyeCareEnabled=signal(true);
  const nudgeTarget=signal<PetNudgeTarget|null>(null);
  const desktopSensor=signal<PetDesktopSensorSnapshot|null>(null);
  const loading=signal(false);
  const saving=signal(false);
  const thinking=signal(false);
  const foraging=signal(false);
  const exportingCanvas=signal(false);
  const loaded=signal(false);
  const error=signal('');
  const winStreak=signal(0);
  const failStreak=signal(0);
  const isLateNight=signal(isLateNightNow());
  const whisperSeq=signal(0);

  const activeMachineKey=computed(()=>options.repo?.()?.peerId || 'local');
  const activeRequest=computed<RequestFn>(()=>options.repo?.()?.request ?? options.getRequest?.() ?? fallbackRequest);
  const activeRepo=computed(()=>options.repo?.()?.activeRepo()??'');
  const activeRequirement=computed(()=>options.repo?.()?.requirement()??'');
  const whisperScopeKey=computed(()=>`${activeMachineKey()}::${activeRepo() || '__global__'}::${activeRequirement() || '__repo__'}`);
  const isOffline=computed(()=>Boolean(options.offline?.()) || Boolean(options.repo?.()?.disconnected()));
  const reduceMotion=computed(()=>Boolean(options.reduceMotion?.()));
  const focusMode=computed<PetFocusMode>(()=>config().focusMode);
  const enabled=computed(()=>config().enabled);
  const visible=computed(()=>enabled() && focusMode()!=='hidden' && !fullscreenDuck());
  const equippedAccessories=computed<string[]>(()=>profile().equippedAccessories);
  const unackedGifts=computed(()=>gifts().filter(g=>!g.acked));
  const unackedGiftCount=computed(()=>unackedGifts().length);
  const activeToy=computed<PetToySnapshot|null>(()=>frame().toy??null);

  const whisperThreads=new Map<string,PetWhisperTurn[]>();
  const whisperHistory=computed<PetWhisperTurn[]>(()=>{
    whisperSeq();
    return whisperThreads.get(whisperScopeKey())??[];
  });

  const wispMetaById=computed<Map<string,PetWispTaskMeta>>(()=>{
    const map=new Map<string,PetWispTaskMeta>();
    const tasks=options.repo?.()?.enabledSessionTasks()??[];
    for(const task of tasks){
      const sleeping=task.state==='sleeping' || Boolean(task.view?.sleep);
      const sleepReason=task.view?.sleep?.reason?.trim();
      map.set(task.id,{
        id:task.id,
        title:task.spec?.title?.trim() || task.plan_key || task.id,
        stage:sleeping && sleepReason?`休眠：${sleepReason}`:(task.stage || task.state),
        state:task.state,
        workspace:taskWorkspace(task.spec?.workspace),
        sleeping,
        error:task.error??null
      });
    }
    return map;
  });

  const audio=createPetAudioEngine({
    soundEnabled:()=>untracked(config).soundEnabled,
    focusMode:()=>untracked(focusMode),
    enabled:()=>untracked(enabled)
  });

  let closed=false;
  let dirty=true;
  let loadVersion=0;
  let saveSeq=0;
  let nudgeSeq=0;
  let loadController:AbortController|null=null;
  let aiController:AbortController|null=null;
  let stopSubscribe:(()=>void)|null=null;
  let subscribedMachineKey='';
  let bubbleTimer:ReturnType<typeof setTimeout>|undefined;
  let lateNightTimer:ReturnType<typeof setInterval>|undefined;
  let eyeCareTimer:ReturnType<typeof setInterval>|undefined;
  let lastAutoThinkAt=0;
  let lastAutoForageAt=0;
  let lastLocalActivityAt=Date.now();
  let lastEyeCareTickAt=Date.now();
  let focusAccumulatedMs=0;
  let idleNapping=false;
  let confirmedConfig:PetConfig={...DEFAULT_PET_CONFIG};
  const recordedRetroMilestones=new Set<string>();

  let viewportConfig:PetSimConfig={
    viewportWidth:1180,
    viewportHeight:780,
    focusMode:DEFAULT_PET_CONFIG.focusMode,
    reduceMotion:false,
    isMobile,
    safeTop:0,
    safeBottom:0,
    keyboardHeight:0
  };
  const landmarksById=new Map<string,PetLandmark>();
  const avoidZonesById=new Map<string,PetAvoidZone>();

  const prevTaskStates=new Map<string,string>();
  const prevCanvasIds=new Set<string>();
  let prevSessionKey='';
  let prevReqState='';
  let prevMaxBoardPostId=0;
  let prevFailedCount=0;

  // Restore locally persisted focus mode immediately so hidden posture takes effect before RPC returns.
  void storage.getItem(FOCUS_MODE_STORAGE_KEY).then(raw=>{
    if(closed || untracked(loaded))return;
    if(isPetFocusMode(raw)){
      const next={...untracked(config),focusMode:raw};
      confirmedConfig=next;
      config.set(next);
      syncSimConfig();
    }
  }).catch(()=>{});

  // Restore device-local screen capture privacy preference (default true).
  void storage.getItem(HIDE_IN_CAPTURE_STORAGE_KEY).then(raw=>{
    if(closed || raw===null)return;
    if(raw==='0' || raw==='false')hideInCapture.set(false);
    else if(raw==='1' || raw==='true')hideInCapture.set(true);
  }).catch(()=>{});

  // Restore device-local focus eye-care reminder preference (default true).
  void storage.getItem(EYE_CARE_STORAGE_KEY).then(raw=>{
    if(closed || raw===null)return;
    if(raw==='0' || raw==='false')eyeCareEnabled.set(false);
    else if(raw==='1' || raw==='true')eyeCareEnabled.set(true);
  }).catch(()=>{});

  lateNightTimer=setInterval(()=>{
    if(!closed){
      isLateNight.set(isLateNightNow());
    }
  },LATE_NIGHT_CHECK_MS);

  function noteLocalActivity(){
    lastLocalActivityAt=Date.now();
  }

  function readEffectiveIdleMs(now:number):number{
    if(!isMobile){
      const existing=untracked(desktopSensor);
      if(existing && existing.available && untracked(escaped)){
        return Math.max(0,existing.idleMs);
      }
      const sensor=getNativePetDesktopSensor();
      if(sensor){
        try{
          const snap=sensor.poll();
          if(snap && snap.available)return Math.max(0,snap.idleMs);
        }catch{
          // Fall back to local UI interaction timestamp when desktop sensor is unavailable.
        }
      }
    }
    return Math.max(0,now-lastLocalActivityAt);
  }

  eyeCareTimer=setInterval(()=>{
    if(closed)return;
    const now=Date.now();
    // Cap elapsed delta to avoid false triggers right after OS sleep/resume.
    const elapsedMs=Math.min(EYE_CARE_TICK_MS*2,Math.max(0,now-lastEyeCareTickAt));
    lastEyeCareTickAt=now;

    const idleMs=readEffectiveIdleMs(now);
    if(idleMs>=EYE_CARE_IDLE_RESET_MS){
      focusAccumulatedMs=0;
      return;
    }
    if(
      !untracked(eyeCareEnabled)
      || !untracked(enabled)
      || untracked(focusMode)!=='active'
      || untracked(fullscreenDuck)
    ){
      return;
    }
    focusAccumulatedMs+=elapsedMs;
    if(focusAccumulatedMs>=EYE_CARE_THRESHOLD_MS){
      focusAccumulatedMs=0;
      sim.applySignal({kind:'ai_intent',pose:'stretch',mood:'affectionate',hold:4500});
      showBubble({
        text:'已经连续专注满 50 分钟啦，和我一起伸个懒腰，远眺放松一下眼睛吧。',
        mood:'affectionate',
        kind:'thought'
      },11_000);
    }
  },EYE_CARE_TICK_MS);

  function setHideInCapture(next:boolean){
    const resolved=Boolean(next);
    if(untracked(hideInCapture)===resolved)return;
    hideInCapture.set(resolved);
    void storage.setItem(HIDE_IN_CAPTURE_STORAGE_KEY,resolved?'1':'0').catch(()=>{});
  }

  function setEyeCareEnabled(next:boolean){
    const resolved=Boolean(next);
    if(untracked(eyeCareEnabled)===resolved)return;
    eyeCareEnabled.set(resolved);
    if(!resolved)focusAccumulatedMs=0;
    else lastEyeCareTickAt=Date.now();
    void storage.setItem(EYE_CARE_STORAGE_KEY,resolved?'1':'0').catch(()=>{});
  }

  function previewSound(cue:PetSoundCue='gift'):Promise<boolean>{
    return audio.preview(cue);
  }

  function syncSimConfig(){
    const cfg=untracked(config);
    const effectiveMode:PetFocusMode=!cfg.enabled || untracked(fullscreenDuck)?'hidden':cfg.focusMode;
    sim.configure({
      ...viewportConfig,
      focusMode:effectiveMode,
      reduceMotion:untracked(reduceMotion),
      isMobile
    });
  }

  function flushLandmarks(){
    sim.setLandmarks(Array.from(landmarksById.values()));
  }

  function flushAvoidZones(){
    sim.setAvoidZones(Array.from(avoidZonesById.values()));
  }

  function showBubble(next:Omit<PetBubble,'id'|'createdAt'|'expiresAt'>,durationMs=DEFAULT_BUBBLE_MS){
    if(closed)return;
    const mode=untracked(focusMode);
    if(mode==='hidden')return;
    if(mode==='edge' && next.kind==='thought')return;
    if(bubbleTimer!==undefined){
      clearTimeout(bubbleTimer);
      bubbleTimer=undefined;
    }
    const now=Date.now();
    const item:PetBubble={
      ...next,
      id:newId(),
      createdAt:now,
      expiresAt:now+durationMs
    };
    bubble.set(item);
    bubbleTimer=setTimeout(()=>{
      bubbleTimer=undefined;
      if(!closed && untracked(bubble)?.id===item.id){
        bubble.set(null);
      }
    },durationMs);
  }

  function dismissBubble(){
    if(bubbleTimer!==undefined){
      clearTimeout(bubbleTimer);
      bubbleTimer=undefined;
    }
    bubble.set(null);
  }

  function triggerNudge(id:string,dx=4,dy=-2){
    if(closed || untracked(reduceMotion) || !untracked(visible))return;
    nudgeTarget.set({id,seq:++nudgeSeq,dx,dy});
  }

  async function load(force=false):Promise<void>{
    if(closed)return;
    const offlineNow=untracked(isOffline);
    if(offlineNow && !isMobile){
      dirty=true;
      return;
    }
    if(!force && untracked(loaded) && !dirty)return;
    const myVersion=++loadVersion;
    const reqMachineKey=untracked(activeMachineKey);
    const req=untracked(activeRequest);
    if(loadController){
      loadController.abort();
      loadController=null;
    }
    const controller=new AbortController();
    loadController=controller;
    loading.set(true);
    try{
      const root=untracked(activeRepo);
      const raw=await req<unknown>(
        PET_ROUTES.state,
        root?{root}:{},
        {signal:controller.signal}
      );
      if(closed || myVersion!==loadVersion || controller.signal.aborted || untracked(activeMachineKey)!==reqMachineKey)return;
      const parsed=normalizePetState(raw);
      if(!parsed)return;
      confirmedConfig=parsed.config;
      dirty=untracked(isOffline);
      batch(()=>{
        if(!samePetConfig(untracked(config),parsed.config))config.set(parsed.config);
        profile.set(parsed.profile);
        impression.set(parsed.impression);
        gifts.set(parsed.gifts);
        diary.set(parsed.diary);
        loaded.set(true);
        error.set('');
      });
      void storage.setItem(FOCUS_MODE_STORAGE_KEY,parsed.config.focusMode).catch(()=>{});
      syncSimConfig();
    }catch(err){
      if(closed || myVersion!==loadVersion || controller.signal.aborted || isAbortError(err) || untracked(activeMachineKey)!==reqMachineKey)return;
      if(isTransientOfflineError(err,untracked(isOffline))){
        dirty=true;
        return;
      }
      error.set(formatAccessError(err,'读取猫灵状态失败') || '读取猫灵状态失败');
    }finally{
      if(loadController===controller)loadController=null;
      if(!closed && myVersion===loadVersion)loading.set(false);
    }
  }

  async function configure(patch:PetConfigPatch):Promise<boolean>{
    if(closed)return false;
    const prev=untracked(config);
    const next:PetConfig={
      enabled:patch.enabled!==undefined?patch.enabled:prev.enabled,
      focusMode:patch.focusMode!==undefined?patch.focusMode:prev.focusMode,
      soundEnabled:patch.soundEnabled!==undefined?patch.soundEnabled:prev.soundEnabled,
      autoEscapeOnTray:patch.autoEscapeOnTray!==undefined?patch.autoEscapeOnTray:prev.autoEscapeOnTray,
      model:patch.model!==undefined?patch.model:prev.model,
      cooldownSec:patch.cooldownSec!==undefined?patch.cooldownSec:prev.cooldownSec,
      hourlyLimit:patch.hourlyLimit!==undefined?patch.hourlyLimit:prev.hourlyLimit,
      dailyLimit:patch.dailyLimit!==undefined?patch.dailyLimit:prev.dailyLimit
    };
    if(patch.focusMode!==undefined){
      void storage.setItem(FOCUS_MODE_STORAGE_KEY,next.focusMode).catch(()=>{});
      if(next.focusMode==='hidden')dismissBubble();
    }
    if(untracked(isOffline)){
      config.set(next);
      syncSimConfig();
      error.set(OFFLINE_ERROR);
      return false;
    }
    const mySave=++saveSeq;
    const reqMachineKey=untracked(activeMachineKey);
    const req=untracked(activeRequest);
    batch(()=>{
      if(!samePetConfig(prev,next))config.set(next);
      saving.set(true);
      error.set('');
    });
    syncSimConfig();
    try{
      const raw=await req<unknown>(PET_ROUTES.configure,patch);
      if(closed || mySave!==saveSeq || untracked(activeMachineKey)!==reqMachineKey)return false;
      const resolved=normalizePetConfig(raw)??next;
      confirmedConfig=resolved;
      dirty=false;
      batch(()=>{
        if(!samePetConfig(untracked(config),resolved))config.set(resolved);
        loaded.set(true);
        error.set('');
      });
      syncSimConfig();
      return true;
    }catch(err){
      if(closed || mySave!==saveSeq || isAbortError(err) || untracked(activeMachineKey)!==reqMachineKey)return false;
      batch(()=>{
        if(!samePetConfig(untracked(config),confirmedConfig))config.set(confirmedConfig);
        error.set(isTransientOfflineError(err,untracked(isOffline))
          ? OFFLINE_ERROR
          : (formatAccessError(err,'保存猫灵配置失败') || '保存猫灵配置失败'));
      });
      syncSimConfig();
      return false;
    }finally{
      if(!closed && mySave===saveSeq)saving.set(false);
    }
  }

  async function submitInteract(
    kind:PetInteractKind,
    extra?:Omit<PetInteractRequest,'kind'|'root'>,
    reportError=false,
    rootOverride?:string
  ):Promise<boolean>{
    if(closed || untracked(isOffline)){
      if(reportError)error.set(OFFLINE_ERROR);
      return false;
    }
    const reqMachineKey=untracked(activeMachineKey);
    const req=untracked(activeRequest);
    const root=(rootOverride??untracked(activeRepo)).trim();
    const body:PetInteractRequest={
      kind,
      ...(root?{root}:{}),
      ...(root && extra?.requirement?{requirement:extra.requirement}:{}),
      ...(extra?.giftId?{giftId:extra.giftId}:{}),
      ...(extra?.diaryId?{diaryId:extra.diaryId}:{}),
      ...(extra?.focusMode?{focusMode:extra.focusMode}:{}),
      ...(extra?.name!==undefined?{name:extra.name}:{}),
      ...(extra?.accessories!==undefined?{accessories:extra.accessories}:{}),
      ...(extra?.milestoneKey?{milestoneKey:extra.milestoneKey}:{}),
      ...(extra?.text!==undefined?{text:extra.text}:{}),
      ...(extra?.mood?{mood:extra.mood}:{})
    };
    try{
      const raw=await req<unknown>(PET_ROUTES.interact,body);
      if(closed || !raw || typeof raw!=='object' || untracked(activeMachineKey)!==reqMachineKey)return false;
      const rec=raw as Record<string,unknown>;
      if('config' in rec && 'profile' in rec){
        const parsed=normalizePetState(raw);
        if(parsed){
          confirmedConfig=parsed.config;
          batch(()=>{
            if(!samePetConfig(untracked(config),parsed.config))config.set(parsed.config);
            profile.set(parsed.profile);
            if('impression' in rec)impression.set(parsed.impression);
            if(Array.isArray(rec.gifts))gifts.set(parsed.gifts);
            if(Array.isArray(rec.diary))diary.set(parsed.diary);
            if(reportError)error.set('');
          });
          syncSimConfig();
          return true;
        }
      }
      if(rec.profile)profile.set(normalizePetProfile(rec.profile,untracked(config)));
      if(rec.config){
        const cfg=normalizePetConfig(rec.config);
        if(cfg){
          confirmedConfig=cfg;
          if(!samePetConfig(untracked(config),cfg))config.set(cfg);
        }
      }
      if(reportError)error.set('');
      return true;
    }catch(err){
      if(closed || isAbortError(err) || untracked(activeMachineKey)!==reqMachineKey)return false;
      if(reportError){
        error.set(isTransientOfflineError(err,untracked(isOffline))
          ? OFFLINE_ERROR
          : (formatAccessError(err,'猫灵互动保存失败') || '猫灵互动保存失败'));
      }
      return false;
    }
  }

  function sendInteract(kind:PetInteractKind,extra?:Omit<PetInteractRequest,'kind'|'root'>){
    void submitInteract(kind,extra,false);
  }

  async function renamePet(rawName:string):Promise<boolean>{
    const trimmed=rawName.trim();
    const charLen=[...trimmed].length;
    if(charLen<1 || charLen>PET_NAME_MAX_CHARS || CONTROL_CHAR_RE.test(trimmed)){
      error.set(`猫灵名字需为 1-${PET_NAME_MAX_CHARS} 个字符且不含控制字符`);
      return false;
    }
    const prev=untracked(profile);
    if(prev.name===trimmed){
      error.set('');
      return true;
    }
    if(untracked(isOffline)){
      error.set(OFFLINE_ERROR);
      return false;
    }
    const reqMachineKey=untracked(activeMachineKey);
    profile.set({...prev,name:trimmed});
    const ok=await submitInteract('rename',{name:trimmed},true);
    if(!ok && !closed && untracked(activeMachineKey)===reqMachineKey){
      profile.set(prev);
    }
    return ok;
  }

  async function equipAccessories(nextAccessories:readonly string[]):Promise<boolean>{
    const prev=untracked(profile);
    const unlocked=new Set(prev.accessories);
    const cleaned:string[]=[];
    for(const item of nextAccessories){
      const id=item.trim();
      if(id && unlocked.has(id) && !cleaned.includes(id)){
        cleaned.push(id);
      }
    }
    if(
      cleaned.length===prev.equippedAccessories.length
      && cleaned.every((id,idx)=>prev.equippedAccessories[idx]===id)
    ){
      return true;
    }
    if(untracked(isOffline)){
      error.set(OFFLINE_ERROR);
      return false;
    }
    const reqMachineKey=untracked(activeMachineKey);
    profile.set({
      ...prev,
      equippedAccessories:cleaned,
      activeAccessory:cleaned[0]??null
    });
    const ok=await submitInteract('equip',{accessories:cleaned},true);
    if(!ok && !closed && untracked(activeMachineKey)===reqMachineKey){
      profile.set(prev);
    }
    return ok;
  }

  async function toggleAccessory(accessoryId:string):Promise<boolean>{
    const prev=untracked(profile);
    if(!prev.accessories.includes(accessoryId))return false;
    const current=prev.equippedAccessories;
    const next=current.includes(accessoryId)
      ? current.filter(id=>id!==accessoryId)
      : [...current,accessoryId];
    return equipAccessories(next);
  }

  async function deleteGift(giftId:string):Promise<boolean>{
    const prev=untracked(gifts);
    if(!prev.some(g=>g.id===giftId))return true;
    if(untracked(isOffline)){
      error.set(OFFLINE_ERROR);
      return false;
    }
    const reqMachineKey=untracked(activeMachineKey);
    gifts.set(prev.filter(g=>g.id!==giftId));
    const ok=await submitInteract('gift_delete',{giftId},true);
    if(!ok && !closed && untracked(activeMachineKey)===reqMachineKey){
      gifts.set(prev);
    }
    return ok;
  }

  async function clearAckedGifts():Promise<boolean>{
    const prev=untracked(gifts);
    if(!prev.some(g=>g.acked))return true;
    if(untracked(isOffline)){
      error.set(OFFLINE_ERROR);
      return false;
    }
    const reqMachineKey=untracked(activeMachineKey);
    gifts.set(prev.filter(g=>!g.acked));
    const ok=await submitInteract('gifts_clear_acked',undefined,true);
    if(!ok && !closed && untracked(activeMachineKey)===reqMachineKey){
      gifts.set(prev);
    }
    return ok;
  }

  async function deleteDiaryEntry(diaryId:string):Promise<boolean>{
    const prev=untracked(diary);
    if(!prev.some(d=>d.id===diaryId))return true;
    if(untracked(isOffline)){
      error.set(OFFLINE_ERROR);
      return false;
    }
    const reqMachineKey=untracked(activeMachineKey);
    diary.set(prev.filter(d=>d.id!==diaryId));
    const ok=await submitInteract('diary_delete',{diaryId},true);
    if(!ok && !closed && untracked(activeMachineKey)===reqMachineKey){
      diary.set(prev);
    }
    return ok;
  }

  async function exportDigestToCanvas(kind:PetDigestCanvasKind):Promise<CanvasDetail|null>{
    if(closed || untracked(exportingCanvas))return null;
    const repoStore=options.repo?.();
    const root=untracked(activeRepo);
    const rid=untracked(activeRequirement);
    if(untracked(isOffline)){
      error.set(OFFLINE_ERROR);
      return null;
    }
    if(!repoStore || !root || !rid){
      error.set('请先打开一个仓库会话再导出猫灵画布');
      return null;
    }

    const prof=untracked(profile);
    const imp=untracked(impression);
    const giftList=untracked(gifts);
    const diaryList=untracked(diary);
    const req=repoStore.selectedRequirement();
    const tasks=repoStore.enabledSessionTasks();
    const canvasCount=repoStore.canvases().length;
    const wins=untracked(winStreak);
    const fails=untracked(failStreak);
    const lateNight=isLateNightNow();
    const repoName=repoShortName(root);
    const pct=(v:number)=>Math.round(Math.max(0,Math.min(1,v))*100);

    const reqMachineKey=untracked(activeMachineKey);
    exportingCanvas.set(true);
    error.set('');
    try{
      let slug:string;
      let title:string;
      let content:string;
      let changeNote:string;

      if(kind==='markdown'){
        slug=DIGEST_MARKDOWN_SLUG;
        title=`${prof.name} · ${repoName} 体检周报`;
        changeNote='由共生猫灵导出的只读仓库体检周报';
        const equippedLabels=prof.equippedAccessories.length
          ? prof.equippedAccessories.map(id=>ACCESSORY_NAMES[id]??id).join('、')
          : '未穿戴';
        const quirkLine=prof.quirks.length?prof.quirks.join(' · '):'仍在养成中';
        const recentGifts=giftList.slice(0,8).map(g=>{
          const loc=g.filePath?(g.line?` (${g.filePath}:${g.line})`:` (${g.filePath})`):'';
          const status=g.acked?'已读':'未读';
          return `- **[${g.kind}] ${g.title}**${loc} · ${status}\n  ${g.note}`;
        });
        const recentDiary=diaryList.slice(0,8).map(d=>{
          const when=formatDigestTime(d.createdAt);
          return `- \`${when || '近期'}\` [${d.mood}] ${d.text}`;
        });
        content=[
          `# ${prof.name} 的仓库体检周报`,
          '',
          `> 严格只读汇总 · 生成时间：${formatDigestTime(Date.now())}${lateNight?'（深夜守望）':''}`,
          '',
          '## 领地与会话脉搏',
          `- **仓库**：\`${repoName}\`${imp?.languageHint?`（主语言：${imp.languageHint}）`:''}`,
          `- **当前会话**：${req?.goal || rid}（状态：${req?.state || 'draft'}，活跃任务 ${tasks.length} 项，画布 ${canvasCount} 份）`,
          `- **领地熟悉度**：${imp?.familiarity??0}% · 连胜 ${wins} / 连续告警 ${fails}`,
          `- **领地印象**：${imp?.summary || '正在熟悉本仓库的目录结构与代码节奏。'}`,
          '',
          '## 猫灵档案',
          `- **羁绊与阶段**：羁绊 ${prof.bond} · 第 ${prof.stage} 阶`,
          `- **性格四维**：好奇心 ${pct(prof.traits.curiosity)}% · 顽皮度 ${pct(prof.traits.playfulness)}% · 工程专注 ${pct(prof.traits.diligence)}% · 亲密羁绊 ${pct(prof.traits.affection)}%`,
          `- **当前穿戴配饰**：${equippedLabels}`,
          `- **养成怪癖**：${quirkLine}`,
          '',
          '## 最近叼回纸条',
          ...(recentGifts.length?recentGifts:['- 暂无纸条，随时可派猫灵去仓库溜达寻宝。']),
          '',
          '## 最近猫灵手账',
          ...(recentDiary.length?recentDiary:['- 手账本还是空的，等待更多协作与互动记录。'])
        ].join('\n');
      }else{
        slug=DIGEST_CHART_SLUG;
        title=`${prof.name} · 羁绊与领地活跃脉冲`;
        changeNote='由共生猫灵导出的性格与领地活跃度图表';
        const unackedCount=giftList.filter(g=>!g.acked).length;
        const chartSpec={
          chartType:'bar',
          title:`${prof.name} · 性格与领地脉冲`,
          subtitle:`羁绊 ${prof.bond} · 第 ${prof.stage} 阶 · ${repoName}${imp?.languageHint?` (${imp.languageHint})`:''}`,
          xField:'metric',
          yField:'score',
          data:[
            {metric:'好奇心',score:pct(prof.traits.curiosity)},
            {metric:'顽皮度',score:pct(prof.traits.playfulness)},
            {metric:'工程专注',score:pct(prof.traits.diligence)},
            {metric:'亲密羁绊',score:pct(prof.traits.affection)},
            {metric:'领地熟悉',score:Math.min(100,imp?.familiarity??0)},
            {metric:'纸条储备',score:Math.min(100,giftList.length*5)},
            {metric:'未读纸条',score:Math.min(100,unackedCount*10)},
            {metric:'手账沉淀',score:Math.min(100,Math.round((diaryList.length/30)*100))},
            {metric:'交付连胜',score:Math.min(100,wins*20)}
          ]
        };
        content=JSON.stringify(chartSpec,null,2);
      }

      const detail=await repoStore.canvas.save({
        slug,
        title,
        kind,
        content,
        changeNote
      });
      if(closed || !detail || untracked(activeMachineKey)!==reqMachineKey)return null;
      repoStore.openCanvasInspector(detail.id);
      sim.applySignal({kind:'board_pulse'});
      void audio.play('gift');
      showBubble({
        text:kind==='markdown'
          ? '已将只读仓库体检周报导出到当前会话画布。'
          : '已将性格与领地活跃图表导出到当前会话画布。',
        mood:'proud',
        kind:'thought'
      },6500);
      return detail;
    }catch(err){
      if(!closed && !isAbortError(err) && untracked(activeMachineKey)===reqMachineKey){
        error.set(formatAccessError(err,'导出猫灵画布失败') || '导出猫灵画布失败');
      }
      return null;
    }finally{
      if(!closed)exportingCanvas.set(false);
    }
  }

  function setFocusMode(mode:PetFocusMode){
    void configure({focusMode:mode});
  }

  function cycleFocusMode():PetFocusMode{
    const next=cyclePetFocusMode(untracked(focusMode));
    setFocusMode(next);
    return next;
  }

  function startAiRequest():AbortController{
    if(aiController){
      aiController.abort();
      aiController=null;
    }
    const controller=new AbortController();
    aiController=controller;
    return controller;
  }

  async function cancelAi():Promise<void>{
    if(aiController){
      aiController.abort();
      aiController=null;
    }
    thinking.set(false);
    foraging.set(false);
    if(closed || untracked(isOffline))return;
    try{
      const req=untracked(activeRequest);
      await req<unknown>(PET_ROUTES.cancel,{});
    }catch{
      // Ignore cancel errors.
    }
  }

  async function think(trigger:PetThinkTrigger,context?:PetThinkContext,manual=false):Promise<void>{
    if(closed || !untracked(enabled))return;
    if(untracked(isOffline)){
      if(manual){
        showBubble({text:OFFLINE_ERROR,mood:'sleepy',kind:'thought'},4500);
      }
      return;
    }
    const cfg=untracked(config);
    const now=Date.now();
    if(!manual){
      if(cfg.focusMode!=='active' || untracked(thinking) || untracked(foraging))return;
      const minGapMs=Math.max(10_000,cfg.cooldownSec*1000);
      if(now-lastAutoThinkAt<minGapMs)return;
      const q=untracked(profile).quota;
      if(q.cooldownRemainingSec>0 || (q.hourlyLimit>0 && q.hourlyUsed>=q.hourlyLimit) || (q.dailyLimit>0 && q.dailyUsed>=q.dailyLimit)){
        return;
      }
      lastAutoThinkAt=now;
    }
    const reqMachineKey=untracked(activeMachineKey);
    const req=untracked(activeRequest);
    const controller=startAiRequest();
    thinking.set(true);
    try{
      const root=untracked(activeRepo);
      const reqId=untracked(activeRequirement);
      const canvasCount=options.repo?.()?.canvases().length??0;
      const languageHint=untracked(impression)?.languageHint || undefined;
      const mergedContext:PetThinkContext={
        winStreak:untracked(winStreak),
        failStreak:untracked(failStreak),
        canvasCount,
        isLateNight:isLateNightNow(),
        ...(languageHint?{languageHint}:{}),
        ...(context??{})
      };
      const raw=await req<unknown>(
        PET_ROUTES.think,
        {
          ...(root?{root}:{}),
          ...(root && reqId?{requirement:reqId}:{}),
          trigger,
          context:mergedContext
        },
        {signal:controller.signal}
      );
      if(closed || controller.signal.aborted || untracked(activeMachineKey)!==reqMachineKey)return;
      const res=normalizePetThinkResponse(raw);
      if(!res)return;
      sim.applySignal({
        kind:'ai_intent',
        mood:res.mood,
        morph:res.morph,
        pose:res.action
      });
      if(res.bubble){
        showBubble({
          text:res.bubble,
          mood:res.mood,
          kind:trigger==='watchdog'?'alert':'thought'
        });
      }
      if(res.diaryEntry){
        const entry:PetDiaryEntry={
          id:newId(),
          root:root || null,
          mood:res.mood,
          text:res.diaryEntry,
          createdAt:Date.now()
        };
        diary.set([entry,...untracked(diary)].slice(0,30));
      }
    }catch(err){
      if(closed || controller.signal.aborted || isAbortError(err) || untracked(activeMachineKey)!==reqMachineKey)return;
      if(!isTransientOfflineError(err,untracked(isOffline)) && manual){
        error.set(formatAccessError(err,'猫灵思考暂时失败') || '猫灵思考暂时失败');
      }
    }finally{
      if(aiController===controller){
        aiController=null;
        if(!closed)thinking.set(false);
      }
    }
  }

  async function forage(manual=false):Promise<PetGift|null>{
    if(closed || !untracked(enabled))return null;
    if(manual)noteLocalActivity();
    const root=untracked(activeRepo);
    if(!root)return null;
    if(untracked(isOffline)){
      if(manual){
        showBubble({text:'离线状态下无法翻阅 PC 仓库，联网后我再去寻宝。',mood:'sleepy',kind:'thought'},5000);
      }
      return null;
    }
    if(!manual){
      if(untracked(focusMode)!=='active' || untracked(thinking) || untracked(foraging))return null;
      const now=Date.now();
      if(now-lastAutoForageAt<AUTO_FORAGE_INTERVAL_MS)return null;
      lastAutoForageAt=now;
    }
    sim.applySignal({kind:'forage_start'});
    const reqMachineKey=untracked(activeMachineKey);
    const req=untracked(activeRequest);
    const controller=startAiRequest();
    foraging.set(true);
    try{
      const reqId=untracked(activeRequirement);
      const raw=await req<unknown>(
        PET_ROUTES.forage,
        {root,manual,...(reqId?{requirement:reqId}:{})},
        {signal:controller.signal}
      );
      if(closed || controller.signal.aborted || untracked(activeMachineKey)!==reqMachineKey)return null;
      const res=normalizePetForageResponse(raw);
      if(!res.gift){
        if(manual){
          showBubble({text:'去仓库转了一圈，这次没翻到新纸条。',mood:'curious',kind:'thought'},5000);
        }
        return null;
      }
      const nextGifts=[res.gift,...untracked(gifts).filter(g=>g.id!==res.gift!.id)].slice(0,20);
      gifts.set(nextGifts);
      sim.applySignal({kind:'forage_return'});
      void audio.play('gift');
      showBubble({
        text:`叼回一张纸条：${res.gift.title}`,
        mood:'proud',
        kind:'gift',
        giftId:res.gift.id
      },9000);
      return res.gift;
    }catch(err){
      if(closed || controller.signal.aborted || isAbortError(err) || untracked(activeMachineKey)!==reqMachineKey)return null;
      if(manual && !isTransientOfflineError(err,untracked(isOffline))){
        error.set(formatAccessError(err,'猫灵仓库探险失败') || '猫灵仓库探险失败');
      }
      return null;
    }finally{
      if(aiController===controller){
        aiController=null;
        if(!closed)foraging.set(false);
      }
    }
  }

  function appendWhisperTurn(scopeKey:string,turn:PetWhisperTurn){
    const prev=whisperThreads.get(scopeKey)??[];
    const next=[...prev,turn];
    whisperThreads.set(
      scopeKey,
      next.length>PET_WHISPER_HISTORY_MAX?next.slice(next.length-PET_WHISPER_HISTORY_MAX):next
    );
    whisperSeq.update(n=>n+1);
  }

  function clearWhisperHistory(){
    const key=untracked(whisperScopeKey);
    if(whisperThreads.delete(key)){
      whisperSeq.update(n=>n+1);
    }
  }

  async function whisper(text:string):Promise<string|null>{
    const trimmed=text.trim();
    if(closed || !trimmed)return null;
    noteLocalActivity();
    const scopeKey=untracked(whisperScopeKey);
    const priorHistory:PetWhisperHistoryItem[]=(whisperThreads.get(scopeKey)??[])
      .slice(-PET_WHISPER_HISTORY_MAX)
      .map(t=>({role:t.role,text:t.text}));
    appendWhisperTurn(scopeKey,{
      id:newId(),
      role:'user',
      text:trimmed,
      createdAt:Date.now()
    });
    if(untracked(isOffline)){
      const fallback='现在处于离线模式，我先记住你的悄悄话，连回 PC 后再细聊。';
      appendWhisperTurn(scopeKey,{
        id:newId(),
        role:'pet',
        text:fallback,
        mood:'affectionate',
        createdAt:Date.now()
      });
      sim.applySignal({kind:'pet'});
      showBubble({text:fallback,mood:'affectionate',kind:'whisper'},6000);
      return fallback;
    }
    const reqMachineKey=untracked(activeMachineKey);
    const req=untracked(activeRequest);
    const controller=startAiRequest();
    thinking.set(true);
    error.set('');
    try{
      const root=untracked(activeRepo);
      const reqId=untracked(activeRequirement);
      const raw=await req<unknown>(
        PET_ROUTES.whisper,
        {
          ...(root?{root}:{}),
          ...(root && reqId?{requirement:reqId}:{}),
          text:trimmed,
          ...(priorHistory.length?{history:priorHistory}:{})
        },
        {signal:controller.signal}
      );
      if(closed || controller.signal.aborted || untracked(activeMachineKey)!==reqMachineKey)return null;
      const res=normalizePetWhisperResponse(raw);
      if(!res)return null;
      appendWhisperTurn(scopeKey,{
        id:newId(),
        role:'pet',
        text:res.reply,
        mood:res.mood,
        draftSuggestion:res.draftSuggestion??null,
        quoteRef:res.quoteRef??null,
        createdAt:Date.now()
      });
      sim.applySignal({kind:'ai_intent',mood:res.mood,pose:res.action});
      showBubble({
        text:res.reply,
        mood:res.mood,
        kind:'whisper',
        draftSuggestion:res.draftSuggestion,
        quoteRef:res.quoteRef
      },9500);
      return res.reply;
    }catch(err){
      if(closed || controller.signal.aborted || isAbortError(err) || untracked(activeMachineKey)!==reqMachineKey)return null;
      error.set(formatAccessError(err,'耳语速聊失败') || '耳语速聊失败');
      return null;
    }finally{
      if(aiController===controller){
        aiController=null;
        if(!closed)thinking.set(false);
      }
    }
  }

  async function feed(payload:{
    kind:PetFeedKind;
    content:string;
    filePath?:string;
    lineStart?:number;
    lineEnd?:number;
  }):Promise<void>{
    const content=payload.content.trim();
    if(closed || !content)return;
    noteLocalActivity();
    sim.applySignal({kind:'feed'});
    void audio.play('chirp');
    if(untracked(isOffline)){
      showBubble({text:'嚼嚼嚼，离线也收到这份投喂啦。',mood:'affectionate',kind:'feed'},5500);
      return;
    }
    const reqMachineKey=untracked(activeMachineKey);
    const req=untracked(activeRequest);
    const controller=startAiRequest();
    thinking.set(true);
    error.set('');
    try{
      const root=untracked(activeRepo);
      const reqId=untracked(activeRequirement);
      const raw=await req<unknown>(
        PET_ROUTES.feed,
        {
          ...(root?{root}:{}),
          ...(root && reqId?{requirement:reqId}:{}),
          kind:payload.kind,
          content:content.slice(0,4000),
          ...(payload.filePath?{filePath:payload.filePath}:{}),
          ...(payload.lineStart?{lineStart:payload.lineStart}:{}),
          ...(payload.lineEnd?{lineEnd:payload.lineEnd}:{})
        },
        {signal:controller.signal}
      );
      if(closed || controller.signal.aborted || untracked(activeMachineKey)!==reqMachineKey)return;
      const res=normalizePetFeedResponse(raw);
      if(!res)return;
      sim.applySignal({kind:'ai_intent',mood:res.mood,pose:'celebrate'});
      showBubble({
        text:res.bubble,
        mood:res.mood,
        kind:'feed',
        draftSuggestion:res.draftSuggestion,
        quoteRef:res.quoteRef
      },9500);
    }catch(err){
      if(closed || controller.signal.aborted || isAbortError(err) || untracked(activeMachineKey)!==reqMachineKey)return;
      error.set(formatAccessError(err,'投喂互动失败') || '投喂互动失败');
    }finally{
      if(aiController===controller){
        aiController=null;
        if(!closed)thinking.set(false);
      }
    }
  }

  function ackGift(giftId:string){
    const current=untracked(gifts);
    const target=current.find(g=>g.id===giftId);
    if(!target || target.acked)return;
    gifts.set(current.map(g=>g.id===giftId?{...g,acked:true}:g));
    sendInteract('gift_ack',{giftId});
  }

  function jumpToGift(gift:PetGift){
    ackGift(gift.id);
    const bridge=options.bridge?.();
    if(!bridge)return;
    const root=gift.root || untracked(activeRepo);
    const targetKind=gift.targetKind??(gift.filePath?'source':null);
    if(targetKind==='source'){
      const path=gift.filePath || gift.targetId || '';
      if(path && bridge.onJumpToSource){
        bridge.onJumpToSource({root,path,line:gift.line??undefined});
        return;
      }
    }else if(targetKind==='canvas'){
      if(gift.targetId && bridge.onJumpToCanvas){
        bridge.onJumpToCanvas({
          root,
          canvasId:gift.targetId,
          ...(gift.targetRequirement?{requirement:gift.targetRequirement}:{})
        });
        return;
      }
    }else if(targetKind==='board'){
      const postId=gift.targetId?Number(gift.targetId):NaN;
      if(Number.isFinite(postId) && postId>0 && bridge.onJumpToBoardPost){
        bridge.onJumpToBoardPost({
          root,
          postId:Math.trunc(postId),
          ...(gift.targetRequirement?{requirement:gift.targetRequirement}:{})
        });
        return;
      }
    }else if(targetKind==='memory'){
      if(bridge.onOpenRepoMemory){
        bridge.onOpenRepoMemory({
          root,
          ...(gift.targetId?{memoryId:gift.targetId}:{})
        });
        return;
      }
    }
    if(root && bridge.onOpenSession){
      bridge.onOpenSession({
        root,
        ...(gift.targetRequirement?{requirement:gift.targetRequirement}:{})
      });
    }
  }

  function promoteGiftToMemory(gift:PetGift){
    ackGift(gift.id);
    const bridge=options.bridge?.();
    if(!bridge?.onOpenRepoMemory)return;
    const root=gift.root || untracked(activeRepo);
    if(!root)return;
    const lines:string[]=[gift.note.trim()];
    if(gift.filePath){
      lines.push('',`相关位置：\`${gift.line?`${gift.filePath}:${gift.line}`:gift.filePath}\``);
    }
    if(gift.quoteText && gift.quoteText.trim() && gift.quoteText.trim()!==gift.note.trim()){
      lines.push('',`> ${gift.quoteText.trim().replace(/\r?\n/g,'\n> ')}`);
    }
    const prefill:PetMemoryPrefill={
      kind:memoryKindForGift(gift),
      title:gift.title.trim() || '猫灵发现摘录',
      body:lines.join('\n').trim(),
      tags:['pet-gift',gift.kind],
      pinned:false,
      sourceLabel:`猫灵纸条 · ${gift.title}`
    };
    // Strictly read-only: only opens RepoMemoryDialog in prefilled create mode for human confirmation.
    bridge.onOpenRepoMemory({root,prefill});
  }

  async function recordRetroMilestone(input:PetRetroMilestoneInput):Promise<boolean>{
    if(closed || untracked(isOffline) || !untracked(enabled))return false;
    const reqId=input.requirement.trim();
    const root=input.root.trim() || untracked(activeRepo);
    if(!reqId || !root)return false;
    const milestoneKey=`retro:${reqId}`;
    const dedupKey=`${untracked(activeMachineKey)}::${milestoneKey}`;
    if(recordedRetroMilestones.has(dedupKey))return true;
    const shortTitle=input.title.trim().slice(0,28) || '本次会话';
    const dur=formatShortDuration(input.wallMs);
    const taskPart=input.taskCount>0
      ? `，${input.succeededTasks}/${input.taskCount} 项任务收官`
      : '';
    const text=`完成「${shortTitle}」复盘${taskPart}，用时 ${dur}。`;
    const ok=await submitInteract(
      'diary_milestone',
      {
        requirement:reqId,
        milestoneKey,
        text,
        mood:'proud'
      },
      false,
      root
    );
    if(ok && !closed){
      recordedRetroMilestones.add(dedupKey);
    }
    return ok;
  }

  function inspectWispTask(taskId:string){
    const trimmed=taskId.trim();
    if(!trimmed)return;
    const bridge=options.bridge?.();
    if(!bridge?.onInspectTask)return;
    const root=untracked(activeRepo);
    const reqId=untracked(activeRequirement);
    bridge.onInspectTask({
      root,
      ...(reqId?{requirement:reqId}:{}),
      taskId:trimmed
    });
  }

  function startToy(kind:PetToyKind,pos?:{x:number;y:number}){
    if(closed || !untracked(enabled) || untracked(reduceMotion))return;
    noteLocalActivity();
    sim.applySignal({
      kind:'toy_start',
      pose:kind,
      ...(pos?{targetX:pos.x,targetY:pos.y}:{})
    });
    void audio.play('chirp');
  }

  function moveToy(x:number,y:number){
    if(closed || !untracked(enabled))return;
    noteLocalActivity();
    sim.applySignal({kind:'toy_move',targetX:x,targetY:y});
  }

  function tossToy(impulseX:number,impulseY:number,pos?:{x:number;y:number}){
    if(closed || !untracked(enabled))return;
    noteLocalActivity();
    sim.applySignal({
      kind:'toy_toss',
      impulseX,
      impulseY,
      ...(pos?{targetX:pos.x,targetY:pos.y}:{})
    });
    void audio.play('chirp');
  }

  function stopToy(){
    sim.applySignal({kind:'toy_stop'});
  }

  function quoteGiftToComposer(gift:PetGift){
    ackGift(gift.id);
    const bridge=options.bridge?.();
    if(!bridge?.onFillComposerDraft)return;
    const quoteRef:PetQuoteRef|null=gift.filePath
      ? {
        path:gift.filePath,
        lineStart:gift.line??null,
        lineEnd:gift.line??null,
        text:gift.quoteText || gift.note,
        label:`猫灵纸条: ${gift.title}`
      }
      : null;
    bridge.onFillComposerDraft({
      text:quoteRef?undefined:`[猫灵纸条] ${gift.title}: ${gift.note}`,
      quoteRef
    });
  }

  function applyBubbleDraft(targetBubble=untracked(bubble)){
    if(!targetBubble)return;
    const bridge=options.bridge?.();
    if(!bridge?.onFillComposerDraft)return;
    if(!targetBubble.draftSuggestion && !targetBubble.quoteRef)return;
    bridge.onFillComposerDraft({
      text:targetBubble.draftSuggestion??undefined,
      quoteRef:targetBubble.quoteRef??null
    });
    dismissBubble();
  }

  function pet(){
    noteLocalActivity();
    sim.applySignal({kind:'pet'});
    void audio.play('purr');
    sendInteract('pet');
  }

  function poke(){
    noteLocalActivity();
    sim.applySignal({kind:'poke'});
    void audio.play('chirp');
    sendInteract('poke');
  }

  function startDrag(x:number,y:number){
    noteLocalActivity();
    sim.applySignal({kind:'drag_start',targetX:x,targetY:y});
    sendInteract('drag');
  }

  function moveDrag(x:number,y:number){
    sim.applySignal({kind:'drag_move',targetX:x,targetY:y});
  }

  function toss(impulseX:number,impulseY:number){
    sim.applySignal({kind:'toss',impulseX,impulseY});
  }

  function configureViewport(opts:Partial<PetSimConfig>){
    viewportConfig={
      ...viewportConfig,
      ...opts,
      focusMode:opts.focusMode??untracked(focusMode),
      reduceMotion:opts.reduceMotion??untracked(reduceMotion),
      isMobile:opts.isMobile??isMobile
    };
    syncSimConfig();
  }

  function registerLandmark(landmark:PetLandmark){
    landmarksById.set(landmark.id,landmark);
    flushLandmarks();
  }

  function unregisterLandmark(id:string){
    if(landmarksById.delete(id))flushLandmarks();
  }

  function setLandmarks(rects:PetLandmark[]){
    landmarksById.clear();
    for(const rect of rects)landmarksById.set(rect.id,rect);
    flushLandmarks();
  }

  function registerAvoidZone(id:string,zone:PetAvoidZone){
    avoidZonesById.set(id,zone);
    flushAvoidZones();
  }

  function unregisterAvoidZone(id:string){
    if(avoidZonesById.delete(id))flushAvoidZones();
  }

  function setAvoidZones(rects:PetAvoidZone[]){
    avoidZonesById.clear();
    rects.forEach((zone,idx)=>avoidZonesById.set(`zone-${idx}`,zone));
    flushAvoidZones();
  }

  function setPointer(x:number,y:number,active:boolean){
    if(active)noteLocalActivity();
    sim.setPointer(x,y,active);
  }

  function signalEngine(event:PetSignalInput){
    sim.applySignal(event);
  }

  function step(dtMs:number):PetFrameSnapshot{
    const raw=sim.step(dtMs);
    const next=untracked(isLateNight) && raw.auraKind==='none'
      ? {...raw,auraKind:'night' as const,auraIntensity:Math.max(raw.auraIntensity,0.36)}
      : raw;
    frame.set(next);
    return next;
  }

  function pollDesktopSensor():PetDesktopSensorSnapshot|null{
    const sensor=getNativePetDesktopSensor();
    if(!sensor)return null;
    try{
      const snap=sensor.poll();
      desktopSensor.set(snap);
      if(!snap.available)return snap;

      if(untracked(fullscreenDuck)!==snap.fullscreenActive){
        fullscreenDuck.set(snap.fullscreenActive);
        syncSimConfig();
      }

      if(snap.idleMs>=IDLE_NAP_THRESHOLD_MS && !idleNapping){
        idleNapping=true;
        sim.applySignal({kind:'ai_intent',mood:'sleepy',pose:'nap',hold:12_000});
      }else if(snap.idleMs<30_000 && idleNapping){
        idleNapping=false;
        sim.applySignal({kind:'poke',hold:1000});
      }
      return snap;
    }catch{
      return null;
    }
  }

  function setEscaped(next:boolean){
    if(untracked(escaped)===next)return;
    escaped.set(next);
    flushLandmarks();
  }

  function onTopicChange(topic:string){
    if(closed)return;
    if(topic===PET_TOPIC || topic==='*'){
      dirty=true;
      void load(true);
    }
  }

  // Dynamically bind to the active federated machine's RPC transport and pet change topic.
  effect(()=>{
    const machineKey=activeMachineKey();
    const req=activeRequest();
    untracked(()=>{
      stopSubscribe?.();
      stopSubscribe=null;
      if(typeof req.subscribe==='function'){
        stopSubscribe=req.subscribe(topic=>{
          if(closed || untracked(activeMachineKey)!==machineKey)return;
          onTopicChange(topic);
        });
      }
      if(subscribedMachineKey && subscribedMachineKey!==machineKey){
        loadVersion++;
        saveSeq++;
        loadController?.abort();
        loadController=null;
        aiController?.abort();
        aiController=null;
        dismissBubble();
        sim.applySignal({kind:'toy_stop'});
        dirty=true;
        batch(()=>{
          loading.set(false);
          saving.set(false);
          thinking.set(false);
          foraging.set(false);
          loaded.set(false);
          impression.set(null);
          gifts.set([]);
          diary.set([]);
          error.set('');
          winStreak.set(0);
          failStreak.set(0);
        });
        if(!untracked(isOffline) || isMobile){
          void load(true);
        }
      }
      subscribedMachineKey=machineKey;
    });
  });

  function openInteraction(tab?:PetInteractionTab){
    if(tab)interactionTab.set(tab);
    interactionOpen.set(true);
  }

  function closeInteraction(){
    interactionOpen.set(false);
    unregisterAvoidZone('pet-sheet');
  }

  // Sync focus posture and reduced-motion changes into simulation engine.
  effect(()=>{
    void config();
    void reduceMotion();
    void fullscreenDuck();
    untracked(syncSimConfig);
  });

  // React to repo switching, machine switching, and online/offline transitions.
  effect(()=>{
    const machineKey=activeMachineKey();
    const root=activeRepo();
    const offline=isOffline();
    untracked(()=>{
      if(untracked(impression)?.root && untracked(impression)?.root!==root){
        impression.set(null);
      }
      if(offline){
        dirty=true;
        sim.applySignal({kind:'rest_offline'});
        if(isMobile)void load(true);
        return;
      }
      dirty=true;
      void load(true).then(()=>{
        if(
          closed
          || !root
          || untracked(activeMachineKey)!==machineKey
          || untracked(activeRepo)!==root
          || untracked(isOffline)
        )return;
        if(!untracked(enabled) || untracked(focusMode)!=='active' || untracked(foraging))return;
        const last=untracked(impression)?.lastForageAt??0;
        if(Date.now()-last>AUTO_FORAGE_INTERVAL_MS){
          void forage(false);
        }
      });
    });
  });

  // Observe active workbench tasks, board posts, canvases, watchdog alerts, and delivery milestones.
  effect(()=>{
    const repoStore=options.repo?.();
    if(!repoStore)return;
    const machineKey=repoStore.peerId || 'local';
    const root=repoStore.activeRepo();
    const req=repoStore.selectedRequirement();
    const tasks=repoStore.enabledSessionTasks();
    const posts=repoStore.boardPosts();
    const canvases=repoStore.canvases();
    untracked(()=>{
      const sessionKey=`${machineKey}::${root}::${req?.id??''}`;
      if(sessionKey!==prevSessionKey){
        prevSessionKey=sessionKey;
        prevTaskStates.clear();
        prevCanvasIds.clear();
        for(const canvasItem of canvases)prevCanvasIds.add(canvasItem.id);
        prevReqState=req?.state??'';
        prevMaxBoardPostId=posts.reduce((m,p)=>Math.max(m,p.id),0);
        prevFailedCount=tasks.reduce((sum,t)=>sum+(t.view?.failedCommandCount??0),0);
      }

      let sawNewCanvas=false;
      for(const canvasItem of canvases){
        if(!prevCanvasIds.has(canvasItem.id)){
          prevCanvasIds.add(canvasItem.id);
          sawNewCanvas=true;
        }
      }

      const wisps:PetWispInput[]=[];
      let activeCount=0;
      let sleepingCount=0;
      let newlyDone=false;
      let newlyFailed=false;
      let totalFailed=0;

      for(const task of tasks){
        const prevState=prevTaskStates.get(task.id);
        prevTaskStates.set(task.id,task.state);
        totalFailed+=task.view?.failedCommandCount??0;
        const ws=wispStateForTask(task);
        if(ws){
          wisps.push({id:task.id,workspace:taskWorkspace(task.spec?.workspace),state:ws});
          if(ws==='running')activeCount++;
          else if(ws==='sleeping')sleepingCount++;
          else if(ws==='error' && prevState!=='failed')newlyFailed=true;
        }else if(prevState && (prevState==='running' || prevState==='sleeping')
          && (task.state==='artifact_ready' || task.state==='completed')){
          wisps.push({id:task.id,workspace:taskWorkspace(task.spec?.workspace),state:'done'});
          newlyDone=true;
        }
      }
      sim.setSwarm(wisps);

      // Detect newly published board posts and Watchdog escalations.
      let maxPostId=prevMaxBoardPostId;
      let sawBoardPulse=false;
      let sawWatchdog=false;
      for(const post of posts){
        if(post.id>prevMaxBoardPostId){
          sawBoardPulse=true;
          if(post.id>maxPostId)maxPostId=post.id;
          if(post.kind==='blocker' || (post.authorKind==='system' && WATCHDOG_RE.test(post.body))){
            sawWatchdog=true;
          }
        }
      }
      prevMaxBoardPostId=maxPostId;

      let failedThisTick=false;
      if(sawWatchdog){
        failedThisTick=true;
        failStreak.update(n=>n+1);
        winStreak.set(0);
        sim.applySignal({kind:'watchdog'});
        void audio.play('alert');
        triggerNudge('inspector',5,-2);
        void think('watchdog',{
          activeTasks:activeCount,
          sleepingTasks:sleepingCount,
          canvasCount:canvases.length
        });
      }else if(sawBoardPulse || sawNewCanvas){
        sim.applySignal({kind:'board_pulse'});
      }

      if(newlyFailed || totalFailed-prevFailedCount>=2){
        if(!failedThisTick){
          failedThisTick=true;
          failStreak.update(n=>n+1);
          winStreak.set(0);
        }
        sim.applySignal({kind:'verify_fail'});
        void audio.play('alert');
        triggerNudge('candidate-card',4,0);
        void think('verify_fail',{
          activeTasks:activeCount,
          sleepingTasks:sleepingCount,
          failedChecks:totalFailed,
          canvasCount:canvases.length
        });
      }
      prevFailedCount=totalFailed;

      const reqState=req?.state??'';
      const delivered=reqState!==prevReqState
        && (reqState==='merged' || reqState==='applied' || reqState==='completed' || reqState==='artifact_ready');
      prevReqState=reqState;

      if(delivered){
        if(!failedThisTick){
          winStreak.update(n=>n+1);
          failStreak.set(0);
        }
        sim.applySignal({kind:'delivery'});
        void audio.play('celebrate');
        triggerNudge('candidate-card',0,-4);
        void think('delivery',{
          activeTasks:activeCount,
          sleepingTasks:sleepingCount,
          canvasCount:canvases.length,
          summary:req?.goal
        });
      }else if(newlyDone){
        if(!failedThisTick){
          winStreak.update(n=>n+1);
          failStreak.set(0);
        }
        void think('task_done',{
          activeTasks:activeCount,
          sleepingTasks:sleepingCount,
          canvasCount:canvases.length
        });
      }
    });
  });

  function dispose(){
    if(closed)return;
    closed=true;
    stopSubscribe?.();
    stopSubscribe=null;
    if(bubbleTimer!==undefined){
      clearTimeout(bubbleTimer);
      bubbleTimer=undefined;
    }
    if(lateNightTimer!==undefined){
      clearInterval(lateNightTimer);
      lateNightTimer=undefined;
    }
    if(eyeCareTimer!==undefined){
      clearInterval(eyeCareTimer);
      eyeCareTimer=undefined;
    }
    loadController?.abort();
    loadController=null;
    aiController?.abort();
    aiController=null;
    audio.dispose();
    sim.dispose();
  }
  cleanup(dispose);

  return {
    nativeBacked:sim.nativeBacked,
    audioAvailable:audio.available,
    config,profile,equippedAccessories,impression,gifts,unackedGifts,unackedGiftCount,diary,
    frame,activeToy,bubble,whisperHistory,wispMetaById,
    interactionOpen,interactionTab,escaped,fullscreenDuck,hideInCapture,eyeCareEnabled,nudgeTarget,desktopSensor,
    winStreak,failStreak,isLateNight,
    loading,saving,thinking,foraging,exportingCanvas,loaded,error,
    activeMachineKey,activeRepo,activeRequirement,offline:isOffline,reduceMotion,focusMode,enabled,visible,
    load,onTopicChange,configure,setFocusMode,cycleFocusMode,setEscaped,setHideInCapture,setEyeCareEnabled,previewSound,
    renamePet,equipAccessories,toggleAccessory,deleteGift,clearAckedGifts,deleteDiaryEntry,exportDigestToCanvas,
    configureViewport,registerLandmark,unregisterLandmark,setLandmarks,
    registerAvoidZone,unregisterAvoidZone,setAvoidZones,setPointer,
    signalEngine,step,pollDesktopSensor,triggerNudge,
    pet,poke,startDrag,moveDrag,toss,
    startToy,moveToy,tossToy,stopToy,
    whisper,clearWhisperHistory,feed,forage,think,ackGift,cancelAi,
    dismissBubble,openInteraction,closeInteraction,
    jumpToGift,promoteGiftToMemory,quoteGiftToComposer,applyBubbleDraft,
    inspectWispTask,recordRetroMilestone,
    dispose
  };
}

export type PetStore=ReturnType<typeof createPetStore>;
