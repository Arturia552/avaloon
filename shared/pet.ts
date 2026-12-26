import {normalizeAgentConfig,type AgentConfig} from './agents';
import type {TaskWorkspace} from './tasks';

export const PET_TOPIC='pet';

export const PET_ROUTES={
  state:'/pet/state',
  configure:'/pet/configure',
  interact:'/pet/interact',
  think:'/pet/think',
  forage:'/pet/forage',
  whisper:'/pet/whisper',
  feed:'/pet/feed',
  cancel:'/pet/cancel'
} as const;

export type PetRoute=(typeof PET_ROUTES)[keyof typeof PET_ROUTES];

export type PetFocusMode='active'|'edge'|'hidden';
export type PetWorkspaceKind=TaskWorkspace;
export type PetWispState='running'|'sleeping'|'done'|'error';
export type PetPose=
  |'idle'
  |'walk'
  |'run'
  |'hop'
  |'fall'
  |'perch'
  |'nap'
  |'stretch'
  |'bristle'
  |'celebrate'
  |'dragged'
  |'peek'
  |'orb';
export type PetMood=
  |'calm'
  |'curious'
  |'playful'
  |'focused'
  |'sleepy'
  |'proud'
  |'alert'
  |'grumpy'
  |'affectionate';
export type PetAuraKind='none'|'focus'|'celebrate'|'storm'|'night'|'alert';
export type PetToyKind='laser'|'orb';

export type PetConfig={
  enabled:boolean;
  focusMode:PetFocusMode;
  soundEnabled:boolean;
  autoEscapeOnTray:boolean;
  model:AgentConfig|null;
  cooldownSec:number;
  hourlyLimit:number;
  dailyLimit:number;
};

export type PetConfigPatch=Partial<PetConfig>;

export const DEFAULT_PET_CONFIG:PetConfig={
  enabled:true,
  focusMode:'active',
  soundEnabled:false,
  autoEscapeOnTray:true,
  model:null,
  cooldownSec:120,
  hourlyLimit:12,
  dailyLimit:60
};

export type PetTraits={
  curiosity:number;
  playfulness:number;
  diligence:number;
  affection:number;
};

export type PetQuotaUsage={
  hourlyUsed:number;
  hourlyLimit:number;
  dailyUsed:number;
  dailyLimit:number;
  cooldownRemainingSec:number;
  degraded:boolean;
};

export const PET_NAME_MAX_CHARS=24;

export const PET_ACCESSORY_IDS=[
  'aurora-collar',
  'star-pin',
  'code-glasses',
  'night-cap',
  'constellation-halo'
] as const;

export type PetAccessoryId=(typeof PET_ACCESSORY_IDS)[number];

export type PetProfile={
  name:string;
  mood:PetMood;
  bond:number;
  stage:number;
  traits:PetTraits;
  accessories:string[];
  activeAccessory:string|null;
  equippedAccessories:string[];
  quirks:string[];
  quota:PetQuotaUsage;
  updatedAt:number;
};

export const DEFAULT_PET_PROFILE:PetProfile={
  name:'Avalon',
  mood:'calm',
  bond:0,
  stage:1,
  traits:{curiosity:0.55,playfulness:0.5,diligence:0.5,affection:0.5},
  accessories:[],
  activeAccessory:null,
  equippedAccessories:[],
  quirks:[],
  quota:{
    hourlyUsed:0,
    hourlyLimit:DEFAULT_PET_CONFIG.hourlyLimit,
    dailyUsed:0,
    dailyLimit:DEFAULT_PET_CONFIG.dailyLimit,
    cooldownRemainingSec:0,
    degraded:false
  },
  updatedAt:0
};

export type PetRepoImpression={
  root:string;
  summary:string;
  familiarity:number;
  languageHint:string;
  lastSeenAt:number;
  lastForageAt:number;
};

export type PetGiftKind='todo'|'commit'|'hotspot'|'contract'|'memory'|'insight';
export type PetGiftTargetKind='source'|'canvas'|'board'|'memory';

export type PetGift={
  id:string;
  root:string;
  kind:PetGiftKind;
  title:string;
  note:string;
  filePath?:string|null;
  line?:number|null;
  quoteText?:string|null;
  targetKind?:PetGiftTargetKind|null;
  targetId?:string|null;
  targetRequirement?:string|null;
  createdAt:number;
  acked:boolean;
};

export type PetDiaryEntry={
  id:string;
  root?:string|null;
  mood:PetMood;
  text:string;
  source?:string|null;
  createdAt:number;
};

export type PetQuoteRef={
  path:string;
  lineStart?:number|null;
  lineEnd?:number|null;
  text?:string|null;
  label?:string|null;
};

export type PetStateRequest={
  root?:string;
};

export type PetStateResponse={
  config:PetConfig;
  profile:PetProfile;
  impression:PetRepoImpression|null;
  gifts:PetGift[];
  diary:PetDiaryEntry[];
};

export type PetInteractKind=
  |'pet'
  |'poke'
  |'drag'
  |'mode'
  |'gift_ack'
  |'rename'
  |'equip'
  |'gift_delete'
  |'gifts_clear_acked'
  |'diary_delete'
  |'diary_milestone';

export type PetInteractRequest={
  kind:PetInteractKind;
  root?:string;
  requirement?:string;
  giftId?:string;
  diaryId?:string;
  focusMode?:PetFocusMode;
  name?:string;
  accessories?:string[];
  milestoneKey?:string;
  text?:string;
  mood?:PetMood;
};

export type PetInteractResponse={
  ok?:boolean;
  config?:PetConfig;
  profile?:PetProfile;
  impression?:PetRepoImpression|null;
  gifts?:PetGift[];
  diary?:PetDiaryEntry[];
};

export type PetThinkTrigger='wander'|'task_done'|'verify_fail'|'watchdog'|'idle'|'delivery';

export type PetThinkContext={
  activeTasks?:number;
  sleepingTasks?:number;
  failedChecks?:number;
  summary?:string;
  winStreak?:number;
  failStreak?:number;
  canvasCount?:number;
  isLateNight?:boolean;
  languageHint?:string;
};

export type PetThinkRequest={
  root?:string;
  requirement?:string;
  trigger:PetThinkTrigger;
  context?:PetThinkContext;
};

export type PetThinkResponse={
  action:string;
  mood:PetMood;
  morph:number;
  bubble:string;
  diaryEntry?:string|null;
  quirkHint?:string|null;
  degraded:boolean;
  reason?:string|null;
};

export type PetForageRequest={
  root:string;
  manual?:boolean;
  requirement?:string;
};

export type PetForageResponse={
  gift:PetGift|null;
  degraded?:boolean;
  reason?:string|null;
};

export const PET_WHISPER_HISTORY_MAX=12;

export type PetWhisperRole='user'|'pet';

export type PetWhisperHistoryItem={
  role:PetWhisperRole;
  text:string;
};

export type PetWhisperTurn={
  id:string;
  role:PetWhisperRole;
  text:string;
  mood?:PetMood;
  draftSuggestion?:string|null;
  quoteRef?:PetQuoteRef|null;
  createdAt:number;
};

export type PetWhisperRequest={
  root?:string;
  requirement?:string;
  text:string;
  history?:PetWhisperHistoryItem[];
};

export type PetWhisperResponse={
  reply:string;
  mood:PetMood;
  action:string;
  draftSuggestion?:string|null;
  quoteRef?:PetQuoteRef|null;
  degraded:boolean;
  reason?:string|null;
};

export type PetFeedKind='code'|'error'|'diff'|'file'|'text';

export type PetFeedRequest={
  root?:string;
  requirement?:string;
  kind:PetFeedKind;
  content:string;
  filePath?:string;
  lineStart?:number;
  lineEnd?:number;
};

export type PetFeedResponse={
  reaction:string;
  mood:PetMood;
  bubble:string;
  draftSuggestion?:string|null;
  quoteRef?:PetQuoteRef|null;
  degraded:boolean;
  reason?:string|null;
};

export type PetCancelRequest={
  lane?:string;
};

export type PetCancelResponse={
  ok?:boolean;
  cancelled?:boolean;
};

export type PetSimConfig={
  viewportWidth:number;
  viewportHeight:number;
  focusMode:PetFocusMode;
  reduceMotion:boolean;
  isMobile:boolean;
  safeTop?:number;
  safeBottom?:number;
  keyboardHeight?:number;
};

export type PetLandmark={
  id:string;
  kind:string;
  x:number;
  y:number;
  width:number;
  height:number;
};

export type PetAvoidZone={
  x:number;
  y:number;
  width:number;
  height:number;
  priority:number;
};

export type PetWispInput={
  id:string;
  workspace:PetWorkspaceKind;
  state:PetWispState;
};

export type PetSignalInput={
  kind:string;
  mood?:string|null;
  morph?:number|null;
  pose?:string|null;
  targetX?:number|null;
  targetY?:number|null;
  impulseX?:number|null;
  impulseY?:number|null;
  hold?:number|null;
};

export type PetPoint2D={
  x:number;
  y:number;
};

export type PetWispFrame={
  id:string;
  workspace:PetWorkspaceKind;
  state:PetWispState;
  x:number;
  y:number;
  phase:number;
  sleeping:boolean;
};

export type PetPacketFrame={
  x:number;
  y:number;
  alpha:number;
};

export type PetPawprintFrame={
  x:number;
  y:number;
  angle:number;
  alpha:number;
};

export type PetToySnapshot={
  kind:PetToyKind;
  x:number;
  y:number;
  vx:number;
  vy:number;
  radius:number;
  ttlMs:number;
};

export type PetFrameSnapshot={
  x:number;
  y:number;
  vx:number;
  vy:number;
  ax?:number;
  ay?:number;
  grounded?:boolean;
  landingImpact?:number;
  tailTipCurl?:number;
  facing:number;
  pose:PetPose;
  mood:PetMood;
  morph:number;
  earAngleL:number;
  earAngleR:number;
  eyeOffsetX:number;
  eyeOffsetY:number;
  tailPoints:PetPoint2D[];
  wisps:PetWispFrame[];
  packets:PetPacketFrame[];
  pawprints:PetPawprintFrame[];
  auraIntensity:number;
  auraKind:PetAuraKind;
  perchedId?:string|null;
  toy?:PetToySnapshot|null;
};

export type PetDesktopWindowRect={
  x:number;
  y:number;
  width:number;
  height:number;
  isOwnProcess:boolean;
  minimized:boolean;
  title?:string|null;
};

export type PetDesktopSensorSnapshot={
  available:boolean;
  cursorX:number;
  cursorY:number;
  idleMs:number;
  fullscreenActive:boolean;
  foregroundWindow:PetDesktopWindowRect|null;
};

const VALID_FOCUS_MODES=new Set<PetFocusMode>(['active','edge','hidden']);
const VALID_MOODS=new Set<PetMood>([
  'calm','curious','playful','focused','sleepy','proud','alert','grumpy','affectionate'
]);
const VALID_GIFT_KINDS=new Set<PetGiftKind>([
  'todo','commit','hotspot','contract','memory','insight'
]);
const VALID_GIFT_TARGET_KINDS=new Set<PetGiftTargetKind>([
  'source','canvas','board','memory'
]);
const VALID_TOY_KINDS=new Set<PetToyKind>(['laser','orb']);

function isRecord(value:unknown):value is Record<string,unknown>{
  return !!value && typeof value==='object' && !Array.isArray(value);
}

function clampInt(value:unknown,fallback:number,min:number,max:number):number{
  if(typeof value!=='number' || !Number.isFinite(value))return fallback;
  return Math.max(min,Math.min(max,Math.round(value)));
}

function clampUnit(value:unknown,fallback:number):number{
  if(typeof value!=='number' || !Number.isFinite(value))return fallback;
  return Math.max(0,Math.min(1,value));
}

function cleanStringList(value:unknown,limit:number):string[]{
  if(!Array.isArray(value))return [];
  const out:string[]=[];
  for(const item of value){
    if(typeof item==='string'){
      const trimmed=item.trim();
      if(trimmed && !out.includes(trimmed))out.push(trimmed);
      if(out.length>=limit)break;
    }
  }
  return out;
}

export function isPetFocusMode(value:unknown):value is PetFocusMode{
  return typeof value==='string' && VALID_FOCUS_MODES.has(value as PetFocusMode);
}

export function isPetToyKind(value:unknown):value is PetToyKind{
  return typeof value==='string' && VALID_TOY_KINDS.has(value as PetToyKind);
}

export function isPetGiftTargetKind(value:unknown):value is PetGiftTargetKind{
  return typeof value==='string' && VALID_GIFT_TARGET_KINDS.has(value as PetGiftTargetKind);
}

export function normalizePetToySnapshot(raw:unknown):PetToySnapshot|null{
  if(!isRecord(raw) || !isPetToyKind(raw.kind))return null;
  if(
    typeof raw.x!=='number' || !Number.isFinite(raw.x)
    || typeof raw.y!=='number' || !Number.isFinite(raw.y)
  )return null;
  return {
    kind:raw.kind,
    x:raw.x,
    y:raw.y,
    vx:typeof raw.vx==='number' && Number.isFinite(raw.vx)?raw.vx:0,
    vy:typeof raw.vy==='number' && Number.isFinite(raw.vy)?raw.vy:0,
    radius:typeof raw.radius==='number' && Number.isFinite(raw.radius) && raw.radius>0?raw.radius:(raw.kind==='laser'?5.5:11),
    ttlMs:typeof raw.ttlMs==='number' && Number.isFinite(raw.ttlMs)?Math.max(0,raw.ttlMs):0
  };
}

export function normalizePetWhisperHistory(raw:unknown,limit=PET_WHISPER_HISTORY_MAX):PetWhisperHistoryItem[]{
  if(!Array.isArray(raw))return [];
  const cap=Math.max(0,Math.min(PET_WHISPER_HISTORY_MAX,Math.round(limit)));
  if(cap===0)return [];
  const out:PetWhisperHistoryItem[]=[];
  for(const item of raw){
    if(!isRecord(item))continue;
    const role=item.role;
    if(role!=='user' && role!=='pet')continue;
    const text=typeof item.text==='string'?item.text.trim():'';
    if(!text)continue;
    out.push({role,text});
  }
  return out.length>cap?out.slice(out.length-cap):out;
}

export function normalizePetMood(value:unknown,fallback:PetMood='calm'):PetMood{
  if(typeof value==='string'){
    const lowered=value.trim().toLowerCase();
    if(VALID_MOODS.has(lowered as PetMood))return lowered as PetMood;
    switch(lowered){
      case 'neutral':case 'relaxed':return 'calm';
      case 'interested':return 'curious';
      case 'mischievous':return 'playful';
      case 'working':case 'thinking':return 'focused';
      case 'tired':case 'nap':case 'resting':return 'sleepy';
      case 'excited':case 'celebrating':return 'proud';
      case 'startled':case 'concerned':case 'warning':case 'alarmed':return 'alert';
      case 'frustrated':case 'annoyed':return 'grumpy';
      case 'happy':case 'purr':case 'purring':case 'warm':case 'loved':return 'affectionate';
    }
  }
  return fallback;
}

export function cyclePetFocusMode(mode:PetFocusMode):PetFocusMode{
  if(mode==='active')return 'edge';
  if(mode==='edge')return 'hidden';
  return 'active';
}

export function petFocusModeLabel(mode:PetFocusMode):string{
  switch(mode){
    case 'active':return '活跃自由';
    case 'edge':return '边缘守望';
    case 'hidden':return '一键隐匿';
  }
}

export function normalizePetModel(raw:unknown):AgentConfig|null{
  if(!isRecord(raw))return null;
  const provider=raw.provider;
  if(provider!=='codex' && provider!=='antigravity')return null;
  return normalizeAgentConfig({
    provider,
    model:typeof raw.model==='string'?raw.model:null,
    effort:typeof raw.effort==='string'?raw.effort:null
  });
}

export function normalizePetConfig(raw:unknown):PetConfig|null{
  if(!isRecord(raw))return null;
  return {
    enabled:typeof raw.enabled==='boolean'?raw.enabled:DEFAULT_PET_CONFIG.enabled,
    focusMode:isPetFocusMode(raw.focusMode)?raw.focusMode:DEFAULT_PET_CONFIG.focusMode,
    soundEnabled:typeof raw.soundEnabled==='boolean'?raw.soundEnabled:DEFAULT_PET_CONFIG.soundEnabled,
    autoEscapeOnTray:typeof raw.autoEscapeOnTray==='boolean'?raw.autoEscapeOnTray:DEFAULT_PET_CONFIG.autoEscapeOnTray,
    model:normalizePetModel(raw.model),
    cooldownSec:clampInt(raw.cooldownSec,DEFAULT_PET_CONFIG.cooldownSec,10,3600),
    hourlyLimit:clampInt(raw.hourlyLimit,DEFAULT_PET_CONFIG.hourlyLimit,0,120),
    dailyLimit:clampInt(raw.dailyLimit,DEFAULT_PET_CONFIG.dailyLimit,0,600)
  };
}

export function samePetConfig(a:PetConfig,b:PetConfig):boolean{
  return a.enabled===b.enabled
    && a.focusMode===b.focusMode
    && a.soundEnabled===b.soundEnabled
    && a.autoEscapeOnTray===b.autoEscapeOnTray
    && a.cooldownSec===b.cooldownSec
    && a.hourlyLimit===b.hourlyLimit
    && a.dailyLimit===b.dailyLimit
    && (a.model?.provider??null)===(b.model?.provider??null)
    && (a.model?.model??null)===(b.model?.model??null)
    && (a.model?.effort??null)===(b.model?.effort??null);
}

function parseEquippedAccessories(
  rawEquipped:unknown,
  rawActive:unknown,
  unlocked:readonly string[]
):string[]{
  const unlockedSet=new Set(unlocked);
  const filterUnlocked=(items:string[])=>unlockedSet.size>0
    ? items.filter(item=>unlockedSet.has(item))
    : items;

  if(Array.isArray(rawEquipped)){
    return filterUnlocked(cleanStringList(rawEquipped,24));
  }
  if(typeof rawActive==='string'){
    const trimmed=rawActive.trim();
    if(!trimmed)return [];
    if(trimmed.startsWith('[')){
      try{
        const parsed=JSON.parse(trimmed);
        if(Array.isArray(parsed))return filterUnlocked(cleanStringList(parsed,24));
      }catch{
        // Fall through to legacy single-string accessory ID.
      }
    }
    return filterUnlocked([trimmed]);
  }
  if(Array.isArray(rawActive)){
    return filterUnlocked(cleanStringList(rawActive,24));
  }
  if(rawEquipped===undefined && rawActive===undefined){
    return unlockedSet.has('aurora-collar')?['aurora-collar']:[];
  }
  return [];
}

export function normalizePetProfile(raw:unknown,config?:PetConfig):PetProfile{
  if(!isRecord(raw))return {...DEFAULT_PET_PROFILE};
  const rawTraits=isRecord(raw.traits)?raw.traits:{};
  const rawQuota=isRecord(raw.quota)?raw.quota:{};
  const hourlyLimit=clampInt(rawQuota.hourlyLimit,config?.hourlyLimit??DEFAULT_PET_CONFIG.hourlyLimit,0,120);
  const dailyLimit=clampInt(rawQuota.dailyLimit,config?.dailyLimit??DEFAULT_PET_CONFIG.dailyLimit,0,600);
  const accessories=cleanStringList(raw.accessories,24);
  const equippedAccessories=parseEquippedAccessories(
    raw.equippedAccessories,
    raw.activeAccessory,
    accessories
  );
  return {
    name:typeof raw.name==='string' && raw.name.trim()?raw.name.trim():DEFAULT_PET_PROFILE.name,
    mood:normalizePetMood(raw.mood,'calm'),
    bond:clampInt(raw.bond,0,0,100_000),
    stage:clampInt(raw.stage,1,1,10),
    traits:{
      curiosity:clampUnit(rawTraits.curiosity,0.55),
      playfulness:clampUnit(rawTraits.playfulness,0.5),
      diligence:clampUnit(rawTraits.diligence,0.5),
      affection:clampUnit(rawTraits.affection,0.5)
    },
    accessories,
    activeAccessory:equippedAccessories[0]??null,
    equippedAccessories,
    quirks:cleanStringList(raw.quirks,24),
    quota:{
      hourlyUsed:clampInt(rawQuota.hourlyUsed,0,0,1000),
      hourlyLimit,
      dailyUsed:clampInt(rawQuota.dailyUsed,0,0,5000),
      dailyLimit,
      cooldownRemainingSec:clampInt(rawQuota.cooldownRemainingSec,0,0,86_400),
      degraded:Boolean(rawQuota.degraded)
    },
    updatedAt:typeof raw.updatedAt==='number' && Number.isFinite(raw.updatedAt)?raw.updatedAt:0
  };
}

export function normalizePetGift(raw:unknown):PetGift|null{
  if(!isRecord(raw) || typeof raw.id!=='string' || !raw.id.trim())return null;
  const kind=typeof raw.kind==='string' && VALID_GIFT_KINDS.has(raw.kind as PetGiftKind)
    ? (raw.kind as PetGiftKind)
    : 'insight';
  const title=typeof raw.title==='string'?raw.title.trim():'';
  const note=typeof raw.note==='string'?raw.note.trim():'';
  if(!title && !note)return null;
  const filePath=typeof raw.filePath==='string' && raw.filePath.trim()?raw.filePath.trim():null;
  const rawTargetKind=isPetGiftTargetKind(raw.targetKind)?raw.targetKind:null;
  const rawTargetId=typeof raw.targetId==='string' && raw.targetId.trim()?raw.targetId.trim():null;
  const rawTargetRequirement=typeof raw.targetRequirement==='string' && raw.targetRequirement.trim()
    ? raw.targetRequirement.trim()
    : null;
  const targetKind:PetGiftTargetKind|null=rawTargetKind??(filePath?'source':null);
  const targetId:string|null=rawTargetKind?rawTargetId:(filePath??null);
  const targetRequirement:string|null=rawTargetKind?rawTargetRequirement:null;
  return {
    id:raw.id.trim(),
    root:typeof raw.root==='string'?raw.root:'',
    kind,
    title:title || '猫灵纸条',
    note:note || title,
    filePath,
    line:typeof raw.line==='number' && Number.isFinite(raw.line) && raw.line>0?Math.round(raw.line):null,
    quoteText:typeof raw.quoteText==='string' && raw.quoteText.trim()?raw.quoteText.trim():null,
    targetKind,
    targetId,
    targetRequirement,
    createdAt:typeof raw.createdAt==='number' && Number.isFinite(raw.createdAt)?raw.createdAt:Date.now(),
    acked:Boolean(raw.acked)
  };
}

export function normalizePetDiaryEntry(raw:unknown):PetDiaryEntry|null{
  if(!isRecord(raw) || typeof raw.id!=='string' || !raw.id.trim())return null;
  const text=typeof raw.text==='string'?raw.text.trim():'';
  if(!text)return null;
  return {
    id:raw.id.trim(),
    root:typeof raw.root==='string' && raw.root.trim()?raw.root.trim():null,
    mood:normalizePetMood(raw.mood,'calm'),
    text,
    ...(typeof raw.source==='string' && raw.source.trim()?{source:raw.source.trim()}:{}),
    createdAt:typeof raw.createdAt==='number' && Number.isFinite(raw.createdAt)?raw.createdAt:Date.now()
  };
}

export function normalizePetQuoteRef(raw:unknown):PetQuoteRef|null{
  if(!isRecord(raw) || typeof raw.path!=='string' || !raw.path.trim())return null;
  return {
    path:raw.path.trim(),
    lineStart:typeof raw.lineStart==='number' && Number.isFinite(raw.lineStart) && raw.lineStart>0
      ? Math.round(raw.lineStart)
      : null,
    lineEnd:typeof raw.lineEnd==='number' && Number.isFinite(raw.lineEnd) && raw.lineEnd>0
      ? Math.round(raw.lineEnd)
      : null,
    text:typeof raw.text==='string' && raw.text.trim()?raw.text.trim():null,
    label:typeof raw.label==='string' && raw.label.trim()?raw.label.trim():null
  };
}

export function normalizePetState(raw:unknown):PetStateResponse|null{
  if(!isRecord(raw) || (!('config' in raw) && !('profile' in raw)))return null;
  const config=normalizePetConfig(raw.config)??{...DEFAULT_PET_CONFIG};
  const profile=normalizePetProfile(raw.profile,config);
  const rawImp=isRecord(raw.impression)?raw.impression:null;
  const impression:PetRepoImpression|null=rawImp && typeof rawImp.root==='string' && rawImp.root.trim()
    ? {
      root:rawImp.root.trim(),
      summary:typeof rawImp.summary==='string'?rawImp.summary.trim():'',
      familiarity:clampInt(rawImp.familiarity,0,0,100),
      languageHint:typeof rawImp.languageHint==='string'?rawImp.languageHint.trim():'',
      lastSeenAt:typeof rawImp.lastSeenAt==='number' && Number.isFinite(rawImp.lastSeenAt)?rawImp.lastSeenAt:0,
      lastForageAt:typeof rawImp.lastForageAt==='number' && Number.isFinite(rawImp.lastForageAt)?rawImp.lastForageAt:0
    }
    : null;
  const gifts=Array.isArray(raw.gifts)
    ? raw.gifts.map(normalizePetGift).filter((g):g is PetGift=>g!==null).slice(0,20)
    : [];
  const diary=Array.isArray(raw.diary)
    ? raw.diary.map(normalizePetDiaryEntry).filter((d):d is PetDiaryEntry=>d!==null).slice(0,30)
    : [];
  return {config,profile,impression,gifts,diary};
}

export function normalizePetThinkResponse(raw:unknown):PetThinkResponse|null{
  if(!isRecord(raw))return null;
  return {
    action:typeof raw.action==='string' && raw.action.trim()?raw.action.trim():'idle',
    mood:normalizePetMood(raw.mood,'calm'),
    morph:clampUnit(raw.morph,0),
    bubble:typeof raw.bubble==='string'?raw.bubble.trim():'',
    diaryEntry:typeof raw.diaryEntry==='string' && raw.diaryEntry.trim()?raw.diaryEntry.trim():null,
    quirkHint:typeof raw.quirkHint==='string' && raw.quirkHint.trim()?raw.quirkHint.trim():null,
    degraded:Boolean(raw.degraded),
    reason:typeof raw.reason==='string' && raw.reason.trim()?raw.reason.trim():null
  };
}

export function normalizePetForageResponse(raw:unknown):PetForageResponse{
  if(!isRecord(raw))return {gift:null};
  if('gift' in raw){
    return {
      gift:normalizePetGift(raw.gift),
      degraded:Boolean(raw.degraded),
      reason:typeof raw.reason==='string' && raw.reason.trim()?raw.reason.trim():null
    };
  }
  return {gift:normalizePetGift(raw),degraded:Boolean(raw.degraded)};
}

export function normalizePetWhisperResponse(raw:unknown):PetWhisperResponse|null{
  if(!isRecord(raw))return null;
  const reply=typeof raw.reply==='string'?raw.reply.trim():'';
  if(!reply)return null;
  return {
    reply,
    mood:normalizePetMood(raw.mood,'curious'),
    action:typeof raw.action==='string' && raw.action.trim()?raw.action.trim():'idle',
    draftSuggestion:typeof raw.draftSuggestion==='string' && raw.draftSuggestion.trim()?raw.draftSuggestion.trim():null,
    quoteRef:normalizePetQuoteRef(raw.quoteRef),
    degraded:Boolean(raw.degraded),
    reason:typeof raw.reason==='string' && raw.reason.trim()?raw.reason.trim():null
  };
}

export function normalizePetFeedResponse(raw:unknown):PetFeedResponse|null{
  if(!isRecord(raw))return null;
  const bubble=typeof raw.bubble==='string'?raw.bubble.trim():'';
  const reaction=typeof raw.reaction==='string' && raw.reaction.trim()?raw.reaction.trim():'chomp';
  return {
    reaction,
    mood:normalizePetMood(raw.mood,'affectionate'),
    bubble:bubble || '嚼嚼嚼，味道很奇妙。',
    draftSuggestion:typeof raw.draftSuggestion==='string' && raw.draftSuggestion.trim()?raw.draftSuggestion.trim():null,
    quoteRef:normalizePetQuoteRef(raw.quoteRef),
    degraded:Boolean(raw.degraded),
    reason:typeof raw.reason==='string' && raw.reason.trim()?raw.reason.trim():null
  };
}
