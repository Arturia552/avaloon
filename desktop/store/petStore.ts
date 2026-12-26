import {batch,cleanup,computed,effect,signal,Storage,untracked} from 'nsh';
import {newId} from '../../shared/chat';
import {getNativePetDesktopSensor} from '../../shared/nativeEngines';
import {
  DEFAULT_PET_CONFIG,
  DEFAULT_PET_PROFILE,
  PET_ROUTES,
  PET_TOPIC,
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
  type PetLandmark,
  type PetMood,
  type PetProfile,
  type PetQuoteRef,
  type PetRepoImpression,
  type PetSignalInput,
  type PetSimConfig,
  type PetThinkContext,
  type PetThinkTrigger,
  type PetWispInput
} from '../../shared/pet';
import {createPetSimulation,type PetSimulationAdapter} from '../../shared/petEngine';
import {errorCode,formatAccessError,isAbortError,type RequestFn} from '../../shared/request';
import {taskWorkspace} from '../../shared/tasks';
import type {RepoStore} from './repoStore';
import type {TaskRow} from './repoTypes';

export type PetInteractionTab='whisper'|'gifts'|'diary';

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

export type PetBridgeCallbacks={
  onJumpToSource?:(target:{root:string;path:string;line?:number})=>void;
  onFillComposerDraft?:(payload:{text?:string;quoteRef?:PetQuoteRef|null})=>void;
  onOpenSession?:(target:{root:string;requirement?:string})=>void;
};

export type CreatePetStoreOptions={
  request:RequestFn;
  repo?:()=>RepoStore|null;
  offline?:()=>boolean;
  isMobile?:boolean;
  reduceMotion?:()=>boolean;
  storage?:Pick<typeof Storage,'getItem'|'setItem'>;
  bridge?:()=>PetBridgeCallbacks|null;
  seed?:number;
};

const FOCUS_MODE_STORAGE_KEY='pet/focus-mode';
const OFFLINE_ERROR='当前处于离线状态，猫灵先在本地静歇陪伴';
const DEFAULT_BUBBLE_MS=7_500;
const AUTO_FORAGE_INTERVAL_MS=12*60*1_000;
const IDLE_NAP_THRESHOLD_MS=180_000;
const WATCHDOG_RE=/watchdog|告警|停滞|死锁|阻塞|卡住/i;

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

export function createPetStore(options:CreatePetStoreOptions){
  const {request}=options;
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
  const nudgeTarget=signal<PetNudgeTarget|null>(null);
  const desktopSensor=signal<PetDesktopSensorSnapshot|null>(null);
  const loading=signal(false);
  const saving=signal(false);
  const thinking=signal(false);
  const foraging=signal(false);
  const loaded=signal(false);
  const error=signal('');

  const activeRepo=computed(()=>options.repo?.()?.activeRepo()??'');
  const activeRequirement=computed(()=>options.repo?.()?.requirement()??'');
  const isOffline=computed(()=>Boolean(options.offline?.()) || Boolean(options.repo?.()?.disconnected()));
  const reduceMotion=computed(()=>Boolean(options.reduceMotion?.()));
  const focusMode=computed<PetFocusMode>(()=>config().focusMode);
  const enabled=computed(()=>config().enabled);
  const visible=computed(()=>enabled() && focusMode()!=='hidden' && !fullscreenDuck());
  const unackedGifts=computed(()=>gifts().filter(g=>!g.acked));
  const unackedGiftCount=computed(()=>unackedGifts().length);

  let closed=false;
  let dirty=true;
  let loadVersion=0;
  let saveSeq=0;
  let nudgeSeq=0;
  let loadController:AbortController|null=null;
  let aiController:AbortController|null=null;
  let stopSubscribe:(()=>void)|null=null;
  let bubbleTimer:ReturnType<typeof setTimeout>|undefined;
  let lastAutoThinkAt=0;
  let lastAutoForageAt=0;
  let idleNapping=false;
  let confirmedConfig:PetConfig={...DEFAULT_PET_CONFIG};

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
  let externalWindowLandmark:PetLandmark|null=null;

  const prevTaskStates=new Map<string,string>();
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
    const list=Array.from(landmarksById.values());
    if(untracked(escaped) && externalWindowLandmark){
      list.push(externalWindowLandmark);
    }
    sim.setLandmarks(list);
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
    if(untracked(isOffline)){
      dirty=true;
      return;
    }
    if(!force && untracked(loaded) && !dirty)return;
    const myVersion=++loadVersion;
    if(loadController){
      loadController.abort();
      loadController=null;
    }
    const controller=new AbortController();
    loadController=controller;
    loading.set(true);
    try{
      const root=untracked(activeRepo);
      const raw=await request<unknown>(
        PET_ROUTES.state,
        root?{root}:{},
        {signal:controller.signal}
      );
      if(closed || myVersion!==loadVersion || controller.signal.aborted)return;
      const parsed=normalizePetState(raw);
      if(!parsed)return;
      confirmedConfig=parsed.config;
      dirty=false;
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
      if(closed || myVersion!==loadVersion || controller.signal.aborted || isAbortError(err))return;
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
    batch(()=>{
      if(!samePetConfig(prev,next))config.set(next);
      saving.set(true);
      error.set('');
    });
    syncSimConfig();
    try{
      const raw=await request<unknown>(PET_ROUTES.configure,patch);
      if(closed || mySave!==saveSeq)return false;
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
      if(closed || mySave!==saveSeq || isAbortError(err))return false;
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

  function sendInteract(kind:PetInteractKind,extra?:{giftId?:string;focusMode?:PetFocusMode}){
    if(closed || untracked(isOffline))return;
    const root=untracked(activeRepo);
    const body={
      kind,
      ...(root?{root}:{}),
      ...(extra?.giftId?{giftId:extra.giftId}:{}),
      ...(extra?.focusMode?{focusMode:extra.focusMode}:{})
    };
    void request<unknown>(PET_ROUTES.interact,body).then(raw=>{
      if(closed || !raw || typeof raw!=='object')return;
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
          });
          syncSimConfig();
          return;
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
    }).catch(()=>{});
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
      await request<unknown>(PET_ROUTES.cancel,{});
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
    const controller=startAiRequest();
    thinking.set(true);
    try{
      const root=untracked(activeRepo);
      const reqId=untracked(activeRequirement);
      const raw=await request<unknown>(
        PET_ROUTES.think,
        {
          ...(root?{root}:{}),
          ...(root && reqId?{requirement:reqId}:{}),
          trigger,
          ...(context?{context}:{})
        },
        {signal:controller.signal}
      );
      if(closed || controller.signal.aborted)return;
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
      if(closed || controller.signal.aborted || isAbortError(err))return;
      if(!isTransientOfflineError(err,untracked(isOffline)) && manual){
        error.set(formatAccessError(err,'猫灵思考暂时失败') || '猫灵思考暂时失败');
      }
    }finally{
      if(aiController===controller)aiController=null;
      if(!closed)thinking.set(false);
    }
  }

  async function forage(manual=false):Promise<PetGift|null>{
    if(closed || !untracked(enabled))return null;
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
    const controller=startAiRequest();
    foraging.set(true);
    try{
      const reqId=untracked(activeRequirement);
      const raw=await request<unknown>(
        PET_ROUTES.forage,
        {root,manual,...(reqId?{requirement:reqId}:{})},
        {signal:controller.signal}
      );
      if(closed || controller.signal.aborted)return null;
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
      showBubble({
        text:`叼回一张纸条：${res.gift.title}`,
        mood:'proud',
        kind:'gift',
        giftId:res.gift.id
      },9000);
      return res.gift;
    }catch(err){
      if(closed || controller.signal.aborted || isAbortError(err))return null;
      if(manual && !isTransientOfflineError(err,untracked(isOffline))){
        error.set(formatAccessError(err,'猫灵仓库探险失败') || '猫灵仓库探险失败');
      }
      return null;
    }finally{
      if(aiController===controller)aiController=null;
      if(!closed)foraging.set(false);
    }
  }

  async function whisper(text:string):Promise<string|null>{
    const trimmed=text.trim();
    if(closed || !trimmed)return null;
    if(untracked(isOffline)){
      const fallback='现在处于离线模式，我先记住你的悄悄话，连回 PC 后再细聊。';
      sim.applySignal({kind:'pet'});
      showBubble({text:fallback,mood:'affectionate',kind:'whisper'},6000);
      return fallback;
    }
    const controller=startAiRequest();
    thinking.set(true);
    error.set('');
    try{
      const root=untracked(activeRepo);
      const reqId=untracked(activeRequirement);
      const raw=await request<unknown>(
        PET_ROUTES.whisper,
        {
          ...(root?{root}:{}),
          ...(root && reqId?{requirement:reqId}:{}),
          text:trimmed
        },
        {signal:controller.signal}
      );
      if(closed || controller.signal.aborted)return null;
      const res=normalizePetWhisperResponse(raw);
      if(!res)return null;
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
      if(closed || controller.signal.aborted || isAbortError(err))return null;
      error.set(formatAccessError(err,'耳语速聊失败') || '耳语速聊失败');
      return null;
    }finally{
      if(aiController===controller)aiController=null;
      if(!closed)thinking.set(false);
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
    sim.applySignal({kind:'feed'});
    if(untracked(isOffline)){
      showBubble({text:'嚼嚼嚼，离线也收到这份投喂啦。',mood:'affectionate',kind:'feed'},5500);
      return;
    }
    const controller=startAiRequest();
    thinking.set(true);
    error.set('');
    try{
      const root=untracked(activeRepo);
      const reqId=untracked(activeRequirement);
      const raw=await request<unknown>(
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
      if(closed || controller.signal.aborted)return;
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
      if(closed || controller.signal.aborted || isAbortError(err))return;
      error.set(formatAccessError(err,'投喂互动失败') || '投喂互动失败');
    }finally{
      if(aiController===controller)aiController=null;
      if(!closed)thinking.set(false);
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
    if(gift.filePath && bridge.onJumpToSource){
      bridge.onJumpToSource({root,path:gift.filePath,line:gift.line??undefined});
      return;
    }
    if(root && bridge.onOpenSession){
      bridge.onOpenSession({root});
    }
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
    sim.applySignal({kind:'pet'});
    sendInteract('pet');
  }

  function poke(){
    sim.applySignal({kind:'poke'});
    sendInteract('poke');
  }

  function startDrag(x:number,y:number){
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
    sim.setPointer(x,y,active);
  }

  function signalEngine(event:PetSignalInput){
    sim.applySignal(event);
  }

  function step(dtMs:number):PetFrameSnapshot{
    const next=sim.step(dtMs);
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

      if(untracked(escaped)){
        sim.setPointer(snap.cursorX,snap.cursorY,true);
        const fg=snap.foregroundWindow;
        const nextExternal:PetLandmark|null=fg && !fg.isOwnProcess && !fg.minimized && fg.width>=160
          ? {id:'external-window',kind:'external-window',x:fg.x,y:fg.y,width:fg.width,height:fg.height}
          : null;
        const changed=(externalWindowLandmark?.x!==nextExternal?.x)
          || (externalWindowLandmark?.y!==nextExternal?.y)
          || (externalWindowLandmark?.width!==nextExternal?.width)
          || Boolean(externalWindowLandmark)!==Boolean(nextExternal);
        if(changed){
          externalWindowLandmark=nextExternal;
          flushLandmarks();
        }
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
    if(!next)externalWindowLandmark=null;
    flushLandmarks();
  }

  function onTopicChange(topic:string){
    if(closed)return;
    if(topic===PET_TOPIC || topic==='*'){
      dirty=true;
      void load(true);
    }
  }

  if(typeof request.subscribe==='function'){
    stopSubscribe=request.subscribe(onTopicChange);
  }

  function openInteraction(tab?:PetInteractionTab){
    if(tab)interactionTab.set(tab);
    interactionOpen.set(true);
  }

  function closeInteraction(){
    interactionOpen.set(false);
  }

  // Sync focus posture and reduced-motion changes into simulation engine.
  effect(()=>{
    void config();
    void reduceMotion();
    void fullscreenDuck();
    untracked(syncSimConfig);
  });

  // React to repo switching and online/offline transitions.
  effect(()=>{
    const root=activeRepo();
    const offline=isOffline();
    untracked(()=>{
      if(untracked(impression)?.root && untracked(impression)?.root!==root){
        impression.set(null);
      }
      if(offline){
        dirty=true;
        sim.applySignal({kind:'rest_offline'});
        return;
      }
      dirty=true;
      void load(true).then(()=>{
        if(closed || !root || untracked(activeRepo)!==root || untracked(isOffline))return;
        if(!untracked(enabled) || untracked(focusMode)!=='active' || untracked(foraging))return;
        const last=untracked(impression)?.lastForageAt??0;
        if(Date.now()-last>AUTO_FORAGE_INTERVAL_MS){
          void forage(false);
        }
      });
    });
  });

  // Observe active workbench tasks, board posts, watchdog alerts, and delivery milestones.
  effect(()=>{
    const repoStore=options.repo?.();
    if(!repoStore)return;
    const root=repoStore.activeRepo();
    const req=repoStore.selectedRequirement();
    const tasks=repoStore.enabledSessionTasks();
    const posts=repoStore.boardPosts();
    untracked(()=>{
      const sessionKey=`${root}::${req?.id??''}`;
      if(sessionKey!==prevSessionKey){
        prevSessionKey=sessionKey;
        prevTaskStates.clear();
        prevReqState=req?.state??'';
        prevMaxBoardPostId=posts.reduce((m,p)=>Math.max(m,p.id),0);
        prevFailedCount=tasks.reduce((sum,t)=>sum+(t.view?.failedCommandCount??0),0);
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

      if(sawWatchdog){
        sim.applySignal({kind:'watchdog'});
        triggerNudge('inspector',5,-2);
        void think('watchdog',{activeTasks:activeCount,sleepingTasks:sleepingCount});
      }else if(sawBoardPulse){
        sim.applySignal({kind:'board_pulse'});
      }

      if(newlyFailed || totalFailed-prevFailedCount>=2){
        sim.applySignal({kind:'verify_fail'});
        triggerNudge('candidate-card',4,0);
        void think('verify_fail',{
          activeTasks:activeCount,
          sleepingTasks:sleepingCount,
          failedChecks:totalFailed
        });
      }
      prevFailedCount=totalFailed;

      const reqState=req?.state??'';
      const delivered=reqState!==prevReqState
        && (reqState==='merged' || reqState==='applied' || reqState==='completed' || reqState==='artifact_ready');
      prevReqState=reqState;

      if(delivered){
        sim.applySignal({kind:'delivery'});
        triggerNudge('candidate-card',0,-4);
        void think('delivery',{
          activeTasks:activeCount,
          sleepingTasks:sleepingCount,
          summary:req?.goal
        });
      }else if(newlyDone){
        void think('task_done',{activeTasks:activeCount,sleepingTasks:sleepingCount});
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
    loadController?.abort();
    loadController=null;
    aiController?.abort();
    aiController=null;
    sim.dispose();
  }
  cleanup(dispose);

  return {
    nativeBacked:sim.nativeBacked,
    config,profile,impression,gifts,unackedGifts,unackedGiftCount,diary,
    frame,bubble,interactionOpen,interactionTab,escaped,fullscreenDuck,nudgeTarget,desktopSensor,
    loading,saving,thinking,foraging,loaded,error,
    activeRepo,activeRequirement,offline:isOffline,reduceMotion,focusMode,enabled,visible,
    load,onTopicChange,configure,setFocusMode,cycleFocusMode,setEscaped,
    configureViewport,registerLandmark,unregisterLandmark,setLandmarks,
    registerAvoidZone,unregisterAvoidZone,setAvoidZones,setPointer,
    signalEngine,step,pollDesktopSensor,triggerNudge,
    pet,poke,startDrag,moveDrag,toss,
    whisper,feed,forage,think,ackGift,cancelAi,
    dismissBubble,openInteraction,closeInteraction,
    jumpToGift,quoteGiftToComposer,applyBubbleDraft,
    dispose
  };
}

export type PetStore=ReturnType<typeof createPetStore>;
