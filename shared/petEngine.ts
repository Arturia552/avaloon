import {
  getNativePetSimulationEngine,
  type NativePetSimulationEngine
} from './nativeEngines';
import {
  normalizePetMood,
  type PetAuraKind,
  type PetAvoidZone,
  type PetFrameSnapshot,
  type PetLandmark,
  type PetMood,
  type PetPacketFrame,
  type PetPawprintFrame,
  type PetPoint2D,
  type PetPose,
  type PetSignalInput,
  type PetSimConfig,
  type PetToyKind,
  type PetToySnapshot,
  type PetWispFrame,
  type PetWispInput
} from './pet';

export interface PetSimulationAdapter extends NativePetSimulationEngine{
  readonly nativeBacked:boolean;
  dispose():void;
}

const TAIL_SEGMENTS=12;
const TAIL_SEG_LEN=2.7;
const TAIL_RELAX_ITERS=6;
const MAX_TAIL_BEND_RAD=0.62;
const COS_MAX_TAIL_BEND=Math.cos(MAX_TAIL_BEND_RAD);
const SIN_MAX_TAIL_BEND=Math.sin(MAX_TAIL_BEND_RAD);
const HARD_TAIL_BEND_RAD=MAX_TAIL_BEND_RAD*1.15;
const COS_HARD_TAIL_BEND=Math.cos(HARD_TAIL_BEND_RAD);
const SIN_HARD_TAIL_BEND=Math.sin(HARD_TAIL_BEND_RAD);
const ACCEL_SMOOTH=12.0;
const MAX_ACCEL=2400;
const LANDING_MIN_VY=60;
const LANDING_VY_SPAN=480;
const LANDING_MIN_IMPACT=0.18;
const LANDING_DECAY_RATE=9.5;
const PAWPRINT_CAP=18;
const PAWPRINT_LIFE_MS=4200;
const PAWPRINT_STEP_PX=28;
const PACKET_LIFE_MS=900;
const GRAVITY=980;
const MAX_JUMP_VY=620;
const MAX_JUMP_REACH_Y=175;
const TARGET_TIMEOUT_MS=4000;
const MAX_TARGET_HOP_ATTEMPTS=2;
const EDGE_MARGIN_X=26;
const PET_HALF_W=24;
const PET_HEIGHT=44;
const TAU=Math.PI*2;
const TOY_DEFAULT_TTL_MS=18_000;
const TOY_MIN_TTL_MS=50;
const TOY_MAX_TTL_MS=45_000;
const LASER_RADIUS=5.5;
const ORB_RADIUS=11;
const ORB_GRAVITY=760;
const ORB_BOUNCE=0.72;
const ORB_FLOOR_FRICTION=0.965;
const ORB_BAT_COOLDOWN_MS=420;
const ORB_DRAG_HOLD_MS=220;
const ORB_DRAG_COOLDOWN_MS=380;
const LASER_POUNCE_COOLDOWN_MS=750;

type FallbackToy={
  kind:PetToyKind;
  x:number;
  y:number;
  vx:number;
  vy:number;
  targetX:number;
  targetY:number;
  radius:number;
  ttlMs:number;
  maxTtlMs:number;
  actionCooldownMs:number;
  dragHoldMs:number;
};

type FallbackWisp={
  id:string;
  workspace:PetWispInput['workspace'];
  state:PetWispInput['state'];
  x:number;
  y:number;
  phase:number;
  rx:number;
  ry:number;
  speed:number;
  merge:number;
};

type FallbackPacket={
  sx:number;sy:number;cx:number;cy:number;ex:number;ey:number;age:number;life:number;
};

type FallbackPaw={
  x:number;y:number;angle:number;remaining:number;
};

function clamp(v:number,min:number,max:number):number{
  return Math.max(min,Math.min(max,v));
}

function finiteOr(v:number|null|undefined,fallback:number):number{
  return typeof v==='number' && Number.isFinite(v)?v:fallback;
}

function parseToyKind(raw:string|null|undefined):PetToyKind|null{
  if(!raw)return null;
  switch(raw.trim().toLowerCase()){
    case 'laser':case 'dot':case 'pointer':return 'laser';
    case 'orb':case 'ball':case 'yarn':return 'orb';
    default:return null;
  }
}

function parsePose(raw:string|null|undefined):PetPose|null{
  if(!raw)return null;
  switch(raw.trim().toLowerCase()){
    case 'idle':case 'sit':case 'tilt_head':return 'idle';
    case 'walk':case 'stroll':case 'wander':return 'walk';
    case 'run':case 'dash':return 'run';
    case 'hop':case 'jump':case 'paw_mischief':return 'hop';
    case 'fall':return 'fall';
    case 'perch':case 'observe':return 'perch';
    case 'nap':case 'sleep':case 'rest':return 'nap';
    case 'stretch':return 'stretch';
    case 'bristle':case 'startle':case 'alert':return 'bristle';
    case 'celebrate':case 'dance':return 'celebrate';
    case 'dragged':return 'dragged';
    case 'peek':return 'peek';
    case 'orb':case 'orb_hover':case 'orb_glow':case 'morph':case 'float':return 'orb';
    default:return null;
  }
}

function tailRootLocal(pose:PetPose):{x:number;y:number}{
  switch(pose){
    case 'idle':case 'perch':return {x:-8.5,y:-8.5};
    case 'walk':return {x:-11.0,y:-18.0};
    case 'run':return {x:-12.8,y:-18.4};
    case 'hop':return {x:-11.0,y:-15.4};
    case 'fall':return {x:-11.0,y:-20.5};
    case 'stretch':return {x:-10.8,y:-22.8};
    case 'nap':return {x:-9.5,y:-6.5};
    case 'bristle':return {x:-10.8,y:-21.5};
    case 'celebrate':return {x:-8.5,y:-10.5};
    case 'dragged':return {x:-4.2,y:-9.5};
    case 'peek':return {x:-10.5,y:-12.8};
    case 'orb':return {x:-7.5,y:-16.0};
  }
}

function tailRestOffset(pose:PetPose,mood:PetMood,frac:number,vx:number):{x:number;y:number}{
  const pi=Math.PI;
  switch(pose){
    case 'walk':
      return {
        x:-18.5*frac-2.4*Math.sin(frac*pi)+4.8*frac*frac*frac,
        y:-23.5*frac-2.0*Math.sin(frac*pi)
      };
    case 'run':
      return {x:-27.5*frac,y:-5.5*frac+Math.sin(frac*pi)*2.4};
    case 'nap':
      return {x:-7.2*Math.sin(frac*pi)+22.0*frac*frac,y:3.8*Math.sin(frac*pi*0.72)+1.8*frac};
    case 'stretch':
      return {x:-11.5*frac+4.4*frac*frac,y:-26.2*frac};
    case 'bristle':
      return {x:-5.4*Math.sin(frac*pi)-3.6*frac,y:-27.0*frac};
    case 'hop':
      return {x:-25.0*frac,y:-8.5*frac+3.5*Math.sin(frac*pi)};
    case 'fall':
      return {x:-22.5*frac,y:-16.5*frac};
    case 'dragged':{
      const drag=clamp(-vx*0.018,-7.5,7.5);
      return {x:-5.0*Math.sin(frac*pi)+drag*frac,y:26.8*frac};
    }
    case 'celebrate':
      return {x:-12.5*frac+5.5*frac*frac,y:-26.2*frac};
    case 'peek':
      return {x:-21.5*frac,y:-17.5*frac*frac};
    default:{
      if(mood==='sleepy'){
        return {
          x:-25.0*frac+2.5*frac*frac,
          y:-10.8*frac-2.8*Math.sin(frac*pi)
        };
      }
      return {
        x:-16.8*frac-3.4*Math.sin(frac*pi)+4.8*frac*frac,
        y:-23.8*frac-1.8*Math.sin(frac*pi)
      };
    }
  }
}

const tailBendScratch={x:0,y:0};

function clampTailBend(
  v1x:number,
  v1y:number,
  l1:number,
  v2x:number,
  v2y:number,
  l2:number,
  cosMax:number,
  sinMax:number
):boolean{
  if(v1x*v2x+v1y*v2y>=l1*l2*cosMax)return false;
  const sinC=(v1x*v2y-v1y*v2x)>=0?sinMax:-sinMax;
  const scale=l2/l1;
  tailBendScratch.x=(v1x*cosMax-v1y*sinC)*scale;
  tailBendScratch.y=(v1x*sinC+v1y*cosMax)*scale;
  return true;
}

class FallbackPetSimulation implements PetSimulationAdapter{
  readonly nativeBacked=false;
  private rng:number;
  private cfg:Required<PetSimConfig>={
    viewportWidth:1180,
    viewportHeight:780,
    focusMode:'active',
    reduceMotion:false,
    isMobile:false,
    safeTop:0,
    safeBottom:0,
    keyboardHeight:0
  };
  private landmarks:PetLandmark[]=[];
  private avoidZones:PetAvoidZone[]=[];
  private pointerX=0;
  private pointerY=0;
  private pointerActive=false;
  private x=1060;
  private y=770;
  private vx=0;
  private vy=0;
  private prevVx=0;
  private prevVy=0;
  private ax=0;
  private ay=0;
  private wasGrounded=true;
  private landingImpact=0;
  private landingWaveMs=0;
  private tailTipCurl=0;
  private tailFlickCooldownMs=2200;
  private tailFlickAgeMs=0;
  private tailFlickDurationMs=0;
  private tailFlickAmp=0;
  private tailFlickSign=1;
  private tailRootOffX=0;
  private tailRootOffY=0;
  private facing=-1;
  private pose:PetPose='idle';
  private mood:PetMood='calm';
  private morph=0;
  private targetMorph=0;
  private auraKind:PetAuraKind='none';
  private auraIntensity=0.12;
  private targetAura=0.12;
  private earAngleL=0;
  private earAngleR=0;
  private eyeOffsetX=0;
  private eyeOffsetY=0;
  private earTwitchMs=0;
  private perchedId:string|null=null;
  private dragged=false;
  private dragX=0;
  private dragY=0;
  private target:{x:number;y:number;landmarkId:string|null;pose:PetPose;ageMs:number;hopAttempts:number;dropFrom?:string}|null=null;
  private decisionMs=2400;
  private poseLockMs=0;
  private moodDecayMs=0;
  private clockMs=0;
  private walkDist=0;
  private pawLeft=true;
  private tail:Array<{x:number;y:number;px:number;py:number}>=[];
  private wisps:FallbackWisp[]=[];
  private packets:FallbackPacket[]=[];
  private pawprints:FallbackPaw[]=Array.from({length:PAWPRINT_CAP},()=>({x:0,y:0,angle:0,remaining:0}));
  private pawHead=0;
  private toy:FallbackToy|null=null;

  constructor(seed?:number|null){
    this.rng=((typeof seed==='number' && Number.isFinite(seed)?seed|0:0x5EEDCAFE) || 0x5EEDCAFE)>>>0;
    this.x=Math.max(EDGE_MARGIN_X+PET_HALF_W,this.cfg.viewportWidth-120);
    this.y=this.floorY();
    this.wasGrounded=this.isSnapshotGrounded();
    this.tailFlickCooldownMs=1400+this.nextRand()*2800;
    this.pointerX=this.x;
    this.pointerY=this.y-40;
    this.resetTail();
  }

  private nextRand():number{
    let x=this.rng;
    x^=x<<13;
    x^=x>>>17;
    x^=x<<5;
    this.rng=(x>>>0) || 1;
    return this.rng/0x100000000;
  }

  private minY():number{
    return this.cfg.safeTop+PET_HEIGHT+8;
  }

  private floorY():number{
    const pad=this.cfg.isMobile?12:10;
    return Math.max(this.minY(),this.cfg.viewportHeight-this.cfg.safeBottom-this.cfg.keyboardHeight-pad);
  }

  private isLandmarkPerchable(lm:PetLandmark):boolean{
    return lm.width>=36
      && lm.y>=this.minY()+4
      && lm.y<=this.floorY()+2
      && (this.y-lm.y)<=MAX_JUMP_REACH_Y;
  }

  private pointInAvoidZone(x:number,y:number):boolean{
    return this.avoidZones.some(z=>x>=z.x && x<=z.x+z.width && y>=z.y && y<=z.y+z.height);
  }

  private resetMotionDerivatives(){
    this.prevVx=this.vx;
    this.prevVy=this.vy;
    this.ax=0;
    this.ay=0;
    this.landingImpact=0;
    this.landingWaveMs=0;
    this.tailFlickDurationMs=0;
    this.tailFlickAgeMs=0;
    this.tailFlickAmp=0;
    this.wasGrounded=this.isSnapshotGrounded();
  }

  private resetTail(){
    const root=tailRootLocal(this.pose);
    this.tailRootOffX=this.facing*root.x;
    this.tailRootOffY=root.y;
    const rx=this.x+this.tailRootOffX;
    const ry=this.y+this.tailRootOffY;
    if(this.tail.length!==TAIL_SEGMENTS){
      this.tail=Array.from({length:TAIL_SEGMENTS},()=>({x:rx,y:ry,px:rx,py:ry}));
    }
    this.tail[0].x=rx;this.tail[0].y=ry;this.tail[0].px=rx;this.tail[0].py=ry;
    for(let i=1;i<TAIL_SEGMENTS;i++){
      const frac=i/(TAIL_SEGMENTS-1);
      const off=tailRestOffset(this.pose,this.mood,frac,0);
      const tx=rx+this.facing*off.x;
      const ty=ry+off.y;
      const prev=this.tail[i-1];
      const dx=tx-prev.x;
      const dy=ty-prev.y;
      const d=Math.hypot(dx,dy);
      let nx:number,ny:number;
      if(Number.isFinite(d) && d>0.0001){
        nx=prev.x+(dx/d)*TAIL_SEG_LEN;
        ny=prev.y+(dy/d)*TAIL_SEG_LEN;
      }else{
        nx=prev.x-this.facing*TAIL_SEG_LEN;
        ny=prev.y;
      }
      const node=this.tail[i];
      node.x=nx;node.y=ny;node.px=nx;node.py=ny;
    }
  }

  configure(opts:PetSimConfig):void{
    const w=clamp(finiteOr(opts.viewportWidth,1180),220,16384);
    const h=clamp(finiteOr(opts.viewportHeight,780),220,16384);
    this.cfg={
      viewportWidth:w,
      viewportHeight:h,
      focusMode:opts.focusMode,
      reduceMotion:Boolean(opts.reduceMotion),
      isMobile:Boolean(opts.isMobile),
      safeTop:clamp(finiteOr(opts.safeTop,0),0,h*0.4),
      safeBottom:clamp(finiteOr(opts.safeBottom,0),0,h*0.4),
      keyboardHeight:clamp(finiteOr(opts.keyboardHeight,0),0,h*0.75)
    };
    if(this.cfg.focusMode==='hidden'){
      this.vx=0;this.vy=0;this.dragged=false;this.target=null;this.toy=null;
      this.resetMotionDerivatives();
      for(const p of this.pawprints)p.remaining=0;
    }else if(this.cfg.focusMode!=='active' || this.cfg.reduceMotion){
      this.toy=null;
      if(this.cfg.reduceMotion)this.resetMotionDerivatives();
    }
    this.clampBounds();
    this.wasGrounded=this.isSnapshotGrounded();
    this.clampToyBounds();
  }

  setLandmarks(rects:PetLandmark[]):void{
    this.landmarks=rects.filter(r=>r && r.id && r.width>=28 && r.height>=8).slice(0,32);
    if(this.perchedId){
      const lm=this.landmarks.find(l=>l.id===this.perchedId);
      if(lm){
        this.x=clamp(this.x,lm.x+12,lm.x+lm.width-12);
        this.y=lm.y;
      }else{
        this.perchedId=null;
      }
    }
    if(this.target?.landmarkId){
      const lm=this.landmarks.find(l=>l.id===this.target!.landmarkId);
      if(!lm || !this.isLandmarkPerchable(lm)){
        this.target=null;
      }
    }
  }

  setAvoidZones(rects:PetAvoidZone[]):void{
    this.avoidZones=rects.filter(r=>r && r.width>=8 && r.height>=8).slice(0,16);
    if(this.toy && this.toyInAvoidZone(this.toy.x,this.toy.y,this.toy.radius)){
      this.toy=null;
    }
  }

  setPointer(x:number,y:number,active:boolean):void{
    const nx=finiteOr(x,this.pointerX);
    const ny=finiteOr(y,this.pointerY);
    const moved=Math.hypot(nx-this.pointerX,ny-this.pointerY)>1.5;
    this.pointerX=nx;
    this.pointerY=ny;
    this.pointerActive=Boolean(active);
    if(this.pointerActive && moved && this.toy && this.toy.kind==='laser'){
      const clamped=this.clampToyPoint(nx,ny,this.toy.radius);
      if(this.toyInAvoidZone(clamped.x,clamped.y,this.toy.radius)){
        this.toy=null;
      }else{
        this.toy.targetX=clamped.x;
        this.toy.targetY=clamped.y;
        this.toy.ttlMs=this.toy.maxTtlMs;
      }
    }
  }

  setSwarm(wisps:PetWispInput[]):void{
    const list=wisps.slice(0,24);
    const next:FallbackWisp[]=[];
    for(let i=0;i<list.length;i++){
      const item=list[i];
      const prev=this.wisps.find(w=>w.id===item.id);
      if(prev){
        next.push({...prev,workspace:item.workspace,state:item.state,merge:item.state==='done'?prev.merge:0});
      }else{
        const angle=(i*TAU)/Math.max(1,list.length);
        const tier=i%3;
        next.push({
          id:item.id,workspace:item.workspace,state:item.state,
          x:this.x+Math.cos(angle)*14,y:this.y-20+Math.sin(angle)*8,
          phase:angle,rx:34+tier*13,ry:17+tier*7.5,speed:1.35+(i%4)*0.22,merge:0
        });
      }
    }
    this.wisps=next;
    this.refreshAura();
  }

  applySignal(event:PetSignalInput):void{
    const kind=event.kind.trim().toLowerCase();
    const hold=typeof event.hold==='number' && Number.isFinite(event.hold)?clamp(event.hold,0,20000):undefined;
    if(kind==='pet'){
      this.dragged=false;this.mood='affectionate';this.moodDecayMs=hold??7000;
      this.pose=this.perchedId?'perch':'idle';this.poseLockMs=hold??1800;this.earTwitchMs=500;
      if(!this.cfg.reduceMotion)this.vy=-120;
    }else if(kind==='poke'){
      this.dragged=false;this.mood='curious';this.moodDecayMs=hold??5000;
      this.poseLockMs=hold??900;this.earTwitchMs=650;
      if(!this.cfg.reduceMotion){
        this.perchedId=null;this.vy=-210;this.vx+=this.nextRand()>0.5?60:-60;this.pose='hop';
      }
    }else if(kind==='drag_start' || kind==='drag_move'){
      this.dragged=true;this.perchedId=null;this.target=null;this.pose='dragged';
      if(event.targetX!=null)this.dragX=finiteOr(event.targetX,this.x);
      if(event.targetY!=null)this.dragY=finiteOr(event.targetY,this.y);
      if(this.cfg.reduceMotion){this.x=this.dragX;this.y=this.dragY;this.clampBounds();}
    }else if(kind==='toss'){
      this.dragged=false;this.perchedId=null;this.target=null;
      if(!this.cfg.reduceMotion){
        this.vx=clamp(finiteOr(event.impulseX,0),-900,900);
        this.vy=clamp(finiteOr(event.impulseY,-140),-900,600);
        if(Math.abs(this.vx)>12)this.facing=this.vx>=0?1:-1;
        this.pose=this.vy<0?'hop':'fall';
        this.mood='playful';this.moodDecayMs=4500;
      }else{
        this.vx=0;this.vy=0;this.pose='idle';
      }
    }else if(kind==='feed'){
      this.dragged=false;this.mood='affectionate';this.moodDecayMs=hold??8000;
      this.targetMorph=0.25;this.pose='celebrate';this.poseLockMs=hold??1600;this.earTwitchMs=600;
      if(!this.cfg.reduceMotion)this.vy=-170;
      this.spawnPacket();
    }else if(kind==='board_pulse'){
      this.spawnPacket();
    }else if(kind==='watchdog'){
      this.mood='alert';this.moodDecayMs=hold??10000;this.pose='bristle';this.poseLockMs=hold??2600;
      this.targetMorph=0;this.earTwitchMs=900;
      const lm=this.landmarks.find(l=>l.kind==='inspector' || l.id==='inspector');
      if(lm){
        const minX=EDGE_MARGIN_X+PET_HALF_W;
        const maxX=Math.max(minX,this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W);
        if(this.isLandmarkPerchable(lm)){
          this.target={x:clamp(lm.x+lm.width*0.5,minX,maxX),y:lm.y,landmarkId:lm.id,pose:'bristle',ageMs:0,hopAttempts:0};
        }else{
          const sideX=lm.x>minX+28?lm.x-18:lm.x+lm.width*0.5;
          this.target={x:clamp(sideX,minX,maxX),y:this.floorY(),landmarkId:null,pose:'bristle',ageMs:0,hopAttempts:0};
        }
      }
    }else if(kind==='verify_fail'){
      this.mood='grumpy';this.moodDecayMs=hold??9000;this.pose='bristle';this.poseLockMs=hold??2200;this.targetMorph=0;
    }else if(kind==='delivery'){
      this.mood='proud';this.moodDecayMs=hold??10000;this.pose='celebrate';this.poseLockMs=hold??3200;
      this.targetMorph=0.85;
      if(!this.cfg.reduceMotion){this.perchedId=null;this.vy=-240;}
      for(const w of this.wisps)w.state='done';
      this.spawnPacket();
    }else if(kind==='forage_start'){
      this.mood='curious';this.moodDecayMs=7000;
      const minX=EDGE_MARGIN_X+PET_HALF_W;
      const maxX=Math.max(minX,this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W);
      const lm=this.landmarks.find(l=>l.kind==='sidebar' || l.id==='sidebar');
      this.target=lm
        ? {x:clamp(lm.x+lm.width-18,minX,maxX),y:this.floorY(),landmarkId:null,pose:'peek',ageMs:0,hopAttempts:0}
        : {x:minX,y:this.floorY(),landmarkId:null,pose:'peek',ageMs:0,hopAttempts:0};
    }else if(kind==='forage_return'){
      this.mood='proud';this.moodDecayMs=hold??7500;this.pose='celebrate';this.poseLockMs=hold??1800;
      const lm=this.landmarks.find(l=>l.kind==='composer' || l.id==='composer');
      if(lm){
        const minX=EDGE_MARGIN_X+PET_HALF_W;
        const maxX=Math.max(minX,this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W);
        const tx=clamp(lm.x+lm.width*0.82,minX,maxX);
        this.target=this.isLandmarkPerchable(lm)
          ? {x:tx,y:lm.y,landmarkId:lm.id,pose:'perch',ageMs:0,hopAttempts:0}
          : {x:tx,y:this.floorY(),landmarkId:null,pose:'idle',ageMs:0,hopAttempts:0};
      }
    }else if(kind==='jump_to'){
      this.dragged=false;this.perchedId=null;this.target=null;this.vx=0;this.vy=0;
      if(event.targetX!=null)this.x=finiteOr(event.targetX,this.x);
      if(event.targetY!=null)this.y=finiteOr(event.targetY,this.y);
      this.clampBounds();
      const nextPose=parsePose(event.pose);
      if(nextPose)this.pose=nextPose;
      this.resetMotionDerivatives();
      this.resetTail();
    }else if(kind==='rest_offline'){
      this.dragged=false;this.target=null;this.toy=null;this.vx=0;this.vy=0;this.mood='sleepy';this.moodDecayMs=30000;
      this.pose='nap';this.poseLockMs=6000;this.targetMorph=0;
      this.resetMotionDerivatives();
    }else if(kind==='toy_start'){
      this.onToyStart(event);
    }else if(kind==='toy_move'){
      this.onToyMove(event);
    }else if(kind==='toy_toss'){
      this.onToyToss(event);
    }else if(kind==='toy_stop'){
      this.toy=null;
    }else if(kind==='ai_intent'){
      if(event.mood)this.mood=normalizePetMood(event.mood,this.mood);
      this.moodDecayMs=Math.max(6000,hold??6500);
      const nextPose=parsePose(event.pose);
      if(nextPose){
        this.pose=nextPose;
        this.poseLockMs=Math.min(5000,hold??6500);
        if(nextPose==='orb')this.targetMorph=0.92;
      }
      if(event.targetX!=null && event.targetY!=null){
        const minX=EDGE_MARGIN_X+PET_HALF_W;
        const maxX=Math.max(minX,this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W);
        const rx=clamp(finiteOr(event.targetX,this.x),minX,maxX);
        const ry=clamp(finiteOr(event.targetY,this.floorY()),this.minY(),this.floorY());
        const matched=this.landmarks.find(lm=>
          this.isLandmarkPerchable(lm) && rx>=lm.x+12 && rx<=lm.x+lm.width-12 && Math.abs(lm.y-ry)<=14
        );
        this.target=matched
          ? {x:rx,y:matched.y,landmarkId:matched.id,pose:this.pose,ageMs:0,hopAttempts:0}
          : {x:rx,y:this.floorY(),landmarkId:null,pose:this.pose,ageMs:0,hopAttempts:0};
      }
    }else if(event.mood){
      this.mood=normalizePetMood(event.mood,this.mood);
      this.moodDecayMs=hold??6000;
    }
    if(event.morph!=null)this.targetMorph=clamp(finiteOr(event.morph,this.targetMorph),0,1);
    this.refreshAura();
  }

  private spawnPacket(){
    if(this.cfg.reduceMotion)return;
    const coreY=this.y-22;
    let sx=this.x,sy=coreY,ex=this.x+32,ey=coreY-16;
    if(this.wisps.length>=2){
      const a=Math.floor(this.nextRand()*this.wisps.length);
      const b=(a+1)%this.wisps.length;
      sx=this.wisps[a].x;sy=this.wisps[a].y;ex=this.wisps[b].x;ey=this.wisps[b].y;
    }else if(this.wisps.length===1){
      ex=this.wisps[0].x;ey=this.wisps[0].y;
    }
    if(this.packets.length>=12)this.packets.shift();
    this.packets.push({sx,sy,cx:(sx+ex)*0.5,cy:Math.min(sy,ey)-24,ex,ey,age:0,life:PACKET_LIFE_MS});
  }

  private refreshAura(){
    if(this.mood==='alert'){this.auraKind='alert';this.targetAura=0.92;}
    else if(this.mood==='grumpy' || this.wisps.some(w=>w.state==='error')){this.auraKind='storm';this.targetAura=0.82;}
    else if(this.mood==='proud' || this.pose==='celebrate'){this.auraKind='celebrate';this.targetAura=0.95;}
    else if(this.mood==='sleepy' || this.pose==='nap'){this.auraKind='night';this.targetAura=0.42;}
    else if(this.wisps.some(w=>w.state==='running') || this.mood==='focused' || this.targetMorph>0.3){this.auraKind='focus';this.targetAura=0.68;}
    else{this.auraKind='none';this.targetAura=0.14;}
  }

  private clampBounds(){
    const minX=EDGE_MARGIN_X+PET_HALF_W;
    const maxX=Math.max(minX,this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W);
    const minY=this.cfg.safeTop+PET_HEIGHT+8;
    const maxY=Math.max(minY,this.floorY());
    if(this.x<minX){this.x=minX;this.vx=Math.abs(this.vx)*0.4;this.facing=1;}
    else if(this.x>maxX){this.x=maxX;this.vx=-Math.abs(this.vx)*0.4;this.facing=-1;}
    this.y=clamp(this.y,minY,maxY);
  }

  private isGrounded():boolean{
    return this.perchedId!==null || (this.vy===0 && Math.abs(this.y-this.floorY())<=1);
  }

  private isSnapshotGrounded():boolean{
    return !this.dragged && this.pose!=='orb' && this.isGrounded();
  }

  private depositPaw(){
    if(this.cfg.reduceMotion || this.cfg.focusMode==='hidden')return;
    const left=this.pawLeft;
    const lat=left?-2.4:2.4;
    this.pawLeft=!left;
    const tilt=left?-0.14:0.14;
    this.pawprints[this.pawHead]={
      x:this.x,y:this.y+lat*0.65,angle:this.facing>=0?tilt:Math.PI-tilt,remaining:PAWPRINT_LIFE_MS
    };
    this.pawHead=(this.pawHead+1)%PAWPRINT_CAP;
  }

  private injectLandingImpact(impactVy:number){
    if(this.cfg.reduceMotion || this.wasGrounded || impactVy<=LANDING_MIN_VY)return;
    const impact=clamp((impactVy-LANDING_MIN_VY)/LANDING_VY_SPAN,LANDING_MIN_IMPACT,1);
    if(impact>this.landingImpact){
      this.landingImpact=impact;
      this.landingWaveMs=0;
    }
  }

  private stepTailTipCurl(dtMs:number,dt:number){
    let baseCurl=0.05;
    if(this.pose==='nap' || this.mood==='sleepy'){
      baseCurl=-0.55;
    }else if(this.pose==='celebrate' || this.mood==='affectionate' || this.mood==='proud'){
      baseCurl=0.65;
    }else if(this.pose==='bristle' || this.mood==='alert' || this.mood==='grumpy'){
      baseCurl=-0.25;
    }else if(this.mood==='playful' || this.mood==='curious'){
      baseCurl=0.30;
    }

    let flickPulse=0;
    const allowIdleFlick=!this.cfg.reduceMotion
      && !this.dragged
      && (this.pose==='idle' || this.pose==='perch')
      && Math.abs(this.vx)<6.0
      && this.mood!=='sleepy';
    if(allowIdleFlick){
      if(this.tailFlickDurationMs>0){
        this.tailFlickAgeMs+=dtMs;
        if(this.tailFlickAgeMs>=this.tailFlickDurationMs){
          this.tailFlickDurationMs=0;
          this.tailFlickAgeMs=0;
          this.tailFlickAmp=0;
          this.tailFlickCooldownMs=1400+this.nextRand()*2800;
        }else{
          const u=this.tailFlickAgeMs/this.tailFlickDurationMs;
          flickPulse=Math.pow(Math.max(0,Math.sin(u*Math.PI)),0.85)*this.tailFlickAmp*this.tailFlickSign;
        }
      }else{
        this.tailFlickCooldownMs-=dtMs;
        if(this.tailFlickCooldownMs<=0){
          this.tailFlickDurationMs=350+this.nextRand()*300;
          this.tailFlickAgeMs=0;
          this.tailFlickAmp=0.25+this.nextRand()*0.30;
          this.tailFlickSign=this.nextRand()<0.75?1.0:-0.65;
        }
      }
    }else if(this.tailFlickDurationMs>0){
      this.tailFlickDurationMs=0;
      this.tailFlickAgeMs=0;
      this.tailFlickAmp=0;
    }

    const targetCurl=clamp(baseCurl+flickPulse,-1,1);
    if(dt<=0.0001){
      if(this.cfg.reduceMotion)this.tailTipCurl=targetCurl;
      return;
    }
    const alpha=Math.min(1,(this.cfg.reduceMotion?12.0:8.5)*dt);
    this.tailTipCurl=clamp(this.tailTipCurl+(targetCurl-this.tailTipCurl)*alpha,-1,1);
  }

  step(dtMs:number):PetFrameSnapshot{
    const clampedMs=clamp(finiteOr(dtMs,16.67),0,50);
    const dt=clampedMs/1000;
    this.clockMs+=clampedMs;

    if(this.cfg.focusMode==='hidden'){
      this.resetMotionDerivatives();
    }else{
      this.earTwitchMs=Math.max(0,this.earTwitchMs-clampedMs);
      if(this.landingImpact>0){
        this.landingWaveMs+=clampedMs;
        this.landingImpact*=Math.exp(-LANDING_DECAY_RATE*dt);
        if(this.landingImpact<0.01){
          this.landingImpact=0;
          this.landingWaveMs=0;
        }
      }
      if(this.poseLockMs>0){
        this.poseLockMs=Math.max(0,this.poseLockMs-clampedMs);
        if(this.poseLockMs===0 && (this.pose==='celebrate' || this.pose==='stretch' || this.pose==='bristle')){
          this.pose=this.perchedId?'perch':'idle';
          if(this.targetMorph>0.5 && this.mood!=='proud')this.targetMorph=0;
        }
      }
      if(this.moodDecayMs>0){
        this.moodDecayMs=Math.max(0,this.moodDecayMs-clampedMs);
        if(this.moodDecayMs===0){
          this.mood=this.wisps.some(w=>w.state==='running')?'focused':'calm';
          this.targetMorph=0;
          this.refreshAura();
        }
      }

      if(this.cfg.reduceMotion){
        this.vx=0;this.vy=0;this.target=null;this.toy=null;
        if(!this.perchedId)this.y=this.floorY();
        this.clampBounds();
        this.resetMotionDerivatives();
      }else if(this.dragged){
        this.stepToyPhysics(clampedMs,dt);
        this.vx=(this.dragX-this.x)*18;
        this.vy=(this.dragY-this.y)*18;
        this.x+=this.vx*dt;this.y+=this.vy*dt;
        if(Math.abs(this.vx)>8)this.facing=this.vx>=0?1:-1;
        this.pose='dragged';
        this.clampBounds();
      }else{
        this.stepAutonomyAndMove(clampedMs,dt);
      }

      if(!this.cfg.reduceMotion){
        if(dt>0.0001){
          const rawAx=clamp((this.vx-this.prevVx)/dt,-MAX_ACCEL,MAX_ACCEL);
          const rawAy=clamp((this.vy-this.prevVy)/dt,-MAX_ACCEL,MAX_ACCEL);
          const accelAlpha=Math.min(1,ACCEL_SMOOTH*dt);
          this.ax+=(rawAx-this.ax)*accelAlpha;
          this.ay+=(rawAy-this.ay)*accelAlpha;
          if(Math.abs(this.ax)<1.0)this.ax=0;
          if(Math.abs(this.ay)<1.0)this.ay=0;
        }
        this.prevVx=this.vx;
        this.prevVy=this.vy;
        this.wasGrounded=this.isSnapshotGrounded();
      }

      const smooth=Math.min(1,10*dt);
      const hx=this.x+this.facing*6,hy=this.y-26;
      let tex=this.facing*0.22,tey=0;
      if(this.toy){
        const dx=this.toy.x-hx,dy=this.toy.y-hy;
        const d=Math.max(1,Math.hypot(dx,dy));
        const s=Math.min(1,d/120);
        tex=(dx/d)*s;tey=(dy/d)*s;
      }else if(this.pointerActive){
        const dx=this.pointerX-hx,dy=this.pointerY-hy;
        const d=Math.max(1,Math.hypot(dx,dy));
        const s=Math.min(1,d/160);
        tex=(dx/d)*s;tey=(dy/d)*s;
      }
      this.eyeOffsetX+=(tex-this.eyeOffsetX)*smooth;
      this.eyeOffsetY+=(tey-this.eyeOffsetY)*smooth;
      const baseTilt=this.mood==='grumpy' || this.mood==='alert'?-0.34:this.mood==='sleepy'?-0.18:this.mood==='curious' || this.mood==='playful'?0.16:0;
      const tw=this.earTwitchMs>0 && !this.cfg.reduceMotion?Math.sin(this.clockMs*0.045)*0.22:0;
      this.earAngleL+=(baseTilt+this.eyeOffsetX*0.14+tw-this.earAngleL)*smooth;
      this.earAngleR+=(baseTilt-this.eyeOffsetX*0.14-tw*0.6-this.earAngleR)*smooth;

      this.morph+=(this.targetMorph-this.morph)*Math.min(1,(this.cfg.reduceMotion?12:4.2)*dt);
      this.auraIntensity+=(this.targetAura-this.auraIntensity)*Math.min(1,3.5*dt);
      this.stepTailTipCurl(clampedMs,dt);
      this.stepTail(dt);
      for(const p of this.pawprints)if(p.remaining>0)p.remaining=Math.max(0,p.remaining-clampedMs);
      this.packets=this.packets.filter(p=>{p.age+=clampedMs;return p.age<p.life;});
    }

    this.stepWisps(clampedMs,dt);
    return this.snapshot();
  }

  private clampToyPoint(x:number,y:number,radius:number):{x:number;y:number}{
    const minX=EDGE_MARGIN_X+radius;
    const maxX=Math.max(minX,this.cfg.viewportWidth-EDGE_MARGIN_X-radius);
    const minY=this.cfg.safeTop+radius+10;
    const maxY=Math.max(minY,this.floorY()-radius);
    return {x:clamp(x,minX,maxX),y:clamp(y,minY,maxY)};
  }

  private clampToyBounds(){
    if(!this.toy)return;
    const pos=this.clampToyPoint(this.toy.x,this.toy.y,this.toy.radius);
    const tgt=this.clampToyPoint(this.toy.targetX,this.toy.targetY,this.toy.radius);
    if(this.toyInAvoidZone(pos.x,pos.y,this.toy.radius)){
      this.toy=null;
      return;
    }
    this.toy.x=pos.x;this.toy.y=pos.y;
    this.toy.targetX=tgt.x;this.toy.targetY=tgt.y;
  }

  private toyInAvoidZone(x:number,y:number,radius:number):boolean{
    const pad=radius+4;
    return this.avoidZones.some(z=>
      x>=z.x-pad && x<=z.x+z.width+pad && y>=z.y-pad && y<=z.y+z.height+pad
    );
  }

  private pickSafeToySpawn(kind:PetToyKind,radius:number):{x:number;y:number}|null{
    const floor=this.floorY();
    const baseY=kind==='laser'?floor-28:this.y-76;
    const candidates:Array<{x:number;y:number}>=[];
    if(kind==='laser' && this.pointerActive)candidates.push({x:this.pointerX,y:this.pointerY});
    candidates.push(
      {x:this.x+this.facing*116,y:baseY},
      {x:this.x-this.facing*116,y:baseY},
      {x:EDGE_MARGIN_X+72,y:floor-32},
      {x:this.cfg.viewportWidth-EDGE_MARGIN_X-72,y:floor-32}
    );
    for(const cand of candidates){
      const clamped=this.clampToyPoint(cand.x,cand.y,radius);
      if(!this.toyInAvoidZone(clamped.x,clamped.y,radius))return clamped;
    }
    return null;
  }

  private onToyStart(event:PetSignalInput){
    if(this.cfg.focusMode!=='active' || this.cfg.reduceMotion){
      this.toy=null;
      return;
    }
    const kind:PetToyKind=parseToyKind(event.pose)??'laser';
    const radius=kind==='laser'?LASER_RADIUS:ORB_RADIUS;
    const ttl=event.hold!=null
      ? clamp(finiteOr(event.hold,TOY_DEFAULT_TTL_MS),TOY_MIN_TTL_MS,TOY_MAX_TTL_MS)
      : TOY_DEFAULT_TTL_MS;

    let initPos:{x:number;y:number}|null;
    if(event.targetX!=null || event.targetY!=null){
      const rx=event.targetX!=null?finiteOr(event.targetX,this.x):this.x+this.facing*110;
      const ry=event.targetY!=null?finiteOr(event.targetY,this.floorY()-36):this.floorY()-36;
      const clamped=this.clampToyPoint(rx,ry,radius);
      if(this.toyInAvoidZone(clamped.x,clamped.y,radius)){
        this.toy=null;
        return;
      }
      initPos=clamped;
    }else{
      initPos=this.pickSafeToySpawn(kind,radius);
      if(!initPos){
        this.toy=null;
        return;
      }
    }

    let vx=0,vy=0;
    if(kind==='orb'){
      const defVx=initPos.x>=this.x?150:-150;
      vx=clamp(finiteOr(event.impulseX,defVx),-950,950);
      vy=clamp(finiteOr(event.impulseY,-220),-950,650);
    }

    this.target=null;
    this.poseLockMs=0;
    this.targetMorph=0;
    this.earTwitchMs=500;
    this.mood='playful';
    this.moodDecayMs=Math.min(ttl,12_000);
    this.toy={
      kind,
      x:initPos.x,
      y:initPos.y,
      vx,
      vy,
      targetX:initPos.x,
      targetY:initPos.y,
      radius,
      ttlMs:ttl,
      maxTtlMs:ttl,
      actionCooldownMs:180,
      dragHoldMs:0
    };
  }

  private onToyMove(event:PetSignalInput){
    if(!this.toy)return;
    if(this.cfg.focusMode!=='active' || this.cfg.reduceMotion){
      this.toy=null;
      return;
    }
    const rx=event.targetX!=null?finiteOr(event.targetX,this.toy.targetX):this.toy.targetX;
    const ry=event.targetY!=null?finiteOr(event.targetY,this.toy.targetY):this.toy.targetY;
    const clamped=this.clampToyPoint(rx,ry,this.toy.radius);
    if(this.toyInAvoidZone(clamped.x,clamped.y,this.toy.radius)){
      this.toy=null;
      return;
    }
    this.toy.targetX=clamped.x;
    this.toy.targetY=clamped.y;
    if(this.toy.kind==='orb'){
      this.toy.x=clamped.x;
      this.toy.y=clamped.y;
      this.toy.vx=0;
      this.toy.vy=0;
      this.toy.dragHoldMs=ORB_DRAG_HOLD_MS;
      this.toy.actionCooldownMs=Math.max(this.toy.actionCooldownMs,ORB_DRAG_COOLDOWN_MS);
    }
    if(event.hold!=null){
      const nextTtl=clamp(finiteOr(event.hold,this.toy.maxTtlMs),TOY_MIN_TTL_MS,TOY_MAX_TTL_MS);
      this.toy.maxTtlMs=nextTtl;
      this.toy.ttlMs=nextTtl;
    }else{
      this.toy.ttlMs=this.toy.maxTtlMs;
    }
  }

  private onToyToss(event:PetSignalInput){
    if(!this.toy)return;
    if(this.cfg.focusMode!=='active' || this.cfg.reduceMotion){
      this.toy=null;
      return;
    }
    const rx=event.targetX!=null?finiteOr(event.targetX,this.toy.x):this.toy.x;
    const ry=event.targetY!=null?finiteOr(event.targetY,this.toy.y):this.toy.y;
    const clamped=this.clampToyPoint(rx,ry,this.toy.radius);
    if(this.toyInAvoidZone(clamped.x,clamped.y,this.toy.radius)){
      this.toy=null;
      return;
    }
    const dir=this.nextRand()>0.5?1:-1;
    const defIx=dir*(220+this.nextRand()*140);
    const defIy=-(280+this.nextRand()*140);
    this.toy.x=clamped.x;
    this.toy.y=clamped.y;
    this.toy.targetX=clamped.x;
    this.toy.targetY=clamped.y;
    this.toy.vx=clamp(finiteOr(event.impulseX,defIx),-950,950);
    this.toy.vy=clamp(finiteOr(event.impulseY,defIy),-950,650);
    this.toy.ttlMs=this.toy.maxTtlMs;
    this.toy.actionCooldownMs=240;
    this.toy.dragHoldMs=0;
    this.mood='playful';
    this.moodDecayMs=7000;
  }

  private stepToyPhysics(dtMs:number,dt:number){
    const toy=this.toy;
    if(!toy)return;
    if(this.cfg.focusMode!=='active' || this.cfg.reduceMotion){
      this.toy=null;
      return;
    }
    toy.ttlMs-=dtMs;
    toy.actionCooldownMs=Math.max(0,toy.actionCooldownMs-dtMs);
    const heldByDrag=toy.dragHoldMs>0;
    toy.dragHoldMs=Math.max(0,toy.dragHoldMs-dtMs);
    if(toy.ttlMs<=0){
      this.toy=null;
      return;
    }
    const minX=EDGE_MARGIN_X+toy.radius;
    const maxX=Math.max(minX,this.cfg.viewportWidth-EDGE_MARGIN_X-toy.radius);
    const minY=this.cfg.safeTop+toy.radius+10;
    const maxY=Math.max(minY,this.floorY()-toy.radius);

    if(toy.kind==='laser'){
      const prevX=toy.x,prevY=toy.y;
      toy.targetX=clamp(toy.targetX,minX,maxX);
      toy.targetY=clamp(toy.targetY,minY,maxY);
      const alpha=Math.min(1,18*dt);
      toy.x+=(toy.targetX-toy.x)*alpha;
      toy.y+=(toy.targetY-toy.y)*alpha;
      if(dt>0.0001){
        toy.vx=(toy.x-prevX)/dt;
        toy.vy=(toy.y-prevY)/dt;
      }
    }else if(heldByDrag){
      toy.vx=0;
      toy.vy=0;
    }else{
      const prevY=toy.y;
      toy.vy+=ORB_GRAVITY*dt;
      toy.vx*=Math.pow(0.994,clamp(dt*60,0,4));
      toy.x+=toy.vx*dt;
      toy.y+=toy.vy*dt;

      if(toy.x<minX){toy.x=minX;toy.vx=Math.abs(toy.vx)*ORB_BOUNCE;}
      else if(toy.x>maxX){toy.x=maxX;toy.vx=-Math.abs(toy.vx)*ORB_BOUNCE;}
      if(toy.y<minY){toy.y=minY;toy.vy=Math.abs(toy.vy)*ORB_BOUNCE;}

      if(toy.vy>=0){
        for(const lm of this.landmarks){
          if(toy.x>=lm.x+6 && toy.x<=lm.x+lm.width-6 && prevY+toy.radius<=lm.y+8 && toy.y+toy.radius>=lm.y){
            toy.y=lm.y-toy.radius;
            if(toy.vy>75)toy.vy=-toy.vy*ORB_BOUNCE;
            else{toy.vy=0;toy.vx*=Math.pow(ORB_FLOOR_FRICTION,clamp(dt*60,0,4));}
            break;
          }
        }
      }
      if(toy.y>=maxY){
        toy.y=maxY;
        if(toy.vy>75)toy.vy=-toy.vy*ORB_BOUNCE;
        else{
          toy.vy=0;
          toy.vx*=Math.pow(ORB_FLOOR_FRICTION,clamp(dt*60,0,4));
          if(Math.abs(toy.vx)<6)toy.vx=0;
        }
      }
    }

    if(this.toyInAvoidZone(toy.x,toy.y,toy.radius)){
      this.toy=null;
    }
  }

  private driveTowardToy(dt:number){
    const toy=this.toy;
    if(!toy)return;
    const dx=toy.x-this.x;
    const dy=toy.y-(this.y-18);
    const distX=Math.abs(dx);
    const dist=Math.hypot(dx,dy);
    if(distX>6)this.facing=dx>=0?1:-1;

    if(toy.kind==='laser'){
      if(distX>26){
        const speed=Math.min(245,distX*5.2);
        const desired=Math.sign(dx)*speed;
        this.vx+=(desired-this.vx)*Math.min(1,12*dt);
        if(dy<-36 && distX<120 && this.isGrounded() && toy.actionCooldownMs<=0){
          this.perchedId=null;this.vy=-300;this.pose='hop';toy.actionCooldownMs=LASER_POUNCE_COOLDOWN_MS;
        }
      }else{
        this.vx*=Math.pow(0.55,clamp(dt*60,0,4));
        if(Math.abs(this.vx)<4)this.vx=0;
        if(dist<44 && this.isGrounded() && toy.actionCooldownMs<=0){
          this.perchedId=null;this.vy=-165;this.pose='hop';this.earTwitchMs=420;
          this.mood='playful';this.moodDecayMs=4500;toy.actionCooldownMs=LASER_POUNCE_COOLDOWN_MS;
        }
      }
    }else{
      if(distX>toy.radius+14){
        const speed=Math.min(220,distX*4.5);
        const desired=Math.sign(dx)*speed;
        this.vx+=(desired-this.vx)*Math.min(1,10.5*dt);
      }
      if(dy<-34 && distX<110 && this.isGrounded() && toy.actionCooldownMs<=0){
        this.perchedId=null;this.vy=-340;this.pose='hop';
      }
      if(dist<=toy.radius+26 && toy.actionCooldownMs<=0){
        const nearLeft=toy.x<EDGE_MARGIN_X+90;
        const nearRight=toy.x>this.cfg.viewportWidth-EDGE_MARGIN_X-90;
        const dir=nearLeft?1:nearRight?-1:(this.facing || 1);
        toy.vx=dir*(260+this.nextRand()*220);
        toy.vy=-(250+this.nextRand()*170);
        toy.actionCooldownMs=ORB_BAT_COOLDOWN_MS;
        this.earTwitchMs=450;
        this.mood='playful';this.moodDecayMs=5500;
        if(this.isGrounded()){
          this.perchedId=null;this.vy=-140;this.pose='hop';
        }
      }
    }
  }

  private stepAutonomyAndMove(dtMs:number,dt:number){
    const bodyY=this.y-PET_HEIGHT*0.5;
    if(this.cfg.focusMode==='edge' && !this.target && this.x>96 && this.x<this.cfg.viewportWidth-96){
      const tx=this.x<this.cfg.viewportWidth*0.5?EDGE_MARGIN_X+PET_HALF_W+8:this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W-8;
      this.target={x:tx,y:this.floorY(),landmarkId:null,pose:'peek',ageMs:0,hopAttempts:0};
    }else if(this.cfg.focusMode==='active' && !this.target){
      const hit=this.avoidZones.find(z=>this.x>=z.x-16 && this.x<=z.x+z.width+16 && bodyY>=z.y-16 && bodyY<=z.y+z.height+16);
      if(hit){
        const tx=this.x<hit.x+hit.width*0.5?EDGE_MARGIN_X+PET_HALF_W+14:this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W-14;
        this.perchedId=null;this.poseLockMs=0;this.toy=null;
        this.target={x:tx,y:this.floorY(),landmarkId:null,pose:'idle',ageMs:0,hopAttempts:0};
      }
    }

    this.stepToyPhysics(dtMs,dt);

    if(!this.toy){
      this.decisionMs-=dtMs;
      if(this.decisionMs<=0 && !this.target && this.poseLockMs<=0){
        const roll=this.nextRand();
        if(this.cfg.focusMode==='edge'){
          const tx=this.x<this.cfg.viewportWidth*0.5?EDGE_MARGIN_X+PET_HALF_W+8:this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W-8;
          this.target={x:tx,y:this.floorY(),landmarkId:null,pose:'peek',ageMs:0,hopAttempts:0};
          this.decisionMs=4500+this.nextRand()*3200;
        }else if(this.mood==='sleepy' || roll<0.18){
          this.pose='nap';this.poseLockMs=3800+this.nextRand()*2200;this.decisionMs=this.poseLockMs+1200;
        }else{
          const perchable=this.landmarks.filter(lm=>
            this.isLandmarkPerchable(lm) && !this.pointInAvoidZone(lm.x+lm.width*0.5,lm.y-PET_HEIGHT*0.5)
          );
          if(perchable.length && roll<0.65){
            const lm=perchable[Math.floor(this.nextRand()*perchable.length)];
            const inset=clamp(lm.width*0.2,16,48);
            const tx=lm.x+inset+this.nextRand()*Math.max(0,lm.width-inset*2);
            this.target={x:tx,y:lm.y,landmarkId:lm.id,pose:'perch',ageMs:0,hopAttempts:0};
            this.decisionMs=3400+this.nextRand()*3000;
          }else{
            const minX=EDGE_MARGIN_X+PET_HALF_W,maxX=Math.max(minX,this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W);
            this.target={x:minX+this.nextRand()*(maxX-minX),y:this.floorY(),landmarkId:null,pose:'idle',ageMs:0,hopAttempts:0};
            this.decisionMs=2800+this.nextRand()*3200;
          }
        }
      }
    }

    const prevX=this.x,prevY=this.y;
    if(this.toy && !this.target){
      this.driveTowardToy(dt);
    }else if(this.target){
      this.target.ageMs+=dtMs;
      const dx=this.target.x-this.x,dy=this.target.y-this.y;
      if(Math.abs(dx)<2 && Math.abs(dy)<12 && this.isGrounded() && this.vy===0){
        this.x=this.target.x;this.y=this.target.y;this.vx=0;
        this.perchedId=this.target.landmarkId;this.pose=this.target.pose;this.target=null;
      }else if(this.target.ageMs>TARGET_TIMEOUT_MS){
        this.target=null;
        this.vx*=0.25;
        if(this.isGrounded())this.pose=this.perchedId?'perch':'idle';
        this.decisionMs=1800+this.nextRand()*1600;
      }else{
        const speed=Math.abs(dx)>220?168:92;
        const desired=Math.sign(dx)*Math.min(speed,Math.abs(dx)*4);
        this.vx+=(desired-this.vx)*Math.min(1,9*dt);
        if(Math.abs(dx)>6)this.facing=desired>=0?1:-1;
        if(dy<-20 && this.isGrounded() && Math.abs(dx)<240){
          if(this.target.hopAttempts>=MAX_TARGET_HOP_ATTEMPTS || -dy>MAX_JUMP_REACH_Y+18 || this.target.y<this.minY()+2){
            this.target=null;
            this.vx=0;
            this.pose=this.perchedId?'perch':'idle';
            this.decisionMs=2200+this.nextRand()*1800;
          }else{
            this.target.hopAttempts+=1;
            delete this.target.dropFrom;
            this.perchedId=null;
            this.vy=-clamp(Math.sqrt(2*GRAVITY*(-dy+28)),240,MAX_JUMP_VY);
            this.pose='hop';
          }
        }else if(dy>=12 && this.perchedId && Math.abs(dx)<90 && this.vy===0){
          this.target.dropFrom=this.perchedId;
          this.perchedId=null;
        }
      }
    }

    if(this.targetMorph>0.65){
      const hy=Math.max(this.cfg.safeTop+PET_HEIGHT+20,this.floorY()-56);
      this.vy+=(hy-this.y)*5*dt;
      this.vy*=Math.pow(0.88,dt*60);this.vx*=Math.pow(0.9,dt*60);
      this.x+=this.vx*dt;this.y+=this.vy*dt;this.perchedId=null;this.pose='orb';
      this.clampBounds();return;
    }

    if(!this.isGrounded())this.vy+=GRAVITY*dt;
    else{
      this.vx*=Math.pow(this.target || this.toy?0.92:0.8,dt*60);
      if(!this.target && Math.abs(this.vx)<3)this.vx=0;
    }
    this.x+=this.vx*dt;this.y+=this.vy*dt;

    this.resolveSurfaceCollisions(prevY);
    this.clampBounds();

    const moved=Math.abs(this.x-prevX);
    if(this.wasGrounded && this.isGrounded() && moved>0.25 && this.morph<0.45){
      this.walkDist+=moved;
      if(this.walkDist>=PAWPRINT_STEP_PX){this.walkDist=0;this.depositPaw();}
    }
    if(this.poseLockMs<=0){
      if(!this.isGrounded())this.pose=this.vy<0?'hop':'fall';
      else if(Math.abs(this.vx)>125 || (this.pose==='run' && Math.abs(this.vx)>110))this.pose='run';
      else if(Math.abs(this.vx)>14 || (this.pose==='walk' && Math.abs(this.vx)>8))this.pose='walk';
      else if(this.perchedId)this.pose='perch';
      else if(this.pose!=='nap' && this.pose!=='peek')this.pose='idle';
    }
  }

  private resolveSurfaceCollisions(prevY:number){
    const floor=this.floorY();
    if(this.perchedId){
      const lm=this.landmarks.find(l=>l.id===this.perchedId);
      if(lm && this.x>=lm.x+10 && this.x<=lm.x+lm.width-10 && Math.abs(this.y-lm.y)<=10 && this.vy>=0){
        this.y=lm.y;this.vy=0;
        return;
      }
      this.perchedId=null;
    }
    if(this.vy>=0){
      let landed:PetLandmark|undefined;
      for(const lm of this.landmarks){
        if(lm.id===this.target?.dropFrom || lm.y>floor)continue;
        if(this.x>=lm.x+12 && this.x<=lm.x+lm.width-12 && prevY<=lm.y+6 && this.y>=lm.y){
          if(!landed || lm.y<landed.y)landed=lm;
        }
      }
      if(landed){
        const impactVy=Math.max(this.vy,this.prevVy);
        this.y=landed.y;this.vy=0;this.perchedId=landed.id;
        this.injectLandingImpact(impactVy);
        if(!this.wasGrounded && impactVy>LANDING_MIN_VY)this.depositPaw();
        return;
      }
    }
    if(this.y>=floor){
      const impactVy=Math.max(this.vy,this.prevVy);
      if(this.vy>180)this.depositPaw();
      this.y=floor;this.vy=0;this.perchedId=null;
      this.injectLandingImpact(impactVy);
    }
  }

  private stepTail(dt:number){
    const root=tailRootLocal(this.pose);
    const targetRootOffX=this.facing*root.x;
    const targetRootOffY=root.y;
    if(this.cfg.reduceMotion){
      this.tailRootOffX=targetRootOffX;
      this.tailRootOffY=targetRootOffY;
    }else if(dt>0){
      const rootAlpha=Math.min(1,14.0*dt);
      this.tailRootOffX+=(targetRootOffX-this.tailRootOffX)*rootAlpha;
      this.tailRootOffY+=(targetRootOffY-this.tailRootOffY)*rootAlpha;
    }
    const rx=this.x+this.tailRootOffX;
    const ry=this.y+this.tailRootOffY;
    this.tail[0].x=rx;this.tail[0].y=ry;this.tail[0].px=rx;this.tail[0].py=ry;
    if(dt<=1e-5)return;
    const reduced=this.cfg.reduceMotion;
    const freq=reduced?0:this.mood==='grumpy'?0.0076:this.mood==='playful' || this.mood==='alert'?0.0056:this.mood==='sleepy'?0.0014:this.mood==='affectionate' || this.mood==='proud'?0.0038:0.0026;
    const amp=reduced?0:this.mood==='grumpy'?4.8:this.mood==='playful' || this.mood==='alert'?4.0:this.mood==='sleepy'?1.1:this.mood==='affectionate' || this.mood==='proud'?3.4:2.5;
    const horizWave=!(this.pose==='run' || this.pose==='hop' || this.pose==='fall');
    const dt60=clamp(dt*60,0,4);
    const reducedDamp=reduced?Math.pow(0.65,dt60):0;
    const accelScale=this.pose==='dragged'?1.0:0.35;
    const accBaseX=reduced?0:clamp(-this.ax*0.0022*accelScale,-6.5,6.5);
    const accBaseY=reduced?0:clamp(-this.ay*0.0014*accelScale,-4.5,4.5);
    const hasLandingPulse=!reduced && this.landingImpact>0.01;
    const localVx=this.vx*this.facing;

    for(let i=1;i<TAIL_SEGMENTS;i++){
      const frac=i/(TAIL_SEGMENTS-1);
      const frac2=frac*frac;
      const off=tailRestOffset(this.pose,this.mood,frac,localVx);
      const spring=reduced?18.0:(17.0+(5.5-17.0)*frac*Math.sqrt(Math.sqrt(frac)));
      const pull=Math.min(0.55,spring*dt);
      const damp=reduced?reducedDamp:Math.pow(0.76+(0.90-0.76)*frac,dt60);

      const wave=amp===0?0:Math.sin(this.clockMs*freq-frac*2.1)*amp*frac2;
      let tx=rx+this.facing*off.x+(horizWave?wave:0)+accBaseX*frac2;
      let ty=ry+off.y+(horizWave?wave*0.25:wave)+accBaseY*frac2;

      if(hasLandingPulse){
        const localT=this.landingWaveMs*0.001-frac*0.075;
        if(localT>0){
          const landWave=Math.sin(localT*26.0)*Math.exp(-localT*10.5)*this.landingImpact*4.5*(0.35+0.65*frac);
          ty+=landWave;
        }
      }

      if(frac>=0.65){
        const tipU=(frac-0.65)/0.35;
        const tipW=tipU*tipU*this.tailTipCurl*(this.pose==='nap'?0.35:1.0);
        tx+=this.facing*tipW*3.8;
        ty-=tipW*4.4;
      }

      const n=this.tail[i];
      const nvx=clamp((n.x-n.px)*damp,-14,14);
      const nvy=clamp((n.y-n.py)*damp,-14,14);
      n.px=n.x;n.py=n.y;
      n.x+=nvx+(tx-n.x)*pull;
      n.y+=nvy+(ty-n.y)*pull;
    }

    for(let iter=0;iter<TAIL_RELAX_ITERS;iter++){
      this.tail[0].x=rx;this.tail[0].y=ry;
      for(let i=1;i<TAIL_SEGMENTS;i++){
        const a=this.tail[i-1],b=this.tail[i];
        const dx=b.x-a.x,dy=b.y-a.y;
        const d=Math.sqrt(dx*dx+dy*dy);
        if(!Number.isFinite(d) || d<0.0001){
          b.x=a.x-this.facing*TAIL_SEG_LEN;
          b.y=a.y;
          continue;
        }
        const diff=(d-TAIL_SEG_LEN)/d;
        if(i===1){
          b.x-=dx*diff;
          b.y-=dy*diff;
        }else{
          const frac=i/(TAIL_SEGMENTS-1);
          const wA=0.22+0.16*frac;
          const wB=1-wA;
          a.x+=dx*diff*wA;
          a.y+=dy*diff*wA;
          b.x-=dx*diff*wB;
          b.y-=dy*diff*wB;
        }
      }
      for(let i=2;i<TAIL_SEGMENTS;i++){
        const p0=this.tail[i-2],p1=this.tail[i-1],p2=this.tail[i];
        const v1x=p1.x-p0.x,v1y=p1.y-p0.y;
        const v2x=p2.x-p1.x,v2y=p2.y-p1.y;
        const l1=Math.sqrt(v1x*v1x+v1y*v1y);
        const l2=Math.sqrt(v2x*v2x+v2y*v2y);
        if(l1>0.0001 && l2>0.0001 && clampTailBend(v1x,v1y,l1,v2x,v2y,l2,COS_MAX_TAIL_BEND,SIN_MAX_TAIL_BEND)){
          p2.x+=(p1.x+tailBendScratch.x-p2.x)*0.65;
          p2.y+=(p1.y+tailBendScratch.y-p2.y)*0.65;
        }
      }
    }

    this.tail[0].x=rx;this.tail[0].y=ry;
    let prevUx=-this.facing,prevUy=0;
    for(let i=1;i<TAIL_SEGMENTS;i++){
      const a=this.tail[i-1],b=this.tail[i];
      const dx=b.x-a.x,dy=b.y-a.y;
      const d=Math.sqrt(dx*dx+dy*dy);
      let ux:number,uy:number;
      if(!Number.isFinite(d) || d<0.0001){
        ux=prevUx;uy=prevUy;
      }else{
        ux=dx/d;uy=dy/d;
        if(i>=2 && clampTailBend(prevUx,prevUy,1,ux,uy,1,COS_HARD_TAIL_BEND,SIN_HARD_TAIL_BEND)){
          ux=tailBendScratch.x;
          uy=tailBendScratch.y;
        }
      }
      b.x=a.x+ux*TAIL_SEG_LEN;
      b.y=a.y+uy*TAIL_SEG_LEN;
      prevUx=ux;prevUy=uy;
      if(!Number.isFinite(b.px) || !Number.isFinite(b.py)){
        b.px=b.x;b.py=b.y;
      }
    }
  }

  private stepWisps(dtMs:number,dt:number){
    const coreY=this.y-22,floor=this.floorY();
    const next:FallbackWisp[]=[];
    for(let i=0;i<this.wisps.length;i++){
      const w=this.wisps[i];
      const scale=this.cfg.reduceMotion?0.25:w.state==='sleeping'?0.2:w.state==='error'?1.9:w.state==='done'?2.2:1;
      w.phase=(w.phase+w.speed*scale*dt)%TAU;
      let tx=this.x+Math.cos(w.phase)*w.rx,ty=coreY+Math.sin(w.phase)*w.ry-8;
      if(w.state==='sleeping'){
        const slot=i-(this.wisps.length-1)*0.5;
        tx=this.x+slot*16-this.facing*24;
        ty=Math.min(floor-4,this.y-6)+Math.sin(w.phase)*1.6;
      }else if(w.state==='done'){
        w.merge=Math.min(1,w.merge+dtMs/850);
        tx=this.x+Math.cos(w.phase)*w.rx*(1-w.merge);
        ty=coreY+Math.sin(w.phase)*w.ry*(1-w.merge);
      }
      const pull=Math.min(1,7.5*dt);
      w.x+=(tx-w.x)*pull;w.y+=(ty-w.y)*pull;
      if(!(w.state==='done' && w.merge>=1))next.push(w);
    }
    this.wisps=next;
  }

  private snapshot():PetFrameSnapshot{
    const tailPoints:PetPoint2D[]=this.tail.map(n=>({x:n.x,y:n.y}));
    const wisps:PetWispFrame[]=this.wisps.map(w=>({
      id:w.id,workspace:w.workspace,state:w.state,x:w.x,y:w.y,phase:w.phase,sleeping:w.state==='sleeping'
    }));
    const packets:PetPacketFrame[]=this.packets.map(p=>{
      const t=clamp(p.age/p.life,0,1),inv=1-t;
      return {
        x:inv*inv*p.sx+2*inv*t*p.cx+t*t*p.ex,
        y:inv*inv*p.sy+2*inv*t*p.cy+t*t*p.ey,
        alpha:Math.sin(t*Math.PI)
      };
    });
    const pawprints:PetPawprintFrame[]=this.pawprints
      .filter(p=>p.remaining>0)
      .map(p=>({x:p.x,y:p.y,angle:p.angle,alpha:clamp(p.remaining/PAWPRINT_LIFE_MS,0,1)*0.28}));
    const toy:PetToySnapshot|null=this.toy
      ? {
        kind:this.toy.kind,
        x:this.toy.x,
        y:this.toy.y,
        vx:this.toy.vx,
        vy:this.toy.vy,
        radius:this.toy.radius,
        ttlMs:Math.max(0,this.toy.ttlMs)
      }
      : null;
    return {
      x:this.x,y:this.y,vx:this.vx,vy:this.vy,
      ax:this.ax,ay:this.ay,
      grounded:this.isSnapshotGrounded(),
      landingImpact:this.landingImpact,
      tailTipCurl:this.tailTipCurl,
      facing:this.facing,
      pose:this.pose,mood:this.mood,morph:this.morph,
      earAngleL:this.earAngleL,earAngleR:this.earAngleR,
      eyeOffsetX:this.eyeOffsetX,eyeOffsetY:this.eyeOffsetY,
      tailPoints,wisps,packets,pawprints,
      auraIntensity:this.auraIntensity,auraKind:this.auraKind,
      perchedId:this.perchedId,
      toy
    };
  }

  dispose():void{
    this.landmarks=[];this.avoidZones=[];this.wisps=[];this.packets=[];this.toy=null;
  }
}

/** Creates a PetSimulationEngine preferring the Rust native class with a lightweight TS fallback for web preview. */
export function createPetSimulation(seed?:number|null):PetSimulationAdapter{
  const NativeCtor=getNativePetSimulationEngine();
  if(NativeCtor){
    const inner=new NativeCtor(seed??null);
    return {
      nativeBacked:true,
      configure:opts=>inner.configure(opts),
      setLandmarks:rects=>inner.setLandmarks(rects),
      setAvoidZones:rects=>inner.setAvoidZones(rects),
      setPointer:(x,y,active)=>inner.setPointer(x,y,active),
      setSwarm:wisps=>inner.setSwarm(wisps),
      applySignal:event=>inner.applySignal(event),
      step:dtMs=>inner.step(dtMs),
      dispose:()=>inner.dispose?.()
    };
  }
  return new FallbackPetSimulation(seed);
}
