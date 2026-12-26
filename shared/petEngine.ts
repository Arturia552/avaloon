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
  type PetWispFrame,
  type PetWispInput
} from './pet';

export interface PetSimulationAdapter extends NativePetSimulationEngine{
  readonly nativeBacked:boolean;
  dispose():void;
}

const TAIL_SEGMENTS=6;
const TAIL_SEG_LEN=6.5;
const PAWPRINT_CAP=18;
const PAWPRINT_LIFE_MS=4200;
const PAWPRINT_STEP_PX=22;
const PACKET_LIFE_MS=900;
const GRAVITY=980;
const EDGE_MARGIN_X=26;
const PET_HALF_W=24;
const PET_HEIGHT=44;
const TAU=Math.PI*2;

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
  private target:{x:number;y:number;landmarkId:string|null;pose:PetPose}|null=null;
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

  constructor(seed?:number|null){
    this.rng=((typeof seed==='number' && Number.isFinite(seed)?seed|0:0x5EEDCAFE) || 0x5EEDCAFE)>>>0;
    this.x=Math.max(EDGE_MARGIN_X+PET_HALF_W,this.cfg.viewportWidth-120);
    this.y=this.floorY();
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

  private floorY():number{
    const pad=this.cfg.isMobile?12:10;
    return Math.max(this.cfg.safeTop+PET_HEIGHT+8,this.cfg.viewportHeight-this.cfg.safeBottom-this.cfg.keyboardHeight-pad);
  }

  private resetTail(){
    this.tail=[];
    for(let i=0;i<TAIL_SEGMENTS;i++){
      const nx=this.x-this.facing*(14+i*TAIL_SEG_LEN);
      const ny=this.y-11-i*1.5;
      this.tail.push({x:nx,y:ny,px:nx,py:ny});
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
      this.vx=0;this.vy=0;this.dragged=false;this.target=null;
      for(const p of this.pawprints)p.remaining=0;
    }
    this.clampBounds();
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
  }

  setAvoidZones(rects:PetAvoidZone[]):void{
    this.avoidZones=rects.filter(r=>r && r.width>=8 && r.height>=8).slice(0,16);
  }

  setPointer(x:number,y:number,active:boolean):void{
    this.pointerX=finiteOr(x,this.pointerX);
    this.pointerY=finiteOr(y,this.pointerY);
    this.pointerActive=Boolean(active);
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
      if(lm)this.target={x:lm.x+lm.width*0.5,y:lm.y,landmarkId:lm.id,pose:'bristle'};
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
      const lm=this.landmarks.find(l=>l.kind==='sidebar' || l.id==='sidebar');
      this.target=lm
        ? {x:Math.max(EDGE_MARGIN_X+PET_HALF_W,lm.x+lm.width-18),y:Math.min(this.floorY(),lm.y+lm.height*0.35),landmarkId:lm.id,pose:'peek'}
        : {x:EDGE_MARGIN_X+PET_HALF_W,y:this.floorY(),landmarkId:null,pose:'peek'};
    }else if(kind==='forage_return'){
      this.mood='proud';this.moodDecayMs=hold??7500;this.pose='celebrate';this.poseLockMs=hold??1800;
      const lm=this.landmarks.find(l=>l.kind==='composer' || l.id==='composer');
      if(lm)this.target={x:lm.x+lm.width*0.82,y:lm.y,landmarkId:lm.id,pose:'perch'};
    }else if(kind==='jump_to'){
      this.dragged=false;this.perchedId=null;this.target=null;this.vx=0;this.vy=0;
      if(event.targetX!=null)this.x=finiteOr(event.targetX,this.x);
      if(event.targetY!=null)this.y=finiteOr(event.targetY,this.y);
      this.clampBounds();this.resetTail();
      const nextPose=parsePose(event.pose);
      if(nextPose)this.pose=nextPose;
    }else if(kind==='rest_offline'){
      this.dragged=false;this.target=null;this.vx=0;this.vy=0;this.mood='sleepy';this.moodDecayMs=30000;
      this.pose='nap';this.poseLockMs=6000;this.targetMorph=0;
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
        this.target={x:finiteOr(event.targetX,this.x),y:finiteOr(event.targetY,this.floorY()),landmarkId:null,pose:this.pose};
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
    return this.perchedId!==null || Math.abs(this.y-this.floorY())<=1;
  }

  private depositPaw(){
    if(this.cfg.reduceMotion || this.cfg.focusMode==='hidden')return;
    const lat=this.pawLeft?-3:3;
    this.pawLeft=!this.pawLeft;
    this.pawprints[this.pawHead]={
      x:this.x,y:this.y+lat*0.25,angle:this.facing>=0?0.12:Math.PI-0.12,remaining:PAWPRINT_LIFE_MS
    };
    this.pawHead=(this.pawHead+1)%PAWPRINT_CAP;
  }

  step(dtMs:number):PetFrameSnapshot{
    const clampedMs=clamp(finiteOr(dtMs,16.67),0,50);
    const dt=clampedMs/1000;
    this.clockMs+=clampedMs;

    if(this.cfg.focusMode!=='hidden'){
      this.earTwitchMs=Math.max(0,this.earTwitchMs-clampedMs);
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
        this.vx=0;this.vy=0;this.target=null;
        if(!this.perchedId)this.y=this.floorY();
        this.clampBounds();
      }else if(this.dragged){
        this.vx=(this.dragX-this.x)*18;
        this.vy=(this.dragY-this.y)*18;
        this.x+=this.vx*dt;this.y+=this.vy*dt;
        if(Math.abs(this.vx)>8)this.facing=this.vx>=0?1:-1;
        this.pose='dragged';
        this.clampBounds();
      }else{
        this.stepAutonomyAndMove(clampedMs,dt);
      }

      const smooth=Math.min(1,10*dt);
      const hx=this.x+this.facing*6,hy=this.y-26;
      let tex=this.facing*0.22,tey=0;
      if(this.pointerActive){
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
      this.stepTail(dt);
      for(const p of this.pawprints)if(p.remaining>0)p.remaining=Math.max(0,p.remaining-clampedMs);
      this.packets=this.packets.filter(p=>{p.age+=clampedMs;return p.age<p.life;});
    }

    this.stepWisps(clampedMs,dt);
    return this.snapshot();
  }

  private stepAutonomyAndMove(dtMs:number,dt:number){
    const bodyY=this.y-PET_HEIGHT*0.5;
    if(this.cfg.focusMode==='edge' && !this.target && this.x>96 && this.x<this.cfg.viewportWidth-96){
      const tx=this.x<this.cfg.viewportWidth*0.5?EDGE_MARGIN_X+PET_HALF_W+8:this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W-8;
      this.target={x:tx,y:this.floorY(),landmarkId:null,pose:'peek'};
    }else if(this.cfg.focusMode==='active' && !this.target){
      const hit=this.avoidZones.find(z=>this.x>=z.x-16 && this.x<=z.x+z.width+16 && bodyY>=z.y-16 && bodyY<=z.y+z.height+16);
      if(hit){
        const tx=this.x<hit.x+hit.width*0.5?EDGE_MARGIN_X+PET_HALF_W+14:this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W-14;
        this.perchedId=null;this.poseLockMs=0;
        this.target={x:tx,y:this.floorY(),landmarkId:null,pose:'idle'};
      }
    }

    this.decisionMs-=dtMs;
    if(this.decisionMs<=0 && !this.target && this.poseLockMs<=0){
      const roll=this.nextRand();
      if(this.cfg.focusMode==='edge'){
        const tx=this.x<this.cfg.viewportWidth*0.5?EDGE_MARGIN_X+PET_HALF_W+8:this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W-8;
        this.target={x:tx,y:this.floorY(),landmarkId:null,pose:'peek'};
        this.decisionMs=4500+this.nextRand()*3200;
      }else if(this.mood==='sleepy' || roll<0.18){
        this.pose='nap';this.poseLockMs=3800+this.nextRand()*2200;this.decisionMs=this.poseLockMs+1200;
      }else if(this.landmarks.length && roll<0.65){
        const lm=this.landmarks[Math.floor(this.nextRand()*this.landmarks.length)];
        const tx=lm.x+clamp(lm.width*0.2,16,48)+this.nextRand()*Math.max(0,lm.width-64);
        this.target={x:tx,y:lm.y,landmarkId:lm.id,pose:'perch'};
        this.decisionMs=3400+this.nextRand()*3000;
      }else{
        const minX=EDGE_MARGIN_X+PET_HALF_W,maxX=Math.max(minX,this.cfg.viewportWidth-EDGE_MARGIN_X-PET_HALF_W);
        this.target={x:minX+this.nextRand()*(maxX-minX),y:this.floorY(),landmarkId:null,pose:'idle'};
        this.decisionMs=2800+this.nextRand()*3200;
      }
    }

    const prevX=this.x,prevY=this.y;
    if(this.target){
      const dx=this.target.x-this.x,dy=this.target.y-this.y;
      if(Math.abs(dx)<10 && Math.abs(dy)<12){
        this.x=this.target.x;this.y=this.target.y;this.vx=0;this.vy=0;
        this.perchedId=this.target.landmarkId;this.pose=this.target.pose;this.target=null;
      }else{
        const speed=Math.abs(dx)>220?168:92;
        const desired=Math.sign(dx)*Math.min(speed,Math.abs(dx)*4);
        this.vx+=(desired-this.vx)*Math.min(1,9*dt);
        if(Math.abs(desired)>4)this.facing=desired>=0?1:-1;
        if(dy<-20 && this.isGrounded() && Math.abs(dx)<240){
          this.perchedId=null;this.vy=-clamp(Math.sqrt(2*GRAVITY*(-dy+28)),240,620);this.pose='hop';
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
      this.vx*=Math.pow(this.target?0.92:0.8,dt*60);
      if(Math.abs(this.vx)<3)this.vx=0;
    }
    this.x+=this.vx*dt;this.y+=this.vy*dt;

    if(this.vy>=0){
      for(const lm of this.landmarks){
        if(this.x>=lm.x+12 && this.x<=lm.x+lm.width-12 && prevY<=lm.y+6 && this.y>=lm.y){
          this.y=lm.y;this.vy=0;this.perchedId=lm.id;this.depositPaw();break;
        }
      }
    }
    if(this.y>=this.floorY()){this.y=this.floorY();this.vy=0;this.perchedId=null;}
    this.clampBounds();

    const moved=Math.abs(this.x-prevX);
    if(this.isGrounded() && moved>0.25 && this.morph<0.45){
      this.walkDist+=moved;
      if(this.walkDist>=PAWPRINT_STEP_PX){this.walkDist=0;this.depositPaw();}
    }
    if(this.poseLockMs<=0){
      if(!this.isGrounded())this.pose=this.vy<0?'hop':'fall';
      else if(Math.abs(this.vx)>125)this.pose='run';
      else if(Math.abs(this.vx)>14)this.pose='walk';
      else if(this.perchedId)this.pose='perch';
      else if(this.pose!=='nap' && this.pose!=='peek')this.pose='idle';
    }
  }

  private stepTail(dt:number){
    const rx=this.x-this.facing*14,ry=this.y-11;
    this.tail[0]={x:rx,y:ry,px:rx,py:ry};
    const amp=this.cfg.reduceMotion?0:this.mood==='grumpy'?16:this.mood==='playful'?12:7;
    for(let i=1;i<TAIL_SEGMENTS;i++){
      const n=this.tail[i];
      const vx=(n.x-n.px)*0.86,vy=(n.y-n.py)*0.86;
      n.px=n.x;n.py=n.y;
      const frac=i/(TAIL_SEGMENTS-1);
      n.x+=vx-this.facing*20*dt*dt*60+Math.sin(this.clockMs*0.003+frac*2.2)*amp*frac*dt;
      n.y+=vy-4.5*dt*dt*60;
    }
    for(let iter=0;iter<3;iter++){
      this.tail[0].x=rx;this.tail[0].y=ry;
      for(let i=1;i<TAIL_SEGMENTS;i++){
        const a=this.tail[i-1],b=this.tail[i];
        const dx=b.x-a.x,dy=b.y-a.y;
        const d=Math.max(0.0001,Math.hypot(dx,dy));
        const diff=(d-TAIL_SEG_LEN)/d;
        if(i===1){b.x-=dx*diff;b.y-=dy*diff;}
        else{a.x+=dx*diff*0.35;a.y+=dy*diff*0.35;b.x-=dx*diff*0.65;b.y-=dy*diff*0.65;}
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
      .map(p=>({x:p.x,y:p.y,angle:p.angle,alpha:clamp(p.remaining/PAWPRINT_LIFE_MS,0,1)*0.42}));
    return {
      x:this.x,y:this.y,vx:this.vx,vy:this.vy,facing:this.facing,
      pose:this.pose,mood:this.mood,morph:this.morph,
      earAngleL:this.earAngleL,earAngleR:this.earAngleR,
      eyeOffsetX:this.eyeOffsetX,eyeOffsetY:this.eyeOffsetY,
      tailPoints,wisps,packets,pawprints,
      auraIntensity:this.auraIntensity,auraKind:this.auraKind,
      perchedId:this.perchedId
    };
  }

  dispose():void{
    this.landmarks=[];this.avoidZones=[];this.wisps=[];this.packets=[];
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
