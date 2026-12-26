import {Sound,lifecycle,signal,untracked} from 'nsh';
import type {PetFocusMode} from './pet';

export type PetSoundCue='purr'|'chirp'|'gift'|'celebrate'|'alert';

export const PET_SOUND_CUES:readonly PetSoundCue[]=[
  'purr',
  'chirp',
  'gift',
  'celebrate',
  'alert'
];

export type PetAudioGate={
  soundEnabled:()=>boolean;
  focusMode:()=>PetFocusMode;
  enabled?:()=>boolean;
};

export type PetAudioPlayOptions={
  bypassGate?:boolean;
  bypassThrottle?:boolean;
  volume?:number;
  rate?:number;
};

const SAMPLE_RATE=22_050;
const TAU=Math.PI*2;
const GLOBAL_MIN_GAP_MS=120;

const CUE_MIN_GAP_MS:Record<PetSoundCue,number>={
  purr:650,
  chirp:450,
  gift:900,
  celebrate:1200,
  alert:1400
};

const CUE_DEFAULT_VOLUME:Record<PetSoundCue,number>={
  purr:0.55,
  chirp:0.52,
  gift:0.58,
  celebrate:0.62,
  alert:0.6
};

const cachedWavBytes=new Map<PetSoundCue,Uint8Array>();

function writeAscii(view:DataView,offset:number,text:string){
  for(let i=0;i<text.length;i++){
    view.setUint8(offset+i,text.charCodeAt(i));
  }
}

function encodeMonoPcm16Wav(samples:Float32Array,sampleRate:number):Uint8Array{
  const dataBytes=samples.length*2;
  const buffer=new ArrayBuffer(44+dataBytes);
  const view=new DataView(buffer);

  writeAscii(view,0,'RIFF');
  view.setUint32(4,36+dataBytes,true);
  writeAscii(view,8,'WAVE');
  writeAscii(view,12,'fmt ');
  view.setUint32(16,16,true);
  view.setUint16(20,1,true);
  view.setUint16(22,1,true);
  view.setUint32(24,sampleRate,true);
  view.setUint32(28,sampleRate*2,true);
  view.setUint16(32,2,true);
  view.setUint16(34,16,true);
  writeAscii(view,36,'data');
  view.setUint32(40,dataBytes,true);

  let pos=44;
  for(let i=0;i<samples.length;i++){
    const clamped=Math.max(-1,Math.min(1,samples[i]));
    view.setInt16(pos,Math.round(clamped*32767),true);
    pos+=2;
  }
  return new Uint8Array(buffer);
}

function smoothWindow(t:number,duration:number,attack:number,release:number):number{
  if(t<=0 || t>=duration)return 0;
  let env=1;
  if(attack>0 && t<attack){
    const u=t/attack;
    env*=0.5-0.5*Math.cos(Math.PI*u);
  }
  if(release>0 && t>duration-release){
    const u=(duration-t)/release;
    env*=0.5-0.5*Math.cos(Math.PI*u);
  }
  return env;
}

function synthWarmTone(
  samples:Float32Array,
  startSec:number,
  durSec:number,
  freqHz:number,
  gain:number,
  decayRate:number,
  overtoneWeight=0.2
){
  const startIdx=Math.max(0,Math.floor(startSec*SAMPLE_RATE));
  const endIdx=Math.min(samples.length,Math.floor((startSec+durSec)*SAMPLE_RATE));
  const attack=Math.min(0.012,durSec*0.2);
  const release=Math.min(0.035,durSec*0.35);
  for(let i=startIdx;i<endIdx;i++){
    const localT=(i-startIdx)/SAMPLE_RATE;
    const env=smoothWindow(localT,durSec,attack,release)*Math.exp(-localT*decayRate);
    const fundamental=Math.sin(TAU*freqHz*localT);
    const second=Math.sin(TAU*freqHz*2*localT)*overtoneWeight;
    const third=Math.sin(TAU*freqHz*3*localT)*(overtoneWeight*0.28);
    samples[i]+=(fundamental+second+third)*gain*env;
  }
}

function buildCueSamples(cue:PetSoundCue):Float32Array{
  if(cue==='purr'){
    const dur=0.36;
    const samples=new Float32Array(Math.floor(SAMPLE_RATE*dur));
    for(let i=0;i<samples.length;i++){
      const t=i/SAMPLE_RATE;
      const env=smoothWindow(t,dur,0.06,0.1);
      const flutter=0.58+0.42*Math.sin(TAU*24*t);
      const base=Math.sin(TAU*126*t)+0.42*Math.sin(TAU*252*t+0.4)+0.16*Math.sin(TAU*378*t);
      samples[i]=base*0.17*flutter*env;
    }
    return samples;
  }

  if(cue==='chirp'){
    const dur=0.17;
    const samples=new Float32Array(Math.floor(SAMPLE_RATE*dur));
    let phase=0;
    let harmPhase=0;
    for(let i=0;i<samples.length;i++){
      const t=i/SAMPLE_RATE;
      const u=t/dur;
      const freq=520+340*Math.sin(Math.min(1,u*1.15)*Math.PI*0.72);
      phase+=(TAU*freq)/SAMPLE_RATE;
      harmPhase+=(TAU*freq*1.5)/SAMPLE_RATE;
      const env=smoothWindow(t,dur,0.014,0.045)*Math.exp(-t*5.5);
      samples[i]=(Math.sin(phase)*0.78+Math.sin(harmPhase)*0.22)*0.24*env;
    }
    return samples;
  }

  if(cue==='gift'){
    const dur=0.36;
    const samples=new Float32Array(Math.floor(SAMPLE_RATE*dur));
    // Soft warm-wood bell fifth + aurora harmonic shimmer.
    synthWarmTone(samples,0.0,0.22,880,0.19,7.5,0.24);
    synthWarmTone(samples,0.105,0.25,1318.5,0.17,6.2,0.2);
    return samples;
  }

  if(cue==='celebrate'){
    const dur=0.52;
    const samples=new Float32Array(Math.floor(SAMPLE_RATE*dur));
    // Restrained major-9th aurora chime triad.
    synthWarmTone(samples,0.0,0.24,587.33,0.15,5.5,0.18);
    synthWarmTone(samples,0.085,0.26,739.99,0.15,5.2,0.2);
    synthWarmTone(samples,0.17,0.3,880,0.16,4.8,0.22);
    synthWarmTone(samples,0.255,0.26,1318.5,0.12,5.8,0.16);
    return samples;
  }

  // alert: low restrained double pulse without jarring treble.
  const dur=0.25;
  const samples=new Float32Array(Math.floor(SAMPLE_RATE*dur));
  synthWarmTone(samples,0.0,0.11,311.13,0.22,13.5,0.15);
  synthWarmTone(samples,0.115,0.13,246.94,0.2,11.5,0.14);
  return samples;
}

/** Synthesizes a short 16-bit mono PCM WAV buffer in memory for the given pet cue. */
export function synthesizePetCueWav(cue:PetSoundCue):Uint8Array{
  const existing=cachedWavBytes.get(cue);
  if(existing)return existing;
  const wav=encodeMonoPcm16Wav(buildCueSamples(cue),SAMPLE_RATE);
  cachedWavBytes.set(cue,wav);
  return wav;
}

export type PetAudioEngine={
  readonly available:()=>boolean;
  checkAvailable:()=>Promise<boolean>;
  play:(cue:PetSoundCue,opts?:PetAudioPlayOptions)=>Promise<boolean>;
  preview:(cue?:PetSoundCue)=>Promise<boolean>;
  dispose:()=>void;
};

function clampRange(value:number,min:number,max:number):number{
  if(!Number.isFinite(value))return min;
  return Math.max(min,Math.min(max,value));
}

/** Creates a lazy-loaded, gated, silent-degrading procedural NSH Sound engine for pet cues. */
export function createPetAudioEngine(gate:PetAudioGate):PetAudioEngine{
  const available=signal(false);
  const loaded=new Map<PetSoundCue,Sound>();
  const pendingLoads=new Map<PetSoundCue,Promise<Sound|null>>();
  const lastPlayedAt=new Map<PetSoundCue,number>();
  let lastGlobalPlayAt=0;
  let availabilityPromise:Promise<boolean>|null=null;
  let availabilityResolved=false;
  let disabledByError=false;
  let disposed=false;

  async function checkAvailable():Promise<boolean>{
    if(disposed || disabledByError)return false;
    if(availabilityResolved)return untracked(available);
    if(availabilityPromise)return availabilityPromise;
    if(typeof Sound?.available!=='function' || typeof Sound?.load!=='function'){
      availabilityResolved=true;
      available.set(false);
      return false;
    }
    availabilityPromise=Sound.available()
      .then(ok=>{
        const resolved=Boolean(ok) && !disposed && !disabledByError;
        availabilityResolved=true;
        if(!disposed)available.set(resolved);
        return resolved;
      })
      .catch(()=>{
        availabilityResolved=true;
        if(!disposed)available.set(false);
        return false;
      })
      .finally(()=>{
        availabilityPromise=null;
      });
    return availabilityPromise;
  }

  async function loadCue(cue:PetSoundCue):Promise<Sound|null>{
    if(disposed || disabledByError)return null;
    const cached=loaded.get(cue);
    if(cached)return cached;
    const inflight=pendingLoads.get(cue);
    if(inflight)return inflight;
    const canPlay=await checkAvailable();
    if(!canPlay || disposed)return null;

    const promise=Sound.load(synthesizePetCueWav(cue))
      .then(sound=>{
        if(disposed){
          try{sound.dispose();}catch{}
          return null;
        }
        loaded.set(cue,sound);
        return sound;
      })
      .catch(err=>{
        const code=(err as {code?:unknown}|null)?.code;
        if(code==='ERR_ACCESS_DENIED' || code==='ERR_FEATURE_UNAVAILABLE_ON_PLATFORM'){
          disabledByError=true;
          if(!disposed)available.set(false);
        }
        return null;
      })
      .finally(()=>{
        pendingLoads.delete(cue);
      });
    pendingLoads.set(cue,promise);
    return promise;
  }

  async function play(cue:PetSoundCue,opts?:PetAudioPlayOptions):Promise<boolean>{
    if(disposed || disabledByError)return false;
    if(untracked(lifecycle)!=='active')return false;
    if(!opts?.bypassGate){
      if(gate.enabled && !gate.enabled())return false;
      if(!gate.soundEnabled())return false;
      if(gate.focusMode()==='hidden')return false;
    }
    const now=Date.now();
    if(!opts?.bypassThrottle){
      if(now-lastGlobalPlayAt<GLOBAL_MIN_GAP_MS)return false;
      const lastCue=lastPlayedAt.get(cue)??0;
      if(now-lastCue<CUE_MIN_GAP_MS[cue])return false;
    }
    lastGlobalPlayAt=now;
    lastPlayedAt.set(cue,now);

    const sound=await loadCue(cue);
    if(!sound || disposed)return false;
    if(!opts?.bypassGate){
      if(untracked(lifecycle)!=='active' || !gate.soundEnabled() || gate.focusMode()==='hidden'){
        return false;
      }
    }
    const volume=clampRange(opts?.volume??CUE_DEFAULT_VOLUME[cue],0,1);
    const jitter=0.96+Math.random()*0.08;
    const rate=clampRange(opts?.rate??jitter,0.5,2);
    try{
      sound.play({volume,rate});
      return true;
    }catch{
      return false;
    }
  }

  async function preview(cue:PetSoundCue='gift'):Promise<boolean>{
    return play(cue,{bypassGate:true,bypassThrottle:true,rate:1});
  }

  function dispose(){
    if(disposed)return;
    disposed=true;
    for(const sound of loaded.values()){
      try{sound.dispose();}catch{}
    }
    loaded.clear();
    pendingLoads.clear();
    lastPlayedAt.clear();
  }

  return {
    available,
    checkAvailable,
    play,
    preview,
    dispose
  };
}
