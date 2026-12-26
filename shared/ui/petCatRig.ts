import type {PetFrameSnapshot,PetMood,PetPose} from '../pet';
import {withAlpha} from './tokens';

const TAU=Math.PI*2;

export type CatPoint={x:number;y:number};

export type CatPalette={
  ink:string;
  inkLit?:string;
  inkDeep?:string;
  farInk:string;
  rimHighlight:string;
  innerEar:string;
  mint:string;
  mintSec:string;
  irisDeep?:string;
  irisGlow?:string;
  accent:string;
  paper:string;
  whisker:string;
  dark:boolean;
};

export interface CatCanvasGradient{
  addColorStop(offset:number,color:string):void;
}

/** Subset of Canvas2D supported identically by NSH Canvas and HTML5 Canvas. */
export interface CatCanvas2D{
  fillStyle:string|object;
  strokeStyle:string|object;
  lineWidth:number|object;
  lineCap:'butt'|'round'|'square';
  lineJoin:'miter'|'round'|'bevel';
  globalAlpha:number|object;
  save():void;
  restore():void;
  translate(x:number,y:number):void;
  scale(x:number,y:number):void;
  rotate(angle:number):void;
  beginPath():void;
  closePath():void;
  moveTo(x:number,y:number):void;
  lineTo(x:number,y:number):void;
  quadraticCurveTo(cpx:number,cpy:number,x:number,y:number):void;
  bezierCurveTo(cp1x:number,cp1y:number,cp2x:number,cp2y:number,x:number,y:number):void;
  arc(x:number,y:number,r:number,start:number,end:number,ccw?:boolean):void;
  ellipse(x:number,y:number,rx:number,ry:number,rot:number,start:number,end:number,ccw?:boolean):void;
  fill():void;
  stroke():void;
  clip?():void;
  createLinearGradient?(x0:number,y0:number,x1:number,y1:number):CatCanvasGradient;
  createRadialGradient?(x0:number,y0:number,r0:number,x1:number,y1:number,r1:number):CatCanvasGradient;
}

export type CatRigPose={
  shX:number;
  shY:number;
  hipX:number;
  hipY:number;
  spineArch:number;
  thoracicFlex?:number;
  lumbarFlex?:number;
  bellyTuck:number;
  chestR:number;
  hipR:number;
  headX:number;
  headY:number;
  headRot:number;
  neckCurveX:number;
  neckCurveY:number;
  frontNearX:number;
  frontNearY:number;
  frontNearPawRot:number;
  frontFarX:number;
  frontFarY:number;
  frontFarPawRot:number;
  hindNearX:number;
  hindNearY:number;
  hindNearPawRot:number;
  hindFarX:number;
  hindFarY:number;
  hindFarPawRot:number;
  sitBlend:number;
  napBlend:number;
  bristleBlend:number;
  bodyScaleX:number;
  bodyScaleY:number;
  bodyRot:number;
};

type Spring1D={
  val:number;
  vel:number;
};

type FootLockState={
  planted:boolean;
  worldX:number;
  swingStartX:number;
  swingTargetX:number;
  swingT:number;
  swingDur:number;
  liftY:number;
  delaySec:number;
};

type CatFootLocks={
  frontNear:FootLockState;
  frontFar:FootLockState;
  hindNear:FootLockState;
  hindFar:FootLockState;
};

type CatTurnState={
  active:boolean;
  fromHead:number;
  fromBody:number;
  toSign:1|-1;
  elapsed:number;
  duration:number;
  progress:number;
  headFacing:number;
  bodyFacing:number;
};

type CatRigSprings={
  shX:Spring1D;
  shY:Spring1D;
  hipX:Spring1D;
  hipY:Spring1D;
  spineArch:Spring1D;
  thoracicFlex:Spring1D;
  lumbarFlex:Spring1D;
  bellyTuck:Spring1D;
  headX:Spring1D;
  headY:Spring1D;
  headRot:Spring1D;
  neckCurveX:Spring1D;
  neckCurveY:Spring1D;
  bodyScaleX:Spring1D;
  bodyScaleY:Spring1D;
  bodyRot:Spring1D;
  dragFN:Spring1D;
  dragFF:Spring1D;
  dragHN:Spring1D;
  dragHF:Spring1D;
  dragBody:Spring1D;
  dragAy:Spring1D;
};

type CatMicroState={
  rng:number;
  breathPhase:number;
  breathSpeed:number;
  earTimer:number;
  earNextAt:number;
  earDur:number;
  earElapsed:number;
  earActive:boolean;
  earAmpL:number;
  earAmpR:number;
  earDelayR:number;
  earOffsetL:number;
  earOffsetR:number;
  shiftTimer:number;
  shiftNextAt:number;
  shiftX:number;
  shiftY:number;
  headTilt:number;
  gazeTimer:number;
  gazeNextAt:number;
  gazeHold:number;
  gazeX:number;
  gazeY:number;
  doubleBlinkPending:boolean;
};

export type CatAnimState={
  initialized:boolean;
  lastNowMs:number;
  lastFrameX:number;
  lastFrameY:number;
  lastVx:number;
  lastVy:number;
  lastFacing:number;
  lastPose:PetPose;
  wasGrounded:boolean;
  lastLandingImpact:number;
  lastReducedMotion:boolean;
  worldScale:number;
  timeSec:number;
  gaitPhase:number;
  stopSettle:number;
  landingPhase:number;
  blinkClock:number;
  nextBlinkAt:number;
  blinkOpen:number;
  turn:CatTurnState;
  feet:CatFootLocks;
  springs:CatRigSprings;
  micro:CatMicroState;
  rig:CatRigPose;
};

const TELEPORT_RESET_DIST=64;
const DEFAULT_SPRITE_SCALE=1.18;

function clamp(v:number,min:number,max:number):number{
  return Math.max(min,Math.min(max,v));
}

function lerp(a:number,b:number,t:number):number{
  return a+(b-a)*t;
}

function smoothstep(edge0:number,edge1:number,x:number):number{
  const t=clamp((x-edge0)/Math.max(0.0001,edge1-edge0),0,1);
  return t*t*(3-2*t);
}

/** Unconditionally stable implicit second-order spring-damper integrator (zero allocation). */
function stepSpring(s:Spring1D,target:number,omega:number,zeta:number,dt:number):number{
  if(dt<=0)return s.val;
  const f=1+2*dt*zeta*omega;
  const hoo=dt*omega*omega;
  const hhoo=dt*hoo;
  const detInv=1/(f+hhoo);
  const nextVal=(f*s.val+dt*s.vel+hhoo*target)*detInv;
  const nextVel=(s.vel+hoo*(target-s.val))*detInv;
  s.val=Number.isFinite(nextVal)?nextVal:target;
  s.vel=Number.isFinite(nextVel)?nextVel:0;
  return s.val;
}

function snapSpring(s:Spring1D,value:number):void{
  s.val=value;
  s.vel=0;
}

function nextMicroRand(micro:CatMicroState):number{
  let x=micro.rng>>>0;
  x^=x<<13;
  x^=x>>>17;
  x^=x<<5;
  micro.rng=(x>>>0) || 0x5A17C471;
  return micro.rng/0x100000000;
}

function createFootLock():FootLockState{
  return {
    planted:true,
    worldX:0,
    swingStartX:0,
    swingTargetX:0,
    swingT:0,
    swingDur:0.16,
    liftY:4.2,
    delaySec:0
  };
}

function makeLinearPaint(
  cx:CatCanvas2D,
  x0:number,
  y0:number,
  x1:number,
  y1:number,
  stops:readonly (readonly [number,string])[],
  fallback:string
):string|object{
  if(!cx.createLinearGradient)return fallback;
  const g=cx.createLinearGradient(x0,y0,x1,y1);
  for(const [stop,col] of stops)g.addColorStop(stop,col);
  return g;
}

function makeRadialPaint(
  cx:CatCanvas2D,
  x0:number,
  y0:number,
  r0:number,
  x1:number,
  y1:number,
  r1:number,
  stops:readonly (readonly [number,string])[],
  fallback:string
):string|object{
  if(!cx.createRadialGradient)return fallback;
  const g=cx.createRadialGradient(x0,y0,r0,x1,y1,r1);
  for(const [stop,col] of stops)g.addColorStop(stop,col);
  return g;
}

function resolvePaletteTones(palette:CatPalette){
  return {
    lit:palette.inkLit??(palette.dark?'#253149':'#21293d'),
    deep:palette.inkDeep??(palette.dark?'#0c101a':'#090c14'),
    irisDeep:palette.irisDeep??'#136b5e',
    irisGlow:palette.irisGlow??'#b4ffec'
  };
}

/** Computes the local rump tail-attachment anchor matching the engine's Verlet tail root. */
export function rigTailRootLocal(pose:PetPose):CatPoint{
  switch(pose){
    case 'idle':
    case 'perch':
      return {x:-8.5,y:-8.5};
    case 'walk':
      return {x:-11.0,y:-18.0};
    case 'run':
      return {x:-12.8,y:-18.4};
    case 'hop':
      return {x:-11.0,y:-15.4};
    case 'fall':
      return {x:-11.0,y:-20.5};
    case 'stretch':
      return {x:-10.8,y:-22.8};
    case 'nap':
      return {x:-9.5,y:-6.5};
    case 'bristle':
      return {x:-10.8,y:-21.5};
    case 'celebrate':
      return {x:-8.5,y:-10.5};
    case 'dragged':
      return {x:-4.2,y:-9.5};
    case 'peek':
      return {x:-10.5,y:-12.8};
    case 'orb':
      return {x:-7.5,y:-16.0};
  }
}

/** Evaluates a single leg's foot offset along a 0..1 gait cycle (stance on ground, arched swing off ground). */
function evalGaitFoot(
  phase:number,
  offset:number,
  strideX:number,
  liftY:number,
  stanceFrac:number
):{dx:number;dy:number;pawRot:number}{
  const u=((phase+offset)%1+1)%1;
  if(u<stanceFrac){
    const s=u/stanceFrac;
    return {
      dx:lerp(strideX,-strideX,s),
      dy:0,
      pawRot:s>0.84?(s-0.84)*1.15:0
    };
  }
  const s=(u-stanceFrac)/(1-stanceFrac);
  const swingSin=Math.sin(s*Math.PI);
  const smooth=0.5-0.5*Math.cos(s*Math.PI);
  return {
    dx:lerp(-strideX,strideX,smooth),
    dy:-swingSin*liftY,
    pawRot:s<0.55?0.34*swingSin:-0.14*swingSin
  };
}

/** Computes target skeletal joint positions for any PetPose, mood, gait phase, and elapsed time. */
export function computeTargetRigPose(
  frame:PetFrameSnapshot,
  gaitPhase:number,
  timeSec:number,
  reducedMotion:boolean
):CatRigPose{
  const breath=reducedMotion?0:Math.sin(timeSec*2.3);
  const purr=reducedMotion?0:(frame.mood==='affectionate'?Math.sin(timeSec*26)*0.26:0);
  const eyeY=clamp(frame.eyeOffsetY,-1,1);
  const eyeX=clamp(frame.eyeOffsetX*frame.facing,-1,1);

  if(frame.pose==='walk'){
    // Four-beat feline lateral walk with compact supple spine and gliding paw clearance.
    const nh=evalGaitFoot(gaitPhase,0.0,6.0,4.1,0.60);
    const nf=evalGaitFoot(gaitPhase,0.28,6.2,4.3,0.60);
    const fh=evalGaitFoot(gaitPhase,0.50,5.8,4.0,0.60);
    const ff=evalGaitFoot(gaitPhase,0.78,6.0,4.2,0.60);
    const shBob=Math.sin(gaitPhase*TAU*2-0.4)*0.82;
    const hipBob=Math.sin(gaitPhase*TAU*2+1.2)*0.90;
    const headBob=Math.sin(gaitPhase*TAU*2-0.9)*0.48;
    return {
      shX:7.2,
      shY:-17.6+shBob,
      hipX:-8.6,
      hipY:-17.8+hipBob,
      spineArch:2.0+(hipBob-shBob)*0.35,
      thoracicFlex:(shBob-hipBob)*0.55,
      lumbarFlex:(hipBob-shBob)*0.60,
      bellyTuck:1.3,
      chestR:7.1,
      hipR:7.5,
      headX:14.0,
      headY:-26.2+headBob,
      headRot:0.04+eyeY*0.1+headBob*0.022,
      neckCurveX:10.8,
      neckCurveY:-21.8,
      frontNearX:7.7+nf.dx,
      frontNearY:nf.dy,
      frontNearPawRot:nf.pawRot,
      frontFarX:6.8+ff.dx,
      frontFarY:ff.dy,
      frontFarPawRot:ff.pawRot,
      hindNearX:-8.8+nh.dx,
      hindNearY:nh.dy,
      hindNearPawRot:nh.pawRot,
      hindFarX:-7.9+fh.dx,
      hindFarY:fh.dy,
      hindFarPawRot:fh.pawRot,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1,
      bodyScaleY:1,
      bodyRot:0.012
    };
  }

  if(frame.pose==='run'){
    // Rotary bounding gallop with dynamic spine flexion and extension.
    const nh=evalGaitFoot(gaitPhase,0.0,9.4,6.6,0.38);
    const fh=evalGaitFoot(gaitPhase,0.11,8.8,6.2,0.38);
    const nf=evalGaitFoot(gaitPhase,0.50,9.8,6.8,0.38);
    const ff=evalGaitFoot(gaitPhase,0.61,9.0,6.4,0.38);
    const flex=Math.sin(gaitPhase*TAU);
    const lift=Math.max(0,-Math.cos(gaitPhase*TAU))*2.6;
    const stretch=flex*2.0;
    return {
      shX:8.4+stretch,
      shY:-17.8-lift+flex*1.25,
      hipX:-9.4-stretch,
      hipY:-18.0-lift-flex*1.25,
      spineArch:-flex*3.2+1.5,
      thoracicFlex:-flex*1.65,
      lumbarFlex:-flex*2.15,
      bellyTuck:1.7-flex*0.55,
      chestR:7.0,
      hipR:7.4,
      headX:16.0+stretch*0.85,
      headY:-24.4-lift*0.65+flex*0.75,
      headRot:0.09-flex*0.045,
      neckCurveX:12.4+stretch,
      neckCurveY:-21.0-lift,
      frontNearX:8.8+nf.dx,
      frontNearY:nf.dy-lift*0.42,
      frontNearPawRot:nf.pawRot,
      frontFarX:7.6+ff.dx,
      frontFarY:ff.dy-lift*0.42,
      frontFarPawRot:ff.pawRot,
      hindNearX:-9.6+nh.dx,
      hindNearY:nh.dy-lift*0.42,
      hindNearPawRot:nh.pawRot,
      hindFarX:-8.4+fh.dx,
      hindFarY:fh.dy-lift*0.42,
      hindFarPawRot:fh.pawRot,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1.03,
      bodyScaleY:0.98,
      bodyRot:0.045-flex*0.055
    };
  }

  if(frame.pose==='hop'){
    return {
      shX:8.0,
      shY:-22.0,
      hipX:-8.6,
      hipY:-16.2,
      spineArch:1.8,
      bellyTuck:1.2,
      chestR:7.0,
      hipR:7.5,
      headX:14.4,
      headY:-30.0,
      headRot:-0.11,
      neckCurveX:11.4,
      neckCurveY:-25.8,
      frontNearX:16.8,
      frontNearY:-12.4,
      frontNearPawRot:0.42,
      frontFarX:14.2,
      frontFarY:-10.0,
      frontFarPawRot:0.38,
      hindNearX:-15.2,
      hindNearY:-1.6,
      hindNearPawRot:0.48,
      hindFarX:-12.6,
      hindFarY:-3.8,
      hindFarPawRot:0.44,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1.02,
      bodyScaleY:1.02,
      bodyRot:-0.075
    };
  }

  if(frame.pose==='fall'){
    return {
      shX:7.8,
      shY:-18.4,
      hipX:-8.6,
      hipY:-21.0,
      spineArch:3.8,
      bellyTuck:1.5,
      chestR:7.0,
      hipR:7.4,
      headX:14.4,
      headY:-25.4,
      headRot:0.14,
      neckCurveX:11.2,
      neckCurveY:-21.8,
      frontNearX:13.8,
      frontNearY:-3.0,
      frontNearPawRot:0.2,
      frontFarX:11.0,
      frontFarY:-4.4,
      frontFarPawRot:0.18,
      hindNearX:-11.8,
      hindNearY:-4.0,
      hindNearPawRot:0.28,
      hindFarX:-8.8,
      hindFarY:-5.4,
      hindFarPawRot:0.24,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1,
      bodyScaleY:1,
      bodyRot:0.055
    };
  }

  if(frame.pose==='stretch'){
    // Iconic cat front-down, rump-high stretch.
    const sway=reducedMotion?0:Math.sin(timeSec*2.8)*0.75;
    return {
      shX:7.2,
      shY:-9.4+sway*0.32,
      hipX:-8.8,
      hipY:-22.0-sway*0.42,
      spineArch:-3.4,
      thoracicFlex:-1.4,
      lumbarFlex:0.8,
      bellyTuck:-0.3,
      chestR:6.8,
      hipR:7.5,
      headX:12.8,
      headY:-14.8+sway*0.32,
      headRot:-0.1,
      neckCurveX:10.2,
      neckCurveY:-12.0,
      frontNearX:19.6,
      frontNearY:0,
      frontNearPawRot:0,
      frontFarX:16.8,
      frontFarY:0,
      frontFarPawRot:0,
      hindNearX:-10.2,
      hindNearY:0,
      hindNearPawRot:0,
      hindFarX:-7.2,
      hindFarY:0,
      hindFarPawRot:0,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1.03,
      bodyScaleY:1,
      bodyRot:0
    };
  }

  if(frame.pose==='nap'){
    const sleepBreath=reducedMotion?0:Math.sin(timeSec*1.35);
    return {
      shX:2.8,
      shY:-9.2-sleepBreath*0.58,
      hipX:-8.0,
      hipY:-9.4-sleepBreath*0.5,
      spineArch:6.8+sleepBreath*0.6,
      bellyTuck:-2.4,
      chestR:7.4,
      hipR:8.3,
      headX:9.4,
      headY:-9.8-sleepBreath*0.28,
      headRot:0.2,
      neckCurveX:6.4,
      neckCurveY:-9.4,
      frontNearX:13.2,
      frontNearY:-0.6,
      frontNearPawRot:0,
      frontFarX:9.2,
      frontFarY:-0.6,
      frontFarPawRot:0,
      hindNearX:-4.2,
      hindNearY:-0.6,
      hindNearPawRot:0,
      hindFarX:-7.4,
      hindFarY:-0.6,
      hindFarPawRot:0,
      sitBlend:0.2,
      napBlend:1,
      bristleBlend:0,
      bodyScaleX:1.02+sleepBreath*0.014,
      bodyScaleY:1-sleepBreath*0.014,
      bodyRot:0
    };
  }

  if(frame.pose==='bristle'){
    const tremble=reducedMotion?0:Math.sin(timeSec*34)*0.36;
    return {
      shX:7.0,
      shY:-18.8+tremble,
      hipX:-8.2,
      hipY:-20.0-tremble,
      spineArch:9.8,
      thoracicFlex:1.6,
      lumbarFlex:1.9,
      bellyTuck:4.5,
      chestR:7.2,
      hipR:7.8,
      headX:13.6,
      headY:-22.6,
      headRot:0.13,
      neckCurveX:10.4,
      neckCurveY:-20.6,
      frontNearX:9.2,
      frontNearY:0,
      frontNearPawRot:0,
      frontFarX:6.2,
      frontFarY:0,
      frontFarPawRot:0,
      hindNearX:-9.6,
      hindNearY:0,
      hindNearPawRot:0,
      hindFarX:-6.6,
      hindFarY:0,
      hindFarPawRot:0,
      sitBlend:0,
      napBlend:0,
      bristleBlend:1,
      bodyScaleX:0.98,
      bodyScaleY:1.04,
      bodyRot:0
    };
  }

  if(frame.pose==='celebrate'){
    const bounce=reducedMotion?0:Math.abs(Math.sin(timeSec*7.5))*3.8;
    const batL=reducedMotion?0:Math.sin(timeSec*14.5)*3.4;
    const batR=reducedMotion?0:Math.sin(timeSec*14.5+Math.PI)*3.4;
    return {
      shX:4.6,
      shY:-22.2-bounce,
      hipX:-5.2,
      hipY:-10.2-bounce*0.72,
      spineArch:3.6,
      bellyTuck:-0.8,
      chestR:7.3,
      hipR:8.4,
      headX:7.0,
      headY:-32.8-bounce,
      headRot:-0.08+Math.sin(timeSec*7.5)*0.065,
      neckCurveX:6.0,
      neckCurveY:-27.6-bounce,
      frontNearX:13.4+batL*0.42,
      frontNearY:-20.2-bounce-batL*0.52,
      frontNearPawRot:0.32,
      frontFarX:11.0+batR*0.42,
      frontFarY:-22.0-bounce-batR*0.52,
      frontFarPawRot:0.32,
      hindNearX:-1.0,
      hindNearY:-0.5-bounce*0.52,
      hindNearPawRot:bounce>1.5?0.22:0,
      hindFarX:-4.2,
      hindFarY:-0.5-bounce*0.52,
      hindFarPawRot:bounce>1.5?0.18:0,
      sitBlend:0.9,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1,
      bodyScaleY:1.02,
      bodyRot:-0.035
    };
  }

  if(frame.pose==='dragged'){
    const swing=reducedMotion?0:clamp(frame.vx*0.0009,-0.26,0.26)+Math.sin(timeSec*6.0)*0.065;
    const dangle=reducedMotion?0:Math.sin(timeSec*6.0-0.7)*2.0;
    return {
      shX:1.2,
      shY:-24.8,
      hipX:-2.0,
      hipY:-10.0,
      spineArch:0.8,
      bellyTuck:-1.3,
      chestR:7.1,
      hipR:7.5,
      headX:3.2,
      headY:-35.0,
      headRot:swing*0.42,
      neckCurveX:2.3,
      neckCurveY:-30.0,
      frontNearX:8.4+dangle*0.5,
      frontNearY:-14.2,
      frontNearPawRot:0.72,
      frontFarX:5.0-dangle*0.4,
      frontFarY:-13.2,
      frontFarPawRot:0.72,
      hindNearX:-4.2+dangle*0.8,
      hindNearY:4.2,
      hindNearPawRot:0.82,
      hindFarX:-0.2-dangle*0.6,
      hindFarY:5.0,
      hindFarPawRot:0.82,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:0.96,
      bodyScaleY:1.05,
      bodyRot:swing
    };
  }

  if(frame.pose==='peek'){
    const sway=reducedMotion?0:Math.sin(timeSec*2.0)*0.55;
    return {
      shX:6.6,
      shY:-13.6+sway*0.32,
      hipX:-8.2,
      hipY:-12.8,
      spineArch:3.4,
      bellyTuck:0.4,
      chestR:7.0,
      hipR:7.7,
      headX:13.6,
      headY:-21.0+sway*0.42,
      headRot:0.07+eyeY*0.13,
      neckCurveX:10.4,
      neckCurveY:-17.2,
      frontNearX:12.0,
      frontNearY:0,
      frontNearPawRot:0,
      frontFarX:9.0,
      frontFarY:0,
      frontFarPawRot:0,
      hindNearX:-7.2,
      hindNearY:0,
      hindNearPawRot:0,
      hindFarX:-9.8,
      hindFarY:0,
      hindFarPawRot:0,
      sitBlend:0.35,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1,
      bodyScaleY:1,
      bodyRot:0.035
    };
  }

  // Default seated posture for idle, perch, and orb pre-morph.
  const isPerch=frame.pose==='perch';
  const headTilt=frame.mood==='curious'?0.12:frame.mood==='affectionate'?-0.10:eyeX*0.055;
  const frontShift=isPerch?1.0:0;
  return {
    shX:3.8+frontShift,
    shY:-19.6-breath*0.52+purr,
    hipX:-5.6,
    hipY:-9.4-breath*0.18,
    spineArch:4.4+breath*0.22,
    bellyTuck:-1.3,
    chestR:7.3,
    hipR:8.5,
    headX:6.0+frontShift+eyeX*0.9,
    headY:-30.4-breath*0.68+eyeY*0.78+purr,
    headRot:headTilt+eyeY*0.10,
    neckCurveX:5.0+frontShift,
    neckCurveY:-25.2-breath*0.5,
    frontNearX:7.2+frontShift,
    frontNearY:0,
    frontNearPawRot:0,
    frontFarX:3.9+frontShift,
    frontFarY:0,
    frontFarPawRot:0,
    hindNearX:-1.2,
    hindNearY:-0.3,
    hindNearPawRot:0,
    hindFarX:-4.4,
    hindFarY:-0.3,
    hindFarPawRot:0,
    sitBlend:1,
    napBlend:0,
    bristleBlend:0,
    bodyScaleX:1,
    bodyScaleY:1,
    bodyRot:isPerch?0.03:0
  };
}

function copyRigPoseInto(dst:CatRigPose,src:CatRigPose):void{
  Object.assign(dst,src);
  dst.thoracicFlex=src.thoracicFlex??0;
  dst.lumbarFlex=src.lumbarFlex??0;
}

function snapSpringsToRig(springs:CatRigSprings,rig:CatRigPose):void{
  snapSpring(springs.shX,rig.shX);
  snapSpring(springs.shY,rig.shY);
  snapSpring(springs.hipX,rig.hipX);
  snapSpring(springs.hipY,rig.hipY);
  snapSpring(springs.spineArch,rig.spineArch);
  snapSpring(springs.thoracicFlex,rig.thoracicFlex??0);
  snapSpring(springs.lumbarFlex,rig.lumbarFlex??0);
  snapSpring(springs.bellyTuck,rig.bellyTuck);
  snapSpring(springs.headX,rig.headX);
  snapSpring(springs.headY,rig.headY);
  snapSpring(springs.headRot,rig.headRot);
  snapSpring(springs.neckCurveX,rig.neckCurveX);
  snapSpring(springs.neckCurveY,rig.neckCurveY);
  snapSpring(springs.bodyScaleX,rig.bodyScaleX);
  snapSpring(springs.bodyScaleY,rig.bodyScaleY);
  snapSpring(springs.bodyRot,rig.bodyRot);
  snapSpring(springs.dragFN,0);
  snapSpring(springs.dragFF,0);
  snapSpring(springs.dragHN,0);
  snapSpring(springs.dragHF,0);
  snapSpring(springs.dragBody,0);
  snapSpring(springs.dragAy,0);
}

function snapFootToLocal(
  foot:FootLockState,
  frameX:number,
  localX:number,
  bodySign:1|-1,
  worldScale:number
):void{
  const wx=frameX+localX*bodySign*worldScale;
  foot.planted=true;
  foot.worldX=wx;
  foot.swingStartX=wx;
  foot.swingTargetX=wx;
  foot.swingT=0;
  foot.delaySec=0;
}

function snapAllFeetToRig(
  feet:CatFootLocks,
  frame:PetFrameSnapshot,
  rig:CatRigPose,
  bodySign:1|-1,
  worldScale:number
):void{
  snapFootToLocal(feet.frontNear,frame.x,rig.frontNearX,bodySign,worldScale);
  snapFootToLocal(feet.frontFar,frame.x,rig.frontFarX,bodySign,worldScale);
  snapFootToLocal(feet.hindNear,frame.x,rig.hindNearX,bodySign,worldScale);
  snapFootToLocal(feet.hindFar,frame.x,rig.hindFarX,bodySign,worldScale);
}

function snapTurnToFacing(turn:CatTurnState,facingSign:1|-1):void{
  turn.active=false;
  turn.fromHead=facingSign;
  turn.fromBody=facingSign;
  turn.toSign=facingSign;
  turn.elapsed=turn.duration;
  turn.progress=1;
  turn.headFacing=facingSign;
  turn.bodyFacing=facingSign;
}

function startFootSwing(
  foot:FootLockState,
  targetWorldX:number,
  dur:number,
  liftY:number,
  delaySec=0
):void{
  foot.planted=false;
  foot.swingStartX=foot.worldX;
  foot.swingTargetX=targetWorldX;
  foot.swingT=0;
  foot.swingDur=dur;
  foot.liftY=liftY;
  foot.delaySec=delaySec;
}

function maybeStartTuckSwing(
  foot:FootLockState,
  frameX:number,
  tx:number,
  delay:number,
  invScale:number,
  bodySign:1|-1,
  worldScale:number
):void{
  const curLx=(foot.worldX-frameX)*invScale*bodySign;
  if(foot.planted && Math.abs(curLx-tx)>2.1){
    startFootSwing(foot,frameX+tx*bodySign*worldScale,0.14,2.3,delay);
  }
}

function stepSingleFootLock(
  foot:FootLockState,
  pairFoot:FootLockState,
  frame:PetFrameSnapshot,
  homeLocalX:number,
  homeLocalY:number,
  strideX:number,
  liftY:number,
  stanceFrac:number,
  phaseOffset:number,
  gaitPhase:number,
  bodySign:1|-1,
  worldScale:number,
  dtSec:number,
  isRun:boolean,
  allowStep:boolean,
  out:{x:number;y:number;pawRot:number;swingHeight:number}
):void{
  const invScale=1/Math.max(0.25,worldScale);
  const vxLocal=frame.vx*bodySign*invScale;
  const speed=Math.abs(frame.vx);
  const leadLocal=clamp(vxLocal*(isRun?0.068:0.088),-strideX*0.95,strideX*0.95);
  const desiredWorldX=frame.x+(homeLocalX+leadLocal)*bodySign*worldScale;
  const maxReach=isRun?strideX*1.12:strideX*1.06;

  if(foot.planted){
    const curLocalX=(foot.worldX-frame.x)*invScale*bodySign;
    const errFromHome=curLocalX-homeLocalX;
    const moveDir=Math.abs(vxLocal)>3?Math.sign(vxLocal):1;
    const behindDist=-errFromHome*moveDir;
    const u=((gaitPhase+phaseOffset)%1+1)%1;
    const inSwingWindow=u>=stanceFrac && u<stanceFrac+0.22;
    const pairSafe=isRun || pairFoot.planted || pairFoot.swingT>0.58;
    const overstretched=Math.abs(errFromHome)>maxReach*1.16;

    if(allowStep && (overstretched || (pairSafe && (behindDist>maxReach*0.74 || (inSwingWindow && behindDist>strideX*0.20))))){
      const dur=isRun
        ? clamp(strideX*worldScale*1.45/Math.max(95,speed),0.085,0.16)
        : clamp(strideX*worldScale*1.55/Math.max(46,speed),0.11,0.25);
      const stagger=!isRun && overstretched && !pairFoot.planted && pairFoot.swingT<0.25?0.045:0;
      startFootSwing(foot,desiredWorldX,dur,liftY,stagger);
    }else{
      const clampedLocalX=clamp(curLocalX,homeLocalX-maxReach*1.28,homeLocalX+maxReach*1.28);
      if(clampedLocalX!==curLocalX){
        foot.worldX=frame.x+clampedLocalX*bodySign*worldScale;
      }
      const pushFrac=clamp((behindDist-strideX*0.35)/(strideX*0.75),0,1);
      out.x=clampedLocalX;
      out.y=homeLocalY;
      out.pawRot=pushFrac*0.22;
      out.swingHeight=0;
      return;
    }
  }

  // Active swing trajectory with parabolic clearance and adaptive forward landing target.
  if(foot.delaySec>0){
    foot.delaySec=Math.max(0,foot.delaySec-dtSec);
    const waitLocalX=clamp((foot.worldX-frame.x)*invScale*bodySign,homeLocalX-maxReach*1.25,homeLocalX+maxReach*1.25);
    out.x=waitLocalX;
    out.y=homeLocalY;
    out.pawRot=0;
    out.swingHeight=0;
    return;
  }

  foot.swingTargetX=desiredWorldX;
  foot.swingT=Math.min(1,foot.swingT+dtSec/Math.max(0.06,foot.swingDur));
  const t=foot.swingT;
  const smooth=0.5-0.5*Math.cos(t*Math.PI);
  const arc=Math.pow(Math.sin(t*Math.PI),0.88);
  foot.worldX=lerp(foot.swingStartX,foot.swingTargetX,smooth);
  const dy=-arc*foot.liftY;
  let pawRot=t<0.58?0.36*arc:-0.15*arc;

  if(t>=1){
    foot.planted=true;
    foot.worldX=foot.swingTargetX;
    pawRot=0;
  }

  const localX=clamp((foot.worldX-frame.x)*invScale*bodySign,homeLocalX-maxReach*1.32,homeLocalX+maxReach*1.32);
  out.x=localX;
  out.y=homeLocalY+dy;
  out.pawRot=pawRot;
  out.swingHeight=-dy;
}

function stepMicroActions(state:CatAnimState,frame:PetFrameSnapshot,dtSec:number):void{
  const m=state.micro;
  const calmIdle=(frame.pose==='idle' || frame.pose==='perch') && Math.abs(frame.vx)<12;
  const gentleNap=frame.pose==='nap';

  // Organic breath period drift avoids robotic metronome breathing.
  m.breathPhase+=dtSec*m.breathSpeed;
  if(m.breathPhase>TAU*4){
    m.breathPhase-=TAU*4;
    m.breathSpeed=2.05+nextMicroRand(m)*0.45;
  }

  // Non-periodic natural blinking with occasional double-blink.
  state.blinkClock+=dtSec;
  if(state.blinkClock>=state.nextBlinkAt){
    const dur=0.155;
    const t=(state.blinkClock-state.nextBlinkAt)/dur;
    if(t>=1){
      state.blinkClock=0;
      if(m.doubleBlinkPending){
        m.doubleBlinkPending=false;
        state.nextBlinkAt=2.2+nextMicroRand(m)*3.4;
      }else if(nextMicroRand(m)<0.18){
        m.doubleBlinkPending=true;
        state.nextBlinkAt=0.19+nextMicroRand(m)*0.09;
      }else{
        state.nextBlinkAt=2.1+nextMicroRand(m)*3.7;
      }
      state.blinkOpen=1;
    }else{
      state.blinkOpen=Math.max(0.06,1-Math.sin(t*Math.PI)*0.94);
    }
  }else{
    state.blinkOpen=1;
  }

  // Irregular single- or double-ear flick bursts in idle/perch (and rare sleep twitch).
  if(m.earActive){
    m.earElapsed+=dtSec;
    const tL=clamp(m.earElapsed/m.earDur,0,1);
    const tR=clamp((m.earElapsed-m.earDelayR)/m.earDur,0,1);
    const envL=tL>0 && tL<1?Math.sin(tL*Math.PI)*Math.sin(tL*Math.PI*1.5):0;
    const envR=tR>0 && tR<1?Math.sin(tR*Math.PI)*Math.sin(tR*Math.PI*1.5):0;
    m.earOffsetL=m.earAmpL*envL;
    m.earOffsetR=m.earAmpR*envR;
    if(m.earElapsed>=m.earDur+m.earDelayR){
      m.earActive=false;
      m.earOffsetL=0;
      m.earOffsetR=0;
      m.earTimer=0;
      const u=nextMicroRand(m);
      m.earNextAt=(gentleNap?4.2:1.6)+u*u*3.9;
    }
  }else if(calmIdle || gentleNap){
    m.earTimer+=dtSec;
    if(m.earTimer>=m.earNextAt){
      m.earActive=true;
      m.earElapsed=0;
      m.earDur=0.14+nextMicroRand(m)*0.11;
      const roll=nextMicroRand(m);
      const scale=gentleNap?0.55:1.0;
      const amp=(0.16+nextMicroRand(m)*0.14)*scale*(nextMicroRand(m)>0.4?-1:1);
      if(roll<0.40){
        m.earAmpL=amp;
        m.earAmpR=0;
        m.earDelayR=0;
      }else if(roll<0.80){
        m.earAmpL=0;
        m.earAmpR=amp;
        m.earDelayR=0;
      }else{
        m.earAmpL=amp;
        m.earAmpR=-amp*0.82;
        m.earDelayR=0.03+nextMicroRand(m)*0.04;
      }
    }
  }else if(m.earOffsetL!==0 || m.earOffsetR!==0){
    const decay=Math.exp(-16*dtSec);
    m.earOffsetL*=decay;
    m.earOffsetR*=decay;
  }

  // Non-periodic idle center-of-mass weight shift and posture micro-adjustment.
  if(calmIdle){
    m.shiftTimer+=dtSec;
    if(m.shiftTimer>=m.shiftNextAt){
      m.shiftTimer=0;
      const u=nextMicroRand(m);
      m.shiftNextAt=3.2+u*5.4;
      m.shiftX=(nextMicroRand(m)*2-1)*0.88;
      m.shiftY=(nextMicroRand(m)*2-1)*0.52;
      m.headTilt=(nextMicroRand(m)*2-1)*0.072;
    }
  }else if(m.shiftX!==0 || m.shiftY!==0 || m.headTilt!==0){
    const decay=Math.exp(-7*dtSec);
    m.shiftX*=decay;
    m.shiftY*=decay;
    m.headTilt*=decay;
  }

  // Non-periodic curious gaze/head micro-probe when idle.
  if(calmIdle){
    m.gazeTimer+=dtSec;
    if(m.gazeTimer>=m.gazeNextAt){
      if(m.gazeHold>0){
        m.gazeHold-=dtSec;
      }else if(Math.abs(m.gazeX)>0.01 || Math.abs(m.gazeY)>0.01){
        m.gazeX=0;
        m.gazeY=0;
        m.gazeTimer=0;
        m.gazeNextAt=2.6+nextMicroRand(m)*4.4;
      }else{
        m.gazeX=(nextMicroRand(m)*2-1)*0.48;
        m.gazeY=(nextMicroRand(m)*2-1)*0.34;
        m.gazeHold=0.55+nextMicroRand(m)*1.05;
      }
    }
  }else{
    if(m.gazeX!==0 || m.gazeY!==0){
      const decay=Math.exp(-10*dtSec);
      m.gazeX*=decay;
      m.gazeY*=decay;
    }
    m.gazeHold=0;
  }
}

export function createCatAnimState():CatAnimState{
  const rig:CatRigPose={
    shX:3.8,shY:-19.6,hipX:-5.6,hipY:-9.4,spineArch:4.4,thoracicFlex:0,lumbarFlex:0,bellyTuck:-1.3,
    chestR:7.3,hipR:8.5,headX:6.0,headY:-30.4,headRot:0,neckCurveX:5.0,neckCurveY:-25.2,
    frontNearX:7.2,frontNearY:0,frontNearPawRot:0,
    frontFarX:3.9,frontFarY:0,frontFarPawRot:0,
    hindNearX:-1.2,hindNearY:-0.3,hindNearPawRot:0,
    hindFarX:-4.4,hindFarY:-0.3,hindFarPawRot:0,
    sitBlend:1,napBlend:0,bristleBlend:0,bodyScaleX:1,bodyScaleY:1,bodyRot:0
  };
  const springs:CatRigSprings={
    shX:{val:rig.shX,vel:0},
    shY:{val:rig.shY,vel:0},
    hipX:{val:rig.hipX,vel:0},
    hipY:{val:rig.hipY,vel:0},
    spineArch:{val:rig.spineArch,vel:0},
    thoracicFlex:{val:0,vel:0},
    lumbarFlex:{val:0,vel:0},
    bellyTuck:{val:rig.bellyTuck,vel:0},
    headX:{val:rig.headX,vel:0},
    headY:{val:rig.headY,vel:0},
    headRot:{val:rig.headRot,vel:0},
    neckCurveX:{val:rig.neckCurveX,vel:0},
    neckCurveY:{val:rig.neckCurveY,vel:0},
    bodyScaleX:{val:1,vel:0},
    bodyScaleY:{val:1,vel:0},
    bodyRot:{val:0,vel:0},
    dragFN:{val:0,vel:0},
    dragFF:{val:0,vel:0},
    dragHN:{val:0,vel:0},
    dragHF:{val:0,vel:0},
    dragBody:{val:0,vel:0},
    dragAy:{val:0,vel:0}
  };
  return {
    initialized:false,
    lastNowMs:0,
    lastFrameX:0,
    lastFrameY:0,
    lastVx:0,
    lastVy:0,
    lastFacing:-1,
    lastPose:'idle',
    wasGrounded:true,
    lastLandingImpact:0,
    lastReducedMotion:false,
    worldScale:DEFAULT_SPRITE_SCALE,
    timeSec:0,
    gaitPhase:0,
    stopSettle:0,
    landingPhase:0,
    blinkClock:0,
    nextBlinkAt:3.1,
    blinkOpen:1,
    turn:{
      active:false,
      fromHead:-1,
      fromBody:-1,
      toSign:-1,
      elapsed:0.26,
      duration:0.26,
      progress:1,
      headFacing:-1,
      bodyFacing:-1
    },
    feet:{
      frontNear:createFootLock(),
      frontFar:createFootLock(),
      hindNear:createFootLock(),
      hindFar:createFootLock()
    },
    springs,
    micro:{
      rng:0x5A17C471,
      breathPhase:0,
      breathSpeed:2.25,
      earTimer:0,
      earNextAt:2.1,
      earDur:0.18,
      earElapsed:0,
      earActive:false,
      earAmpL:0,
      earAmpR:0,
      earDelayR:0,
      earOffsetL:0,
      earOffsetR:0,
      shiftTimer:0,
      shiftNextAt:3.8,
      shiftX:0,
      shiftY:0,
      headTilt:0,
      gazeTimer:0,
      gazeNextAt:3.2,
      gazeHold:0,
      gazeX:0,
      gazeY:0,
      doubleBlinkPending:false
    },
    rig
  };
}

const footOutScratch={x:0,y:0,pawRot:0,swingHeight:0};

function recordLastFrame(
  state:CatAnimState,
  frame:PetFrameSnapshot,
  facingSign:1|-1,
  grounded:boolean,
  impactNow:number,
  reducedMotion:boolean
):void{
  state.lastFrameX=frame.x;
  state.lastFrameY=frame.y;
  state.lastVx=frame.vx;
  state.lastVy=frame.vy;
  state.lastFacing=facingSign;
  state.lastPose=frame.pose;
  state.wasGrounded=grounded;
  state.lastLandingImpact=impactNow;
  state.lastReducedMotion=reducedMotion;
}

function snapCatAnimState(
  state:CatAnimState,
  frame:PetFrameSnapshot,
  facingSign:1|-1,
  grounded:boolean,
  impactNow:number,
  worldScale:number,
  reducedMotion:boolean
):void{
  snapTurnToFacing(state.turn,facingSign);
  state.stopSettle=0;
  state.landingPhase=0;
  state.blinkOpen=1;
  state.micro.earActive=false;
  state.micro.earOffsetL=0;
  state.micro.earOffsetR=0;
  state.micro.shiftX=0;
  state.micro.shiftY=0;
  state.micro.headTilt=0;
  state.micro.gazeX=0;
  state.micro.gazeY=0;
  copyRigPoseInto(state.rig,computeTargetRigPose(frame,state.gaitPhase,state.timeSec,reducedMotion));
  snapSpringsToRig(state.springs,state.rig);
  snapAllFeetToRig(state.feet,frame,state.rig,facingSign,worldScale);
  recordLastFrame(state,frame,facingSign,grounded,impactNow,reducedMotion);
}

/** Advances animation timers, world-locked gait, second-order springs, staged turns, and micro-actions. */
export function stepCatAnimState(
  state:CatAnimState,
  frame:PetFrameSnapshot,
  nowMs:number,
  reducedMotion:boolean
):void{
  const facingSign:1|-1=frame.facing>=0?1:-1;
  const grounded=frame.grounded??(
    frame.pose!=='hop' && frame.pose!=='fall' && frame.pose!=='dragged' && frame.pose!=='orb'
  );
  const worldScale=state.worldScale>0.25?state.worldScale:DEFAULT_SPRITE_SCALE;
  const impactNow=clamp(frame.landingImpact??0,0,1);

  if(!state.initialized){
    state.initialized=true;
    state.lastNowMs=nowMs;
    const seedMix=((Math.round(frame.x)*73856093)^(Math.round(frame.y)*19349663))>>>0;
    state.micro.rng=(0x5A17C471^seedMix) || 0x5A17C471;
    snapCatAnimState(state,frame,facingSign,grounded,impactNow,worldScale,reducedMotion);
    return;
  }

  const rawDt=Number.isFinite(nowMs)?(nowMs-state.lastNowMs)/1000:0;
  const dtSec=clamp(rawDt,0,0.05);
  state.lastNowMs=nowMs;

  const frameDx=frame.x-state.lastFrameX;
  const frameDy=frame.y-state.lastFrameY;
  const frameJump=Math.hypot(frameDx,frameDy);
  const teleported=frameJump>TELEPORT_RESET_DIST || reducedMotion!==state.lastReducedMotion;

  if(teleported || reducedMotion){
    snapCatAnimState(state,frame,facingSign,grounded,impactNow,worldScale,reducedMotion);
    return;
  }

  state.timeSec+=dtSec;

  // 1. Staged turn choreography: head leads -> torso follows -> feet pivot -> tail whips last.
  const turn=state.turn;
  const prevBodySign:1|-1=turn.bodyFacing>=0?1:-1;
  if(facingSign!==state.lastFacing){
    state.lastFacing=facingSign;
    turn.active=true;
    turn.fromHead=turn.headFacing;
    turn.fromBody=turn.bodyFacing;
    turn.toSign=facingSign;
    turn.elapsed=0;
    turn.duration=(frame.pose==='run' || Math.abs(frame.vx)>120)?0.19:0.27;
    turn.progress=0;
  }
  if(turn.active){
    turn.elapsed=Math.min(turn.duration,turn.elapsed+dtSec);
    const p=turn.duration>0?clamp(turn.elapsed/turn.duration,0,1):1;
    turn.progress=p;
    turn.headFacing=lerp(turn.fromHead,turn.toSign,smoothstep(0.0,0.46,p));
    turn.bodyFacing=lerp(turn.fromBody,turn.toSign,smoothstep(0.18,0.78,p));
    if(p>=1){
      snapTurnToFacing(turn,turn.toSign);
    }
  }
  const bodySign:1|-1=turn.bodyFacing>=0?1:-1;
  const bodyJustFlipped=bodySign!==prevBodySign;

  // 2. Landing impact compression & stop-relaxation unloading detection.
  const engineTouchdown=impactNow>state.lastLandingImpact+0.05 && impactNow>0.08;
  const edgeTouchdown=!state.wasGrounded && grounded && state.lastVy>60;
  const touchdownStrength=Math.max(
    engineTouchdown?impactNow:0,
    edgeTouchdown?clamp((state.lastVy-60)/480,0.22,1):0
  );
  if(touchdownStrength>0.08){
    const s=state.springs;
    s.shY.vel+=touchdownStrength*132;
    s.hipY.vel+=touchdownStrength*104;
    s.headY.vel+=touchdownStrength*148;
    s.headRot.vel+=touchdownStrength*1.12;
    s.spineArch.vel+=touchdownStrength*22;
    s.thoracicFlex.vel+=touchdownStrength*16;
    s.lumbarFlex.vel+=touchdownStrength*14;
    s.bodyScaleX.vel+=touchdownStrength*0.72;
    s.bodyScaleY.vel-=touchdownStrength*0.92;
    state.landingPhase=Math.max(state.landingPhase,touchdownStrength);
  }
  state.landingPhase=Math.max(0,state.landingPhase-dtSec*3.6);

  const wasMoving=(state.lastPose==='walk' || state.lastPose==='run') && Math.abs(state.lastVx)>20;
  const justStopped=wasMoving && grounded && (frame.pose==='idle' || frame.pose==='perch');
  if(justStopped){
    const stopMag=clamp(Math.abs(state.lastVx)/140,0.25,1);
    const s=state.springs;
    s.shX.vel+=stopMag*20;
    s.shY.vel+=stopMag*30;
    s.hipX.vel+=stopMag*10;
    s.headX.vel+=stopMag*26;
    s.headY.vel+=stopMag*36;
    s.headRot.vel+=stopMag*0.52;
    s.bodyRot.vel+=stopMag*0.26;
    s.thoracicFlex.vel-=stopMag*7.5;
    state.stopSettle=0.42;
  }
  state.stopSettle=Math.max(0,state.stopSettle-dtSec);

  // 3. Advance displacement-locked gait phase and non-periodic micro-actions.
  if(frame.pose==='walk' || frame.pose==='run'){
    const strideLen=frame.pose==='run'?42:30;
    const distStep=Math.abs(frameDx)>0.05?Math.abs(frameDx):Math.abs(frame.vx)*dtSec;
    state.gaitPhase=(state.gaitPhase+distStep/strideLen)%1;
  }
  stepMicroActions(state,frame,dtSec);

  // 4. Compute baseline target pose and layer organic idle micro-motions & landing crouch.
  const target=computeTargetRigPose(frame,state.gaitPhase,state.timeSec,false);
  const isIdleLike=(frame.pose==='idle' || frame.pose==='perch') && Math.abs(frame.vx)<12;
  if(isIdleLike){
    const m=state.micro;
    const breathDelta=(Math.sin(m.breathPhase)-Math.sin(state.timeSec*2.3))*0.42;
    const curlNudge=clamp(frame.tailTipCurl??0,-1,1)*0.22;
    target.shX+=m.shiftX*0.75;
    target.shY+=m.shiftY*0.65-breathDelta;
    target.hipX+=m.shiftX*0.42;
    target.hipY+=m.shiftY*0.32-breathDelta*0.35;
    target.thoracicFlex=(target.thoracicFlex??0)+m.shiftY*0.55;
    target.lumbarFlex=(target.lumbarFlex??0)-m.shiftY*0.38+curlNudge;
    target.headX+=m.shiftX*0.85+m.gazeX*1.15;
    target.headY+=m.shiftY*0.78+m.gazeY*0.85-breathDelta*1.1;
    target.headRot+=m.headTilt+m.gazeY*0.08;
  }
  if(state.landingPhase>0.01 && grounded && frame.pose!=='nap'){
    const crouch=Math.sin(clamp(state.landingPhase,0,1)*Math.PI*0.5);
    target.shY+=crouch*3.8;
    target.hipY+=crouch*3.1;
    target.headY+=crouch*4.2;
    target.spineArch+=crouch*1.6;
    target.thoracicFlex=(target.thoracicFlex??0)+crouch*1.2;
    target.lumbarFlex=(target.lumbarFlex??0)+crouch*0.9;
    target.bodyScaleX+=crouch*0.04;
    target.bodyScaleY-=crouch*0.05;
  }

  // 5. World-space foot locking IK during grounded locomotion and stop-tuck settling.
  const isLocomoting=grounded && (frame.pose==='walk' || frame.pose==='run');
  const isStopTuck=grounded && state.stopSettle>0.01 && (frame.pose==='idle' || frame.pose==='perch');
  let footLockedMode=false;

  if(isLocomoting){
    footLockedMode=true;
    const isRun=frame.pose==='run';
    const strideX=isRun?9.4:6.0;
    const liftY=isRun?6.4:4.2;
    const stanceFrac=isRun?0.38:0.60;
    const nfHome=isRun?8.6:7.6;
    const ffHome=isRun?7.5:6.7;
    const nhHome=isRun?-9.4:-8.7;
    const fhHome=isRun?-8.3:-7.8;

    if(bodyJustFlipped){
      // Staggered pivot step when torso crosses midline during a turn so paws step naturally.
      const fLead=clamp(frame.vx*bodySign/worldScale*0.07,-strideX*0.8,strideX*0.8);
      startFootSwing(state.feet.frontNear,frame.x+(nfHome+fLead)*bodySign*worldScale,0.13,3.2,0);
      startFootSwing(state.feet.frontFar,frame.x+(ffHome+fLead*0.6)*bodySign*worldScale,0.14,2.8,0.035);
      startFootSwing(state.feet.hindNear,frame.x+(nhHome+fLead*0.7)*bodySign*worldScale,0.15,2.9,0.055);
      startFootSwing(state.feet.hindFar,frame.x+(fhHome+fLead*0.4)*bodySign*worldScale,0.15,2.6,0.09);
    }

    stepSingleFootLock(state.feet.frontNear,state.feet.frontFar,frame,nfHome,0,strideX,liftY,stanceFrac,isRun?0.50:0.28,state.gaitPhase,bodySign,worldScale,dtSec,isRun,true,footOutScratch);
    const fnX=footOutScratch.x,fnY=footOutScratch.y,fnRot=footOutScratch.pawRot,fnLift=footOutScratch.swingHeight;

    stepSingleFootLock(state.feet.frontFar,state.feet.frontNear,frame,ffHome,0,strideX,liftY*0.96,stanceFrac,isRun?0.61:0.78,state.gaitPhase,bodySign,worldScale,dtSec,isRun,true,footOutScratch);
    const ffX=footOutScratch.x,ffY=footOutScratch.y,ffRot=footOutScratch.pawRot,ffLift=footOutScratch.swingHeight;

    stepSingleFootLock(state.feet.hindNear,state.feet.hindFar,frame,nhHome,0,strideX*0.96,liftY*0.95,stanceFrac,0.0,state.gaitPhase,bodySign,worldScale,dtSec,isRun,true,footOutScratch);
    const hnX=footOutScratch.x,hnY=footOutScratch.y,hnRot=footOutScratch.pawRot,hnLift=footOutScratch.swingHeight;

    stepSingleFootLock(state.feet.hindFar,state.feet.hindNear,frame,fhHome,0,strideX*0.92,liftY*0.92,stanceFrac,isRun?0.11:0.50,state.gaitPhase,bodySign,worldScale,dtSec,isRun,true,footOutScratch);
    const hfX=footOutScratch.x,hfY=footOutScratch.y,hfRot=footOutScratch.pawRot,hfLift=footOutScratch.swingHeight;

    target.frontNearX=fnX;target.frontNearY=fnY;target.frontNearPawRot=fnRot;
    target.frontFarX=ffX;target.frontFarY=ffY;target.frontFarPawRot=ffRot;
    target.hindNearX=hnX;target.hindNearY=hnY;target.hindNearPawRot=hnRot;
    target.hindFarX=hfX;target.hindFarY=hfY;target.hindFarPawRot=hfRot;

    // Drive counter-phase scapula/pelvis undulation & CoM weight transfer directly from planted foot distribution.
    const frontAvgLift=(fnLift+ffLift)*0.5;
    const hindAvgLift=(hnLift+hfLift)*0.5;
    const frontSpread=fnX-ffX;
    const hindSpread=hnX-hfX;
    const supportMidX=(fnX+ffX+hnX+hfX)*0.25;
    const comShift=clamp(supportMidX*0.09,-0.85,0.85);
    const scapulaWave=(frontAvgLift-hindAvgLift)*0.24+(Math.abs(frontSpread)-5.5)*0.08;
    const pelvisWave=(hindAvgLift-frontAvgLift)*0.26+(Math.abs(hindSpread)-5.5)*0.09;

    target.shX+=comShift;
    target.hipX+=comShift*0.78;
    target.shY-=scapulaWave;
    target.hipY-=pelvisWave;
    target.thoracicFlex=(target.thoracicFlex??0)+(scapulaWave-pelvisWave)*0.52;
    target.lumbarFlex=(target.lumbarFlex??0)+(pelvisWave-scapulaWave)*0.58;
    target.bodyRot+=(pelvisWave-scapulaWave)*0.012;
  }else if(isStopTuck){
    footLockedMode=true;
    const invScale=1/Math.max(0.25,worldScale);
    maybeStartTuckSwing(state.feet.frontNear,frame.x,target.frontNearX,0.0,invScale,bodySign,worldScale);
    maybeStartTuckSwing(state.feet.frontFar,frame.x,target.frontFarX,0.04,invScale,bodySign,worldScale);
    maybeStartTuckSwing(state.feet.hindNear,frame.x,target.hindNearX,0.06,invScale,bodySign,worldScale);
    maybeStartTuckSwing(state.feet.hindFar,frame.x,target.hindFarX,0.10,invScale,bodySign,worldScale);
    stepSingleFootLock(state.feet.frontNear,state.feet.frontFar,frame,target.frontNearX,target.frontNearY,5.5,2.3,0.9,0,0,bodySign,worldScale,dtSec,false,false,footOutScratch);
    target.frontNearX=footOutScratch.x;target.frontNearY=footOutScratch.y;target.frontNearPawRot=footOutScratch.pawRot;
    stepSingleFootLock(state.feet.frontFar,state.feet.frontNear,frame,target.frontFarX,target.frontFarY,5.5,2.2,0.9,0,0,bodySign,worldScale,dtSec,false,false,footOutScratch);
    target.frontFarX=footOutScratch.x;target.frontFarY=footOutScratch.y;target.frontFarPawRot=footOutScratch.pawRot;
    stepSingleFootLock(state.feet.hindNear,state.feet.hindFar,frame,target.hindNearX,target.hindNearY,5.5,2.2,0.9,0,0,bodySign,worldScale,dtSec,false,false,footOutScratch);
    target.hindNearX=footOutScratch.x;target.hindNearY=footOutScratch.y;target.hindNearPawRot=footOutScratch.pawRot;
    stepSingleFootLock(state.feet.hindFar,state.feet.hindNear,frame,target.hindFarX,target.hindFarY,5.5,2.1,0.9,0,0,bodySign,worldScale,dtSec,false,false,footOutScratch);
    target.hindFarX=footOutScratch.x;target.hindFarY=footOutScratch.y;target.hindFarPawRot=footOutScratch.pawRot;
  }else{
    snapAllFeetToRig(state.feet,frame,target,bodySign,worldScale);
  }

  // 6. Dragged pose: four independent acceleration-driven limb pendulums & torso sway.
  const sp=state.springs;
  if(frame.pose==='dragged'){
    const rawAx=frame.ax!==undefined && Number.isFinite(frame.ax)
      ? frame.ax
      : (dtSec>0.001?(frame.vx-state.lastVx)/dtSec:0);
    const rawAy=frame.ay!==undefined && Number.isFinite(frame.ay)
      ? frame.ay
      : (dtSec>0.001?(frame.vy-state.lastVy)/dtSec:0);
    const axLocal=clamp(rawAx,-2400,2400)*bodySign;
    const ayClamped=clamp(rawAy,-2400,2400);
    const vxLocal=clamp(frame.vx,-900,900)*bodySign;

    const baseAng=clamp(-axLocal*0.00048-vxLocal*0.00058,-0.62,0.62);
    const aFN=stepSpring(sp.dragFN,baseAng*0.92+Math.sin(state.timeSec*5.4)*0.08,9.8,0.42,dtSec);
    const aFF=stepSpring(sp.dragFF,baseAng*0.84-Math.sin(state.timeSec*4.9+0.8)*0.08,8.7,0.46,dtSec);
    const aHN=stepSpring(sp.dragHN,baseAng*1.16+Math.sin(state.timeSec*4.3-0.6)*0.10,7.5,0.38,dtSec);
    const aHF=stepSpring(sp.dragHF,baseAng*1.04-Math.sin(state.timeSec*3.9+1.1)*0.09,6.8,0.41,dtSec);
    const bodySwing=stepSpring(sp.dragBody,clamp(axLocal*0.00018+vxLocal*0.00045,-0.28,0.28),8.4,0.48,dtSec);
    const ayStretch=stepSpring(sp.dragAy,clamp(-ayClamped*0.0018,-2.0,2.4),11.0,0.68,dtSec);

    const fLen=12.2+ayStretch*0.55;
    const hLen=14.4+ayStretch*0.75;
    target.bodyRot=bodySwing;
    target.headRot=bodySwing*0.48-aFN*0.14;
    target.frontNearX=clamp(target.shX+4.8+Math.sin(aFN)*fLen,-7.5,14.5);
    target.frontNearY=clamp(target.shY+Math.cos(aFN)*fLen,-16.5,-8.5);
    target.frontNearPawRot=clamp(0.72+aFN*0.55,0.18,1.25);
    target.frontFarX=clamp(target.shX+2.0+Math.sin(aFF)*fLen,-8.5,12.5);
    target.frontFarY=clamp(target.shY+Math.cos(aFF)*fLen+0.8,-15.8,-7.5);
    target.frontFarPawRot=clamp(0.72+aFF*0.55,0.18,1.25);
    target.hindNearX=clamp(target.hipX-1.6+Math.sin(aHN)*hLen,-11.5,9.5);
    target.hindNearY=clamp(target.hipY+Math.cos(aHN)*hLen,-1.5,7.2);
    target.hindNearPawRot=clamp(0.82+aHN*0.60,0.20,1.35);
    target.hindFarX=clamp(target.hipX+1.4+Math.sin(aHF)*hLen,-9.5,11.5);
    target.hindFarY=clamp(target.hipY+Math.cos(aHF)*hLen+0.7,-1.0,7.6);
    target.hindFarPawRot=clamp(0.82+aHF*0.60,0.20,1.35);
  }else{
    stepSpring(sp.dragFN,0,12,0.85,dtSec);
    stepSpring(sp.dragFF,0,12,0.85,dtSec);
    stepSpring(sp.dragHN,0,12,0.85,dtSec);
    stepSpring(sp.dragHF,0,12,0.85,dtSec);
    stepSpring(sp.dragBody,0,12,0.85,dtSec);
    stepSpring(sp.dragAy,0,12,0.85,dtSec);
  }

  // 7. Integrate second-order springs into state.rig in-place (zero object allocation).
  const rig=state.rig;
  const moveOmegaBoost=isLocomoting?4.0:0.0;
  rig.shX=stepSpring(sp.shX,target.shX,17.5+moveOmegaBoost,0.78,dtSec);
  rig.shY=stepSpring(sp.shY,target.shY,18.0+moveOmegaBoost,0.74,dtSec);
  rig.hipX=stepSpring(sp.hipX,target.hipX,15.8+moveOmegaBoost,0.78,dtSec);
  rig.hipY=stepSpring(sp.hipY,target.hipY,16.2+moveOmegaBoost,0.73,dtSec);
  rig.spineArch=stepSpring(sp.spineArch,target.spineArch,15.2,0.74,dtSec);
  rig.thoracicFlex=stepSpring(sp.thoracicFlex,target.thoracicFlex??0,16.0,0.72,dtSec);
  rig.lumbarFlex=stepSpring(sp.lumbarFlex,target.lumbarFlex??0,14.5,0.72,dtSec);
  rig.bellyTuck=stepSpring(sp.bellyTuck,target.bellyTuck,15.5,0.82,dtSec);
  rig.headX=stepSpring(sp.headX,target.headX,18.5+moveOmegaBoost*0.6,0.72,dtSec);
  rig.headY=stepSpring(sp.headY,target.headY,18.5+moveOmegaBoost*0.6,0.70,dtSec);
  rig.headRot=stepSpring(sp.headRot,target.headRot,16.5,0.68,dtSec);
  rig.neckCurveX=stepSpring(sp.neckCurveX,target.neckCurveX,18.0,0.80,dtSec);
  rig.neckCurveY=stepSpring(sp.neckCurveY,target.neckCurveY,18.0,0.80,dtSec);
  rig.bodyScaleX=stepSpring(sp.bodyScaleX,target.bodyScaleX,18.0,0.70,dtSec);
  rig.bodyScaleY=stepSpring(sp.bodyScaleY,target.bodyScaleY,18.0,0.70,dtSec);
  rig.bodyRot=stepSpring(sp.bodyRot,target.bodyRot,15.0,0.72,dtSec);

  const scalarBlend=1-Math.exp(-14*dtSec);
  rig.chestR=lerp(rig.chestR,target.chestR,scalarBlend);
  rig.hipR=lerp(rig.hipR,target.hipR,scalarBlend);
  rig.sitBlend=lerp(rig.sitBlend,target.sitBlend,scalarBlend);
  rig.napBlend=lerp(rig.napBlend,target.napBlend,scalarBlend);
  rig.bristleBlend=lerp(rig.bristleBlend,target.bristleBlend,scalarBlend);

  if(footLockedMode || frame.pose==='dragged'){
    // Direct write avoids spring lag sliding on world-locked stance paws & preserves dragged pendulum response.
    rig.frontNearX=target.frontNearX;
    rig.frontNearY=target.frontNearY;
    rig.frontNearPawRot=target.frontNearPawRot;
    rig.frontFarX=target.frontFarX;
    rig.frontFarY=target.frontFarY;
    rig.frontFarPawRot=target.frontFarPawRot;
    rig.hindNearX=target.hindNearX;
    rig.hindNearY=target.hindNearY;
    rig.hindNearPawRot=target.hindNearPawRot;
    rig.hindFarX=target.hindFarX;
    rig.hindFarY=target.hindFarY;
    rig.hindFarPawRot=target.hindFarPawRot;
  }else{
    const footBlend=1-Math.exp(-18*dtSec);
    rig.frontNearX=lerp(rig.frontNearX,target.frontNearX,footBlend);
    rig.frontNearY=lerp(rig.frontNearY,target.frontNearY,footBlend);
    rig.frontNearPawRot=lerp(rig.frontNearPawRot,target.frontNearPawRot,footBlend);
    rig.frontFarX=lerp(rig.frontFarX,target.frontFarX,footBlend);
    rig.frontFarY=lerp(rig.frontFarY,target.frontFarY,footBlend);
    rig.frontFarPawRot=lerp(rig.frontFarPawRot,target.frontFarPawRot,footBlend);
    rig.hindNearX=lerp(rig.hindNearX,target.hindNearX,footBlend);
    rig.hindNearY=lerp(rig.hindNearY,target.hindNearY,footBlend);
    rig.hindNearPawRot=lerp(rig.hindNearPawRot,target.hindNearPawRot,footBlend);
    rig.hindFarX=lerp(rig.hindFarX,target.hindFarX,footBlend);
    rig.hindFarY=lerp(rig.hindFarY,target.hindFarY,footBlend);
    rig.hindFarPawRot=lerp(rig.hindFarPawRot,target.hindFarPawRot,footBlend);
  }

  recordLastFrame(state,frame,facingSign,grounded,impactNow,reducedMotion);
}

/** Analytical 2-bone IK solver in canvas coordinates (+X forward, +Y down). bendSign=+1 bends toward -X. */
export function solveTwoBoneIK(
  root:CatPoint,
  target:CatPoint,
  len1:number,
  len2:number,
  bendSign:1|-1
):CatPoint{
  const dx=target.x-root.x;
  const dy=target.y-root.y;
  const minD=Math.abs(len1-len2)+0.05;
  const maxD=len1+len2-0.05;
  const dist=clamp(Math.hypot(dx,dy),minD,maxD);
  const baseAngle=Math.atan2(dy,dx);
  const cosAlpha=clamp((len1*len1+dist*dist-len2*len2)/(2*len1*dist),-1,1);
  const alpha=Math.acos(cosAlpha);
  const jointAngle=baseAngle+bendSign*alpha;
  return {
    x:root.x+Math.cos(jointAngle)*len1,
    y:root.y+Math.sin(jointAngle)*len1
  };
}

function drawTaperedSegment(
  cx:CatCanvas2D,
  a:CatPoint,
  b:CatPoint,
  ra:number,
  rb:number,
  bulgeX=0,
  bulgeY=0
){
  const dx=b.x-a.x;
  const dy=b.y-a.y;
  const d=Math.max(0.001,Math.hypot(dx,dy));
  const nx=-dy/d;
  const ny=dx/d;
  const mx=(a.x+b.x)*0.5+bulgeX;
  const my=(a.y+b.y)*0.5+bulgeY;
  const rm=(ra+rb)*0.5;
  cx.beginPath();
  cx.moveTo(a.x+nx*ra,a.y+ny*ra);
  cx.quadraticCurveTo(mx+nx*rm,my+ny*rm,b.x+nx*rb,b.y+ny*rb);
  cx.lineTo(b.x-nx*rb,b.y-ny*rb);
  cx.quadraticCurveTo(mx-nx*rm,my-ny*rm,a.x-nx*ra,a.y-ny*ra);
  cx.closePath();
  cx.fill();
  cx.beginPath();
  cx.arc(a.x,a.y,ra,0,TAU);
  cx.arc(b.x,b.y,rb,0,TAU);
  cx.fill();
}

function drawPaw(
  cx:CatCanvas2D,
  paw:CatPoint,
  rot:number,
  scale=1,
  showToes=false,
  palette?:CatPalette
){
  cx.save();
  cx.translate(paw.x,paw.y);
  cx.rotate(rot);
  // Delicate teardrop feline paw rather than bulky boot silhouette.
  cx.beginPath();
  cx.ellipse(1.1*scale,-0.88*scale,2.3*scale,1.32*scale,-0.07,0,TAU);
  cx.fill();
  if(showToes && palette){
    cx.strokeStyle=withAlpha(palette.dark?palette.mint:palette.paper,palette.dark?0.22:0.14);
    cx.lineWidth=0.55;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(1.75*scale,-1.15*scale);
    cx.lineTo(2.45*scale,-0.55*scale);
    cx.moveTo(0.85*scale,-1.28*scale);
    cx.lineTo(1.45*scale,-0.45*scale);
    cx.stroke();
  }
  cx.restore();
}

function limbFill(
  cx:CatCanvas2D,
  root:CatPoint,
  paw:CatPoint,
  palette:CatPalette,
  isFar:boolean
):string|object{
  const tones=resolvePaletteTones(palette);
  if(isFar){
    // Vertical fade from torso underbelly shadow into soft far-limb tone removes harsh belly seams.
    return makeLinearPaint(
      cx,
      root.x,root.y-1.5,
      paw.x,paw.y,
      [
        [0,tones.deep],
        [0.34,palette.ink],
        [0.68,palette.farInk],
        [1,palette.farInk]
      ],
      palette.farInk
    );
  }
  return makeLinearPaint(
    cx,
    root.x+3.0,root.y,
    paw.x-2.6,paw.y,
    [
      [0,tones.lit],
      [0.42,palette.ink],
      [1,tones.deep]
    ],
    palette.ink
  );
}

function drawFrontLeg(
  cx:CatCanvas2D,
  shoulder:CatPoint,
  paw:CatPoint,
  pawRot:number,
  palette:CatPalette,
  isFar:boolean
){
  const elbow=solveTwoBoneIK(shoulder,paw,9.8,9.6,1);
  cx.save();
  cx.fillStyle=limbFill(cx,shoulder,paw,palette,isFar);
  drawTaperedSegment(cx,shoulder,elbow,2.85,1.82);
  drawTaperedSegment(cx,elbow,paw,1.82,1.28);
  drawPaw(cx,paw,pawRot,0.95,!isFar,palette);
  cx.restore();
}

function drawHindLeg(
  cx:CatCanvas2D,
  hip:CatPoint,
  paw:CatPoint,
  pawRot:number,
  sitBlend:number,
  palette:CatPalette,
  isFar:boolean
){
  const tones=resolvePaletteTones(palette);
  cx.save();
  if(sitBlend>0.65){
    cx.fillStyle=isFar
      ? makeLinearPaint(cx,hip.x,hip.y-6,hip.x,hip.y+8,[[0,tones.deep],[0.5,palette.farInk],[1,palette.farInk]],palette.farInk)
      : makeRadialPaint(cx,hip.x+1.8,hip.y-2.2,1.2,hip.x+0.4,hip.y+1.8,9.2,[[0,tones.lit],[0.55,palette.ink],[1,tones.deep]],palette.ink);
    cx.beginPath();
    cx.ellipse(hip.x+0.5,hip.y+1.8,7.9,6.8,-0.18,0,TAU);
    cx.fill();
    drawPaw(cx,paw,pawRot,0.98,!isFar,palette);
    cx.restore();
    return;
  }

  const hock=solveTwoBoneIK(hip,paw,9.7,9.6,1);
  cx.fillStyle=limbFill(cx,hip,paw,palette,isFar);
  // Plush muscular upper thigh tapering cleanly into a slender feline hock and ankle.
  drawTaperedSegment(cx,hip,hock,4.5,1.95,1.9,0.55);
  drawTaperedSegment(cx,hock,paw,1.9,1.28);
  drawPaw(cx,paw,pawRot,0.96,!isFar,palette);
  cx.restore();
}

function drawTorso(cx:CatCanvas2D,rig:CatRigPose,palette:CatPalette){
  const tones=resolvePaletteTones(palette);
  const sx=rig.shX,sy=rig.shY;
  const hx=rig.hipX,hy=rig.hipY;
  const rC=rig.chestR,rH=rig.hipR;
  const midX=(sx+hx)*0.5;
  const midY=(sy+hy)*0.5;

  const sdx=hx-sx;
  const sdy=hy-sy;
  const slen=Math.max(0.001,Math.hypot(sdx,sdy));
  const ux=sdx/slen;
  const uy=sdy/slen;
  const bnx=-uy;
  const bny=ux;

  const backStartX=sx+bnx*rC*0.80-ux*rC*0.18;
  const backStartY=sy+bny*rC*0.80-uy*rC*0.18;
  const backEndX=hx+bnx*rH*0.86+ux*rH*0.16;
  const backEndY=hy+bny*rH*0.86+uy*rH*0.16;
  const backOffset=Math.max(rC,rH)*0.86+rig.spineArch;
  const backCtrlX=midX+bnx*backOffset;
  const backCtrlY=midY+bny*backOffset;
  const tFlex=rig.thoracicFlex??0;
  const lFlex=rig.lumbarFlex??0;
  // Degree-elevated cubic spine control points decouple thoracic and lumbar flexion cleanly.
  const backC1X=backStartX+(2/3)*(backCtrlX-backStartX)+bnx*tFlex;
  const backC1Y=backStartY+(2/3)*(backCtrlY-backStartY)+bny*tFlex;
  const backC2X=backEndX+(2/3)*(backCtrlX-backEndX)+bnx*lFlex;
  const backC2Y=backEndY+(2/3)*(backCtrlY-backEndY)+bny*lFlex;

  const bellyOffset=Math.min(rC,rH)*0.84-rig.bellyTuck;
  const bellyX=midX-bnx*bellyOffset;
  const bellyY=midY-bny*bellyOffset;

  const hipBottomX=hx-bnx*rH*0.90+ux*rH*0.08;
  const hipBottomY=hy-bny*rH*0.90+uy*rH*0.08;
  const chestBottomX=sx-bnx*rC*0.84-ux*rC*0.24;
  const chestBottomY=sy-bny*rC*0.84-uy*rC*0.24;
  const bellyC1X=hipBottomX+(2/3)*(bellyX-hipBottomX)+bnx*lFlex*0.45;
  const bellyC1Y=hipBottomY+(2/3)*(bellyY-hipBottomY)+bny*lFlex*0.45;
  const bellyC2X=chestBottomX+(2/3)*(bellyX-chestBottomX)+bnx*tFlex*0.35;
  const bellyC2Y=chestBottomY+(2/3)*(bellyY-chestBottomY)+bny*tFlex*0.35;

  const neckTopX=rig.headX-0.6;
  const neckTopY=rig.headY+4.4;
  const neckFrontX=sx-ux*rC*0.84-bnx*rC*0.12;
  const neckFrontY=sy-uy*rC*0.84-bny*rC*0.12;

  cx.save();
  cx.fillStyle=makeLinearPaint(
    cx,
    backCtrlX,backCtrlY-2,
    bellyX,bellyY+3,
    [
      [0,tones.lit],
      [0.36,palette.ink],
      [0.82,palette.ink],
      [1,tones.deep]
    ],
    palette.ink
  );

  cx.beginPath();
  cx.moveTo(backStartX,backStartY);
  cx.bezierCurveTo(backC1X,backC1Y,backC2X,backC2Y,backEndX,backEndY);
  cx.bezierCurveTo(
    hx+ux*rH*1.12+bnx*rH*0.60,hy+uy*rH*1.12+bny*rH*0.60,
    hx+ux*rH*1.08-bnx*rH*0.72,hy+uy*rH*1.08-bny*rH*0.72,
    hipBottomX,hipBottomY
  );
  cx.bezierCurveTo(bellyC1X,bellyC1Y,bellyC2X,bellyC2Y,chestBottomX,chestBottomY);
  cx.bezierCurveTo(
    sx-ux*rC*1.12-bnx*rC*0.54,sy-uy*rC*1.12-bny*rC*0.54,
    sx-ux*rC*1.08+bnx*rC*0.36,sy-uy*rC*1.08+bny*rC*0.36,
    neckFrontX,neckFrontY
  );
  cx.quadraticCurveTo(rig.neckCurveX+3.8,rig.neckCurveY+1.4,neckTopX+4.8,neckTopY+1.2);
  cx.lineTo(neckTopX-4.6,neckTopY-1.0);
  cx.quadraticCurveTo(rig.neckCurveX-3.8,rig.neckCurveY-1.4,backStartX,backStartY);
  cx.closePath();
  cx.fill();

  // Subtle soft chest ruff contour (restrained plush fluff, never spiky).
  if(rig.napBlend<0.5){
    cx.beginPath();
    cx.moveTo(neckFrontX+0.4,neckFrontY+1.4);
    cx.quadraticCurveTo(neckFrontX+3.0,neckFrontY+3.0,chestBottomX+3.4,chestBottomY-2.2);
    cx.quadraticCurveTo(neckFrontX+1.4,neckFrontY+4.4,chestBottomX+1.2,chestBottomY-0.8);
    cx.closePath();
    cx.fill();
  }

  // Raised fur hackles anchored cleanly onto the arched spine during bristle.
  if(rig.bristleBlend>0.25){
    const apexX=0.125*backStartX+0.375*backC1X+0.375*backC2X+0.125*backEndX;
    const apexY=0.125*backStartY+0.375*backC1Y+0.375*backC2Y+0.125*backEndY+0.5;
    const amp=rig.bristleBlend*3.5;
    cx.beginPath();
    cx.moveTo(apexX-5.8,apexY+2.4);
    cx.lineTo(apexX-4.2,apexY-amp*0.85);
    cx.lineTo(apexX-1.6,apexY+0.7);
    cx.lineTo(apexX+0.4,apexY-amp);
    cx.lineTo(apexX+2.6,apexY+0.8);
    cx.lineTo(apexX+4.6,apexY-amp*0.76);
    cx.lineTo(apexX+6.2,apexY+2.4);
    cx.closePath();
    cx.fill();
  }

  // Tapered skylight rim sheen inset slightly along the upper back fur.
  const rimCol=palette.dark?withAlpha(palette.mint,0.34):palette.rimHighlight;
  const inset=palette.dark?0.0:0.55;
  cx.strokeStyle=makeLinearPaint(
    cx,
    backStartX,backStartY,
    backEndX,backEndY,
    [
      [0,withAlpha(palette.dark?palette.mint:palette.paper,0)],
      [0.24,rimCol],
      [0.76,rimCol],
      [1,withAlpha(palette.dark?palette.mint:palette.paper,0)]
    ],
    rimCol
  );
  cx.lineWidth=palette.dark?1.05:0.92;
  cx.lineCap='round';
  cx.beginPath();
  cx.moveTo(backStartX-bnx*inset,backStartY-bny*inset);
  cx.bezierCurveTo(
    backC1X-bnx*inset,backC1Y-bny*inset,
    backC2X-bnx*inset,backC2Y-bny*inset,
    backEndX-bnx*inset,backEndY-bny*inset
  );
  cx.stroke();
  cx.restore();
}

function relaxTailPoints(src:readonly CatPoint[],passes:number):CatPoint[]{
  let cur:CatPoint[]=src.map(p=>({x:p.x,y:p.y}));
  for(let pass=0;pass<passes;pass++){
    if(cur.length<3)break;
    const next:CatPoint[]=[cur[0]];
    for(let i=1;i<cur.length-1;i++){
      next.push({
        x:cur[i-1].x*0.22+cur[i].x*0.56+cur[i+1].x*0.22,
        y:cur[i-1].y*0.22+cur[i].y*0.56+cur[i+1].y*0.22
      });
    }
    next.push(cur[cur.length-1]);
    cur=next;
  }
  return cur;
}

function sampleCatmullRom(pts:readonly CatPoint[],stepsPerSeg:number):CatPoint[]{
  const n=pts.length;
  if(n<=2)return pts.slice();
  const out:CatPoint[]=[pts[0]];
  for(let i=0;i<n-1;i++){
    const p0=pts[Math.max(0,i-1)];
    const p1=pts[i];
    const p2=pts[i+1];
    const p3=pts[Math.min(n-1,i+2)];
    for(let s=1;s<=stepsPerSeg;s++){
      const t=s/stepsPerSeg;
      const t2=t*t;
      const t3=t2*t;
      out.push({
        x:0.5*((2*p1.x)+(-p0.x+p2.x)*t+(2*p0.x-5*p1.x+4*p2.x-p3.x)*t2+(-p0.x+3*p1.x-3*p2.x+p3.x)*t3),
        y:0.5*((2*p1.y)+(-p0.y+p2.y)*t+(2*p0.y-5*p1.y+4*p2.y-p3.y)*t2+(-p0.y+3*p1.y-3*p2.y+p3.y)*t3)
      });
    }
  }
  return out;
}

/**
 * Draws a silky ink-brush tapered cat tail in un-squashed stage-aligned sprite space
 * so torso turn squash never flattens or mirrors the world-space Verlet tail chain.
 */
function drawTaperedTail(
  cx:CatCanvas2D,
  frame:PetFrameSnapshot,
  rig:CatRigPose,
  anchorX:number,
  anchorY:number,
  spriteScale:number,
  catAlpha:number,
  rumpX:number,
  rumpY:number,
  bodySign:1|-1,
  palette:CatPalette,
  timeSec:number,
  reducedMotion:boolean
){
  const tones=resolvePaletteTones(palette);
  const tipCurl=reducedMotion?0:clamp(frame.tailTipCurl??0,-1,1);

  const rawPts:CatPoint[]=[];
  if(frame.tailPoints.length>=2){
    const raw0x=frame.tailPoints[0].x-frame.x;
    const raw0y=frame.tailPoints[0].y-frame.y;
    const shiftX=rumpX-raw0x;
    const shiftY=rumpY-raw0y;
    for(const p of frame.tailPoints){
      rawPts.push({
        x:(p.x-frame.x)+shiftX,
        y:(p.y-frame.y)+shiftY
      });
    }
  }else{
    const wag=reducedMotion?0:Math.sin(timeSec*2.4)*2.4;
    const curlLift=tipCurl*2.6;
    rawPts.push(
      {x:rumpX,y:rumpY},
      {x:rumpX-5.8*bodySign,y:rumpY-3.2},
      {x:rumpX-11.2*bodySign,y:rumpY-9.4},
      {x:rumpX-(12.4-wag*0.45)*bodySign,y:rumpY-17.0},
      {x:rumpX-(9.6-wag-curlLift*0.6)*bodySign,y:rumpY-23.2-curlLift}
    );
  }

  // Adaptive smoothing preserves 12-node tip curl nuance while keeping legacy 6-node chains silky.
  const denseChain=rawPts.length>=10;
  const relaxed=relaxTailPoints(rawPts,denseChain?1:2);
  const samples=sampleCatmullRom(relaxed,denseChain?3:5);

  const puff=1+rig.bristleBlend*0.55;
  const leftEdge:CatPoint[]=[];
  const rightEdge:CatPoint[]=[];
  for(let i=0;i<samples.length;i++){
    const frac=i/(samples.length-1);
    const pPrev=samples[Math.max(0,i-1)];
    const pNext=samples[Math.min(samples.length-1,i+1)];
    const dx=pNext.x-pPrev.x;
    const dy=pNext.y-pPrev.y;
    const d=Math.max(0.001,Math.hypot(dx,dy));
    const nx=-dy/d;
    const ny=dx/d;
    const bristleWave=rig.bristleBlend>0.2?Math.sin(frac*Math.PI*8)*0.55*rig.bristleBlend:0;
    // Sleek organic taper: plush base -> gentle body -> dainty rounded tip.
    const baseTaper=frac<0.15
      ? lerp(2.65,2.35,frac/0.15)
      : lerp(2.35,1.08,Math.pow((frac-0.15)/0.85,0.92));
    const halfW=(baseTaper+bristleWave)*puff;
    leftEdge.push({x:samples[i].x+nx*halfW,y:samples[i].y+ny*halfW});
    rightEdge.push({x:samples[i].x-nx*halfW,y:samples[i].y-ny*halfW});
  }

  const tip=samples[samples.length-1];
  cx.save();
  cx.globalAlpha=catAlpha;
  cx.translate(anchorX,anchorY);
  cx.scale(spriteScale,spriteScale);
  cx.beginPath();
  cx.moveTo(leftEdge[0].x,leftEdge[0].y);
  for(let i=1;i<leftEdge.length;i++)cx.lineTo(leftEdge[i].x,leftEdge[i].y);
  for(let i=rightEdge.length-1;i>=0;i--)cx.lineTo(rightEdge[i].x,rightEdge[i].y);
  cx.closePath();

  cx.fillStyle=makeLinearPaint(
    cx,
    samples[0].x,samples[0].y,
    tip.x,tip.y,
    [
      [0,palette.ink],
      [0.55,palette.ink],
      [1,tones.lit]
    ],
    palette.ink
  );
  cx.fill();

  // Seamless rounded root & tip caps.
  cx.beginPath();
  cx.arc(samples[0].x,samples[0].y,2.55*puff,0,TAU);
  cx.arc(tip.x,tip.y,1.08*puff,0,TAU);
  cx.fill();

  // Subtle rim highlight inset gently along the upper-outer tail fur.
  const rimBoost=tipCurl>0.2?0.06*tipCurl:0;
  const rimCol=palette.dark
    ? withAlpha(palette.mint,0.30+rimBoost)
    : withAlpha(palette.paper,0.18+rimBoost*0.6);
  const rimEdge=tip.x<=samples[0].x?leftEdge:rightEdge;
  const rimCount=samples.length-3;
  if(rimCount>=2){
    const insetFrac=palette.dark?1.0:0.62;
    const lastIdx=samples.length-2;
    const startX=lerp(samples[2].x,rimEdge[2].x,insetFrac);
    const startY=lerp(samples[2].y,rimEdge[2].y,insetFrac);
    const endX=lerp(samples[lastIdx].x,rimEdge[lastIdx].x,insetFrac);
    const endY=lerp(samples[lastIdx].y,rimEdge[lastIdx].y,insetFrac);
    cx.strokeStyle=makeLinearPaint(
      cx,
      startX,startY,
      endX,endY,
      [
        [0,withAlpha(palette.paper,0)],
        [0.25,rimCol],
        [0.80,rimCol],
        [1,withAlpha(palette.paper,0)]
      ],
      rimCol
    );
    cx.lineWidth=palette.dark?0.95:0.78;
    cx.lineCap='round';
    cx.lineJoin='round';
    cx.beginPath();
    cx.moveTo(startX,startY);
    for(let i=3;i<=lastIdx;i++){
      cx.lineTo(
        lerp(samples[i].x,rimEdge[i].x,insetFrac),
        lerp(samples[i].y,rimEdge[i].y,insetFrac)
      );
    }
    cx.stroke();
  }
  cx.restore();
}

function drawEar(
  cx:CatCanvas2D,
  rootX:number,
  rootY:number,
  angle:number,
  tipX:number,
  tipY:number,
  baseHalf:number,
  palette:CatPalette,
  near:boolean
){
  const tones=resolvePaletteTones(palette);
  cx.save();
  cx.translate(rootX,rootY);
  cx.rotate(angle);

  // Soft curved feline outer ear silhouette with gently rounded apex.
  cx.beginPath();
  cx.moveTo(-baseHalf,2.8);
  cx.bezierCurveTo(-baseHalf*1.02,tipY*0.36,-baseHalf*0.44,tipY*0.84,tipX,tipY);
  cx.bezierCurveTo(baseHalf*0.46,tipY*0.80,baseHalf*0.98,tipY*0.34,baseHalf,2.8);
  cx.closePath();
  cx.fillStyle=near
    ? makeLinearPaint(cx,tipX,tipY,0,2.8,[[0,tones.lit],[0.6,palette.ink],[1,palette.ink]],palette.ink)
    : makeLinearPaint(cx,tipX,tipY,0,2.8,[[0,palette.farInk],[0.65,palette.ink],[1,tones.deep]],palette.farInk);
  cx.fill();

  // Soft radial velvet inner ear cavity fading smoothly into the dark ear base.
  cx.beginPath();
  cx.moveTo(-baseHalf*0.48,1.5);
  cx.quadraticCurveTo(-baseHalf*0.40,tipY*0.46,tipX*0.72,tipY*0.68);
  cx.quadraticCurveTo(baseHalf*0.40,tipY*0.42,baseHalf*0.46,1.5);
  cx.closePath();
  cx.fillStyle=makeRadialPaint(
    cx,
    tipX*0.28,tipY*0.28,0.4,
    0,tipY*0.26,baseHalf*1.15,
    [
      [0,palette.innerEar],
      [0.65,withAlpha(palette.innerEar,0.55)],
      [1,withAlpha(palette.ink,0.1)]
    ],
    palette.innerEar
  );
  cx.fill();

  // Delicate inner ear fur wisps on the near ear.
  if(near){
    cx.strokeStyle=withAlpha(tones.lit,0.85);
    cx.lineWidth=0.65;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(-baseHalf*0.52,0.4);
    cx.quadraticCurveTo(-baseHalf*0.18,-0.8,baseHalf*0.04,-0.2);
    cx.moveTo(-baseHalf*0.42,-1.1);
    cx.quadraticCurveTo(-baseHalf*0.12,-2.1,baseHalf*0.12,-1.5);
    cx.stroke();
  }

  // Subtle rim light along the outer-upper edge of the ear.
  const rimCol=palette.dark
    ? withAlpha(palette.mint,near?0.34:0.20)
    : withAlpha(palette.paper,near?0.20:0.10);
  cx.strokeStyle=rimCol;
  cx.lineWidth=0.8;
  cx.lineCap='round';
  cx.beginPath();
  cx.moveTo(-baseHalf*0.86,0.2);
  cx.quadraticCurveTo(-baseHalf*0.64,tipY*0.62,tipX,tipY);
  cx.stroke();
  cx.restore();
}

/** Traces a pointed feline almond eye path in the current local origin. */
function traceLocalAlmondEye(cx:CatCanvas2D,rx:number,ry:number){
  cx.beginPath();
  cx.moveTo(-rx,0.12);
  cx.bezierCurveTo(-rx*0.52,-ry*1.28,rx*0.48,-ry*1.28,rx,-0.08);
  cx.bezierCurveTo(rx*0.48,ry*1.22,-rx*0.52,ry*1.22,-rx,0.12);
  cx.closePath();
}

/** Draws one jewel-like aurora cat eye with radial iris depth, eyelid shadow, pupil, and twin catchlights. */
function drawJewelEye(
  cx:CatCanvas2D,
  x:number,
  y:number,
  rx:number,
  ry:number,
  tilt:number,
  px:number,
  py:number,
  pupilRx:number,
  pupilRy:number,
  blinkOpen:number,
  palette:CatPalette
){
  const tones=resolvePaletteTones(palette);
  const cosT=Math.cos(-tilt);
  const sinT=Math.sin(-tilt);
  const lpx=px*cosT-py*sinT;
  const lpy=px*sinT+py*cosT;

  cx.save();
  cx.translate(x,y);
  cx.rotate(tilt);

  traceLocalAlmondEye(cx,rx,ry);
  cx.fillStyle=makeRadialPaint(
    cx,
    rx*0.05,ry*0.36,0.35,
    0,0,Math.max(rx,ry)*1.18,
    [
      [0,tones.irisGlow],
      [0.44,palette.mint],
      [0.84,tones.irisDeep],
      [1,'#0d4a44']
    ],
    palette.mint
  );
  cx.fill();

  if(cx.clip){
    cx.save();
    traceLocalAlmondEye(cx,rx,ry);
    cx.clip();

    // Soft upper-eyelid shadow adds instant studio depth and warmth.
    cx.fillStyle=withAlpha(tones.deep,0.34);
    cx.beginPath();
    cx.ellipse(0,-ry*1.02,rx*1.25,ry*0.72,0,0,TAU);
    cx.fill();

    // Soft glowing bottom iris crescent catching ambient aurora light.
    cx.fillStyle=withAlpha(tones.irisGlow,0.42);
    cx.beginPath();
    cx.ellipse(lpx*0.18,ry*0.58,rx*0.64,ry*0.36,0,0,TAU);
    cx.fill();

    // Expressive cursor-tracking feline slit pupil with subtle dark-teal inner rim.
    cx.fillStyle=withAlpha('#0b2f2d',0.55);
    cx.beginPath();
    cx.ellipse(lpx,lpy,pupilRx+0.28,pupilRy+0.18,-tilt*0.5,0,TAU);
    cx.fill();

    cx.fillStyle=tones.deep;
    cx.beginPath();
    cx.ellipse(lpx,lpy,pupilRx,pupilRy,-tilt*0.5,0,TAU);
    cx.fill();

    // Twin crisp catchlights (primary pearl + delicate lower bounce sparkle).
    if(blinkOpen>0.42){
      cx.fillStyle=palette.paper;
      cx.beginPath();
      cx.arc(-rx*0.32+lpx*0.35,-ry*0.36+lpy*0.35,0.68*(rx/3.2),0,TAU);
      cx.fill();
      cx.fillStyle=withAlpha(palette.paper,0.72);
      cx.beginPath();
      cx.arc(rx*0.28+lpx*0.22,ry*0.34+lpy*0.22,0.34*(rx/3.2),0,TAU);
      cx.fill();
    }
    cx.restore();
  }else{
    cx.fillStyle=tones.deep;
    cx.beginPath();
    cx.ellipse(lpx,lpy,pupilRx,pupilRy,-tilt*0.5,0,TAU);
    cx.fill();
    if(blinkOpen>0.42){
      cx.fillStyle=palette.paper;
      cx.beginPath();
      cx.arc(-rx*0.3+lpx*0.35,-ry*0.35+lpy*0.35,0.62,0,TAU);
      cx.fill();
    }
  }

  // Subtle dark upper lash line framing the top curve of the eye.
  cx.strokeStyle=withAlpha(tones.deep,0.85);
  cx.lineWidth=0.72;
  cx.lineCap='round';
  cx.beginPath();
  cx.moveTo(-rx*1.04,0.12);
  cx.bezierCurveTo(-rx*0.52,-ry*1.32,rx*0.48,-ry*1.32,rx*1.02,-0.1);
  cx.stroke();
  cx.restore();
}

function drawNeckCollar(
  cx:CatCanvas2D,
  rig:CatRigPose,
  palette:CatPalette,
  timeSec:number,
  reducedMotion:boolean
){
  const cxNeck=lerp(rig.shX+1.0,rig.headX-0.4,0.48);
  const cyNeck=lerp(rig.shY-1.0,rig.headY+6.8,0.52);
  const shimmer=reducedMotion?0.72:0.58+0.42*Math.sin(timeSec*2.4);
  const bellSwing=reducedMotion?0:Math.sin(timeSec*3.0)*0.28;
  cx.save();
  cx.translate(cxNeck,cyNeck);
  cx.rotate(rig.headRot*0.42);

  // Soft subtle aurora glow under the fitted collar strap.
  cx.strokeStyle=withAlpha(palette.mint,0.22*shimmer);
  cx.lineWidth=2.9;
  cx.lineCap='round';
  cx.beginPath();
  cx.moveTo(-5.0,-0.4);
  cx.quadraticCurveTo(0.9,2.4,5.8,-0.2);
  cx.stroke();

  // Sleek fitted collar strap with linear highlight.
  cx.strokeStyle=makeLinearPaint(
    cx,
    -5.0,0,
    5.8,0,
    [
      [0,withAlpha(palette.mintSec,0.92)],
      [0.45,palette.mint],
      [0.75,'#8efce2'],
      [1,palette.mintSec]
    ],
    palette.mint
  );
  cx.lineWidth=1.55;
  cx.beginPath();
  cx.moveTo(-5.0,-0.4);
  cx.quadraticCurveTo(0.9,2.4,5.8,-0.2);
  cx.stroke();

  // Refined miniature bell pendant with soft specular glint.
  const bx=3.2+bellSwing;
  const by=2.25;
  cx.fillStyle=makeRadialPaint(
    cx,
    bx-0.45,by-0.5,0.2,
    bx,by,1.6,
    [
      [0,'#e8fff8'],
      [0.45,palette.accent],
      [1,'#295259']
    ],
    palette.accent
  );
  cx.beginPath();
  cx.arc(bx,by,1.42,0,TAU);
  cx.fill();
  cx.strokeStyle=withAlpha(palette.ink,0.45);
  cx.lineWidth=0.45;
  cx.beginPath();
  cx.moveTo(bx-1.0,by+0.35);
  cx.quadraticCurveTo(bx,by+0.72,bx+1.0,by+0.3);
  cx.stroke();
  cx.fillStyle=withAlpha(palette.paper,0.88*shimmer);
  cx.beginPath();
  cx.arc(bx-0.42,by-0.45,0.42,0,TAU);
  cx.fill();
  cx.restore();
}

function drawHeadAccessories(
  cx:CatCanvas2D,
  accessories:readonly string[],
  palette:CatPalette,
  timeSec:number,
  reducedMotion:boolean
){
  const hasGlasses=accessories.includes('code-glasses');
  const hasNightCap=accessories.includes('night-cap');
  const hasStarPin=accessories.includes('star-pin');
  const hasHalo=accessories.includes('constellation-halo');

  if(hasGlasses){
    cx.save();
    cx.fillStyle=withAlpha(palette.mint,palette.dark?0.14:0.09);
    cx.beginPath();
    cx.ellipse(-0.3,-0.1,3.3,2.4,0.06,0,TAU);
    cx.fill();
    cx.beginPath();
    cx.ellipse(6.7,0.15,2.7,2.2,-0.04,0,TAU);
    cx.fill();
    cx.strokeStyle=palette.mint;
    cx.lineWidth=0.98;
    cx.lineCap='round';
    cx.beginPath();
    cx.ellipse(-0.3,-0.1,3.35,2.45,0.06,0,TAU);
    cx.stroke();
    cx.beginPath();
    cx.ellipse(6.7,0.15,2.75,2.25,-0.04,0,TAU);
    cx.stroke();
    cx.beginPath();
    cx.moveTo(3.05,0.0);
    cx.lineTo(3.95,0.05);
    cx.moveTo(-3.65,-0.35);
    cx.lineTo(-6.8,-1.0);
    cx.stroke();
    cx.restore();
  }

  if(hasNightCap){
    const bob=reducedMotion?0:Math.sin(timeSec*2.1)*0.8;
    const sway=reducedMotion?0:Math.cos(timeSec*1.7)*0.42;
    cx.save();
    cx.beginPath();
    cx.moveTo(-5.8,-6.6);
    cx.quadraticCurveTo(-3.2+sway,-17.4,4.8,-7.3);
    cx.quadraticCurveTo(-0.6,-5.8,-5.8,-6.6);
    cx.closePath();
    cx.fillStyle=withAlpha(palette.accent,0.92);
    cx.fill();
    cx.strokeStyle=palette.mint;
    cx.lineWidth=1.35;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(-5.6,-6.5);
    cx.quadraticCurveTo(-0.4,-5.6,4.6,-7.1);
    cx.stroke();
    cx.beginPath();
    cx.arc(-3.0+sway,-14.6+bob,1.9,0,TAU);
    cx.fillStyle=palette.mint;
    cx.fill();
    cx.beginPath();
    cx.arc(-3.5+sway,-15.0+bob,0.55,0,TAU);
    cx.fillStyle=withAlpha(palette.paper,0.78);
    cx.fill();
    cx.restore();
  }

  if(hasStarPin){
    const pulse=reducedMotion?1:0.92+0.12*Math.sin(timeSec*3.2);
    const pinX=hasNightCap?-6.4:-5.6;
    const pinY=hasNightCap?-6.0:-5.4;
    const r=2.5*pulse;
    cx.save();
    cx.translate(pinX,pinY);
    cx.fillStyle=palette.mint;
    cx.beginPath();
    cx.moveTo(0,-r);
    cx.quadraticCurveTo(0.4,-0.4,r,0);
    cx.quadraticCurveTo(0.4,0.4,0,r);
    cx.quadraticCurveTo(-0.4,0.4,-r,0);
    cx.quadraticCurveTo(-0.4,-0.4,0,-r);
    cx.closePath();
    cx.fill();
    cx.fillStyle=withAlpha(palette.paper,0.88);
    cx.beginPath();
    cx.arc(0,0,0.58,0,TAU);
    cx.fill();
    cx.restore();
  }

  if(hasHalo){
    const hover=reducedMotion?0:Math.sin(timeSec*2.2)*0.7;
    const baseY=hasNightCap?-18.6:-15.2;
    const orbitPhase=reducedMotion?0.4:timeSec*0.95;
    cx.save();
    cx.translate(0.1,baseY+hover);
    cx.rotate(-0.07);
    cx.strokeStyle=withAlpha(palette.mint,0.32);
    cx.lineWidth=2.0;
    cx.beginPath();
    cx.ellipse(0,0,9.4,2.2,0,0,TAU);
    cx.stroke();
    cx.strokeStyle=withAlpha(palette.mint,0.92);
    cx.lineWidth=0.95;
    cx.beginPath();
    cx.ellipse(0,0,9.4,2.2,0,0,TAU);
    cx.stroke();
    for(let i=0;i<3;i++){
      const ang=orbitPhase+(i*TAU)/3;
      const sx=Math.cos(ang)*9.4;
      const sy=Math.sin(ang)*2.2;
      const depth=0.72+0.28*Math.sin(ang);
      cx.fillStyle=i===0?palette.mint:palette.accent;
      cx.beginPath();
      cx.arc(sx,sy,1.18*depth,0,TAU);
      cx.fill();
    }
    cx.restore();
  }
}

function drawHead(
  cx:CatCanvas2D,
  frame:PetFrameSnapshot,
  rig:CatRigPose,
  palette:CatPalette,
  blinkOpen:number,
  accessories:readonly string[],
  timeSec:number,
  reducedMotion:boolean,
  headScaleRatioX=1,
  headSign:1|-1=1,
  headLeadX=0,
  microEarL=0,
  microEarR=0,
  microGazeX=0,
  microGazeY=0
){
  const tones=resolvePaletteTones(palette);
  const earPin=frame.pose==='run'?-0.22:frame.pose==='bristle'?-0.44:frame.pose==='nap'?-0.16:0;
  const curlNudge=reducedMotion?0:clamp(frame.tailTipCurl??0,-1,1)*0.04;
  const earL=clamp(frame.earAngleL+earPin+microEarL+curlNudge,-0.66,0.48);
  const earR=clamp(frame.earAngleR+earPin+microEarR+curlNudge*0.6,-0.66,0.48);

  cx.save();
  cx.translate(rig.headX+headLeadX,rig.headY);
  if(headScaleRatioX!==1)cx.scale(headScaleRatioX,1);
  cx.rotate(rig.headRot);

  // Expressive feline ears seated harmoniously on the crown.
  drawEar(cx,4.8,-4.8,0.24-earR*0.62,2.1,-8.8,3.9,palette,false);
  drawEar(cx,-5.4,-4.8,-0.28-earL*0.72,-2.4,-9.5,4.5,palette,true);

  // Fuller, rounder feline skull with soft plush cheeks and delicate tapered chin.
  cx.beginPath();
  cx.moveTo(0,-8.2);
  cx.bezierCurveTo(6.6,-8.2,10.5,-4.4,10.4,0.4);
  cx.bezierCurveTo(10.3,4.5,7.6,7.6,3.5,8.0);
  cx.quadraticCurveTo(0.3,8.3,-3.1,7.8);
  cx.bezierCurveTo(-8.4,7.1,-11.2,3.6,-10.8,-0.6);
  cx.bezierCurveTo(-10.4,-5.0,-6.2,-8.2,0,-8.2);
  cx.closePath();
  cx.fillStyle=makeRadialPaint(
    cx,
    -1.2,-4.6,1.6,
    0,0,12.5,
    [
      [0,tones.lit],
      [0.52,palette.ink],
      [1,tones.deep]
    ],
    palette.ink
  );
  cx.fill();

  // Gentle blended cheek fur tuft on near cheek (soft curved arc rather than hard triangle).
  cx.beginPath();
  cx.moveTo(-9.6,0.4);
  cx.quadraticCurveTo(-11.8,1.8,-11.4,3.0);
  cx.quadraticCurveTo(-10.4,4.0,-8.8,4.6);
  cx.closePath();
  cx.fillStyle=palette.ink;
  cx.fill();

  // Subtle fading skylight crown arc inset slightly onto upper fur.
  const crownRim=palette.dark?withAlpha(palette.mint,0.34):palette.rimHighlight;
  const crownInset=palette.dark?0:0.45;
  cx.strokeStyle=makeLinearPaint(
    cx,
    -7.4,-5.2,
    7.4,-5.0,
    [
      [0,withAlpha(palette.paper,0)],
      [0.3,crownRim],
      [0.7,crownRim],
      [1,withAlpha(palette.paper,0)]
    ],
    crownRim
  );
  cx.lineWidth=palette.dark?1.0:0.88;
  cx.lineCap='round';
  cx.beginPath();
  cx.moveTo(-7.2,-5.0+crownInset);
  cx.quadraticCurveTo(0,-8.3+crownInset,7.2,-4.8+crownInset);
  cx.stroke();

  // Lustrous aurora feline eyes.
  const isNap=frame.pose==='nap';
  const isHappy=frame.mood==='affectionate' || frame.pose==='celebrate' || frame.pose==='stretch';
  const isGrumpy=frame.pose==='bristle' || frame.mood==='grumpy' || frame.mood==='alert';

  if(isNap){
    cx.strokeStyle=palette.mint;
    cx.lineWidth=1.28;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(-2.8,0.25);
    cx.quadraticCurveTo(-0.2,2.25,2.4,0.45);
    cx.moveTo(4.9,0.55);
    cx.quadraticCurveTo(6.7,2.1,8.5,0.55);
    cx.stroke();
  }else if(isHappy){
    cx.strokeStyle=palette.mint;
    cx.lineWidth=1.35;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(-2.8,0.85);
    cx.quadraticCurveTo(-0.2,-1.85,2.4,0.95);
    cx.moveTo(4.9,0.85);
    cx.quadraticCurveTo(6.7,-1.45,8.5,0.95);
    cx.stroke();
  }else{
    const px=clamp((frame.eyeOffsetX+microGazeX)*headSign,-1,1)*0.85;
    const py=clamp(frame.eyeOffsetY+microGazeY,-1,1)*0.62;
    const pupilRx=isGrumpy?0.58:(frame.mood==='playful' || frame.mood==='curious'?1.28:0.96);
    const pupilRy=isGrumpy?1.82:1.72;

    cx.save();
    cx.scale(1,blinkOpen);
    drawJewelEye(cx,-0.3,-0.1,3.15,2.15,0.12,px,py,pupilRx,pupilRy,blinkOpen,palette);
    drawJewelEye(cx,6.7,0.15,2.55,1.98,-0.10,px*0.85,py*0.85,pupilRx*0.84,pupilRy*0.90,blinkOpen,palette);

    // Slanted alert/grumpy brow lids.
    if(isGrumpy){
      cx.fillStyle=palette.ink;
      cx.beginPath();
      cx.moveTo(-3.6,-2.8);
      cx.lineTo(3.1,-0.85);
      cx.lineTo(3.1,-3.2);
      cx.closePath();
      cx.fill();
      cx.beginPath();
      cx.moveTo(4.0,-0.65);
      cx.lineTo(9.5,-2.6);
      cx.lineTo(9.5,-3.2);
      cx.lineTo(4.0,-3.2);
      cx.closePath();
      cx.fill();
    }
    cx.restore();
  }

  // Soft rounded feline nose with micro specular dot.
  cx.fillStyle=palette.mint;
  cx.beginPath();
  cx.moveTo(3.15,2.45);
  cx.quadraticCurveTo(4.35,2.15,5.55,2.45);
  cx.quadraticCurveTo(4.95,3.55,4.35,3.72);
  cx.quadraticCurveTo(3.75,3.55,3.15,2.45);
  cx.closePath();
  cx.fill();
  cx.fillStyle=withAlpha(palette.paper,0.65);
  cx.beginPath();
  cx.arc(4.1,2.6,0.34,0,TAU);
  cx.fill();

  // Gentle feline 'w' muzzle smile or celebratory open meow.
  if(frame.pose==='celebrate'){
    cx.fillStyle=withAlpha(palette.mint,0.78);
    cx.beginPath();
    cx.ellipse(4.35,5.0,1.05,0.85,0,0,TAU);
    cx.fill();
  }else if(isHappy || frame.mood==='proud' || frame.mood==='playful'){
    cx.strokeStyle=withAlpha(palette.mint,0.64);
    cx.lineWidth=0.88;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(2.55,4.35);
    cx.quadraticCurveTo(3.45,5.35,4.35,4.15);
    cx.quadraticCurveTo(5.2,5.35,6.05,4.35);
    cx.stroke();
  }else{
    cx.strokeStyle=withAlpha(palette.mint,0.34);
    cx.lineWidth=0.72;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(3.1,4.4);
    cx.quadraticCurveTo(3.75,4.95,4.35,4.2);
    cx.quadraticCurveTo(4.95,4.95,5.55,4.4);
    cx.stroke();
  }

  // Balanced, fine tapered whiskers fading gently out toward the tips on both cheeks.
  const whiskWiggle=reducedMotion?0:Math.sin(timeSec*3.4)*0.28;
  cx.lineWidth=0.68;
  cx.lineCap='round';

  const leftWhiskPaint=makeLinearPaint(
    cx,-8.6,3.0,-16.0,3.8,
    [[0,palette.whisker],[0.76,palette.whisker],[1,withAlpha(palette.paper,0)]],
    palette.whisker
  );
  cx.strokeStyle=leftWhiskPaint;
  cx.beginPath();
  cx.moveTo(-8.8,2.4);
  cx.quadraticCurveTo(-12.2,1.8,-15.6,2.4+whiskWiggle);
  cx.moveTo(-8.6,3.7);
  cx.quadraticCurveTo(-12.0,4.0,-15.0,4.9+whiskWiggle*0.65);
  cx.stroke();

  const rightWhiskPaint=makeLinearPaint(
    cx,8.2,3.0,15.6,3.8,
    [[0,palette.whisker],[0.76,palette.whisker],[1,withAlpha(palette.paper,0)]],
    palette.whisker
  );
  cx.strokeStyle=rightWhiskPaint;
  cx.beginPath();
  cx.moveTo(8.4,2.5);
  cx.quadraticCurveTo(11.8,1.9,15.2,2.6-whiskWiggle*0.6);
  cx.moveTo(8.2,3.7);
  cx.quadraticCurveTo(11.4,4.1,14.6,5.0);
  cx.stroke();

  drawHeadAccessories(cx,accessories,palette,timeSec,reducedMotion);
  cx.restore();
}

function drawNapZzz(cx:CatCanvas2D,rig:CatRigPose,palette:CatPalette,timeSec:number){
  cx.save();
  cx.strokeStyle=withAlpha(palette.mint,0.68);
  cx.lineWidth=1.15;
  cx.lineCap='round';
  cx.lineJoin='round';
  for(let i=0;i<2;i++){
    const phase=(timeSec*0.42+i*0.5)%1;
    const alpha=Math.sin(phase*Math.PI)*0.75;
    if(alpha<=0.04)continue;
    const x=rig.headX+6+i*5+Math.sin(phase*TAU)*2.4;
    const y=rig.headY-10-phase*15;
    const sz=2.4+i*1.0;
    cx.globalAlpha=alpha;
    cx.beginPath();
    cx.moveTo(x-sz,y-sz);
    cx.lineTo(x+sz,y-sz);
    cx.lineTo(x-sz,y+sz);
    cx.lineTo(x+sz,y+sz);
    cx.stroke();
  }
  cx.restore();
}

function drawCelebrateSparkles(cx:CatCanvas2D,rig:CatRigPose,palette:CatPalette,timeSec:number){
  cx.save();
  for(let i=0;i<2;i++){
    const phase=(timeSec*1.4+i*0.5)%1;
    const alpha=Math.sin(phase*Math.PI)*0.85;
    if(alpha<=0.05)continue;
    const x=rig.headX+(i===0?-13:14);
    const y=rig.headY-6-phase*9;
    const r=2.4*(0.7+0.4*Math.sin(phase*Math.PI));
    cx.globalAlpha=alpha;
    cx.fillStyle=i===0?palette.mint:palette.accent;
    cx.beginPath();
    cx.moveTo(x,y-r);
    cx.quadraticCurveTo(x+0.28,y-0.28,x+r,y);
    cx.quadraticCurveTo(x+0.28,y+0.28,x,y+r);
    cx.quadraticCurveTo(x-0.28,y+0.28,x-r,y);
    cx.quadraticCurveTo(x-0.28,y-0.28,x,y-r);
    cx.closePath();
    cx.fill();
  }
  cx.restore();
}

function drawGroundShadow(
  cx:CatCanvas2D,
  frame:PetFrameSnapshot,
  rig:CatRigPose,
  anchorX:number,
  anchorY:number,
  torsoSignedScaleX:number,
  spriteScale:number,
  palette:CatPalette,
  catAlpha:number
){
  if(frame.pose==='dragged')return;
  const airborne=frame.pose==='hop' || frame.pose==='fall';
  const airFade=airborne?0.34:1.0;
  const airScale=airborne?0.70:1.0;
  const bodySign=torsoSignedScaleX>=0?1:-1;
  const shadowHalfW=(rig.sitBlend>0.6?14.5:rig.napBlend>0.6?18.5:19.0)*spriteScale*airScale;
  const shadowHalfH=3.4*spriteScale*airScale;
  const shadowCenterX=(rig.sitBlend>0.6?0:rig.napBlend>0.6?0.4:-0.6)*spriteScale;
  const baseColor=palette.dark?palette.mint:(palette.inkDeep??palette.ink);
  const centerAlpha=(palette.dark?0.17:0.16)*airFade;

  // Feathered radial ambient shadow eliminates the flat grey disc look.
  cx.save();
  cx.globalAlpha=catAlpha;
  cx.translate(anchorX+shadowCenterX*bodySign,anchorY+1.4);
  cx.scale(1,shadowHalfH/Math.max(1,shadowHalfW));
  cx.beginPath();
  cx.arc(0,0,shadowHalfW,0,TAU);
  cx.fillStyle=makeRadialPaint(
    cx,
    0,0,0,
    0,0,shadowHalfW,
    [
      [0,withAlpha(baseColor,centerAlpha)],
      [0.52,withAlpha(baseColor,centerAlpha*0.52)],
      [1,withAlpha(baseColor,0)]
    ],
    withAlpha(baseColor,centerAlpha*0.65)
  );
  cx.fill();
  cx.restore();

  // Subtle localized contact shadows right beneath grounded paws.
  if(!airborne && rig.napBlend<0.7){
    const pawContacts:[number,number][]=[
      [rig.frontNearX,rig.frontNearY],
      [rig.frontFarX,rig.frontFarY],
      [rig.hindNearX,rig.hindNearY],
      [rig.hindFarX,rig.hindFarY]
    ];
    cx.save();
    cx.globalAlpha=catAlpha;
    cx.fillStyle=withAlpha(baseColor,palette.dark?0.14:0.15);
    for(const [px,py] of pawContacts){
      if(py<-1.2)continue;
      const sx=anchorX+(px+0.8)*torsoSignedScaleX*spriteScale;
      const sy=anchorY+0.6;
      cx.beginPath();
      cx.ellipse(sx,sy,3.1*spriteScale,0.95*spriteScale,0,0,TAU);
      cx.fill();
    }
    cx.restore();
  }
}

export type DrawArticulatedCatOptions={
  frame:PetFrameSnapshot;
  anim:CatAnimState;
  anchorX:number;
  anchorY:number;
  scale?:number;
  palette:CatPalette;
  accessories:readonly string[];
  languageHint?:string;
  reducedMotion:boolean;
  catAlpha:number;
};

/** Renders the complete articulated 4-limbed feline cat in stage-anchored sprite canvas coordinates. */
export function drawArticulatedCat(cx:CatCanvas2D,opts:DrawArticulatedCatOptions){
  const {frame,anim,anchorX,anchorY,palette,accessories,reducedMotion,catAlpha}=opts;
  if(catAlpha<=0.02)return;

  const rig=anim.rig;
  const spriteScale=opts.scale??DEFAULT_SPRITE_SCALE;
  anim.worldScale=spriteScale;

  const facing:1|-1=frame.facing>=0?1:-1;
  const bodyFacing=reducedMotion?facing:anim.turn.bodyFacing;
  const headFacing=reducedMotion?facing:anim.turn.headFacing;
  const bodySign:1|-1=bodyFacing>=0?1:-1;
  const headSign:1|-1=headFacing>=0?1:-1;
  const bodyTurnWidth=reducedMotion?1:clamp(Math.abs(bodyFacing),0.36,1);
  const headTurnWidth=reducedMotion?1:clamp(Math.abs(headFacing),0.34,1);
  const torsoSignedScaleX=bodySign*rig.bodyScaleX*bodyTurnWidth;
  const headSignedScaleX=headSign*rig.bodyScaleX*headTurnWidth;
  const headScaleRatioX=headSignedScaleX/torsoSignedScaleX;
  const headLeadX=!reducedMotion && anim.turn.active
    ? -Math.sin(clamp(anim.turn.progress*1.4,0,1)*Math.PI)*1.5*(bodySign===anim.turn.toSign?-1:1)
    : 0;

  // Transform rump tail-root anchor into un-squashed stage-aligned sprite space.
  const rumpLocalX=rig.hipX-rig.hipR*0.36;
  const rumpLocalY=rig.hipY-rig.hipR*0.18+rig.sitBlend*3.8+rig.napBlend*3.6;
  const rot=rig.bodyRot*bodySign;
  const cosR=Math.cos(rot);
  const sinR=Math.sin(rot);
  const rsx=rumpLocalX*torsoSignedScaleX;
  const rsy=rumpLocalY*rig.bodyScaleY;
  const rumpSpriteX=rsx*cosR-rsy*sinR;
  const rumpSpriteY=rsx*sinR+rsy*cosR;

  drawGroundShadow(cx,frame,rig,anchorX,anchorY,torsoSignedScaleX,spriteScale,palette,catAlpha);

  // 1. Tail behind torso in un-squashed world-aligned sprite space (decoupled from torso turn squash).
  if(rig.napBlend<0.6){
    drawTaperedTail(
      cx,frame,rig,anchorX,anchorY,spriteScale,catAlpha,
      rumpSpriteX,rumpSpriteY,bodySign,palette,anim.timeSec,reducedMotion
    );
  }

  cx.save();
  cx.globalAlpha=catAlpha;
  cx.translate(anchorX,anchorY);
  cx.rotate(rot);
  cx.scale(torsoSignedScaleX*spriteScale,rig.bodyScaleY*spriteScale);

  const shoulder:CatPoint={x:rig.shX,y:rig.shY};
  const hip:CatPoint={x:rig.hipX,y:rig.hipY};
  const farFrontPaw:CatPoint={x:rig.frontFarX,y:rig.frontFarY};
  const nearFrontPaw:CatPoint={x:rig.frontNearX,y:rig.frontNearY};
  const farHindPaw:CatPoint={x:rig.hindFarX,y:rig.hindFarY};
  const nearHindPaw:CatPoint={x:rig.hindNearX,y:rig.hindNearY};

  // 2. Far-side limbs with smooth underbelly shadow transition.
  if(rig.napBlend<0.75){
    drawHindLeg(cx,{x:hip.x+1.1,y:hip.y},farHindPaw,rig.hindFarPawRot,rig.sitBlend,palette,true);
    drawFrontLeg(cx,{x:shoulder.x+1.0,y:shoulder.y},farFrontPaw,rig.frontFarPawRot,palette,true);
  }

  // 3. Sculpted velvet flexible-spine feline torso + seamless neck.
  drawTorso(cx,rig,palette);

  // 4. Near-side limbs with velvet shading and dainty feline paws.
  if(rig.napBlend>=0.75){
    cx.save();
    cx.fillStyle=palette.ink;
    drawPaw(cx,nearFrontPaw,0,1.0,true,palette);
    cx.restore();
  }else{
    drawHindLeg(cx,hip,nearHindPaw,rig.hindNearPawRot,rig.sitBlend,palette,false);
    drawFrontLeg(cx,shoulder,nearFrontPaw,rig.frontNearPawRot,palette,false);
  }

  // 5. Fitted collar wraps smoothly around neck between torso and head.
  if(accessories.includes('aurora-collar')){
    drawNeckCollar(cx,rig,palette,anim.timeSec,reducedMotion);
  }

  // 6. Articulated head with head-lead turn transform, micro ear flicks, and accessories.
  drawHead(
    cx,
    frame,
    rig,
    palette,
    anim.blinkOpen,
    accessories,
    anim.timeSec,
    reducedMotion,
    headScaleRatioX,
    headSign,
    headLeadX,
    reducedMotion?0:anim.micro.earOffsetL,
    reducedMotion?0:anim.micro.earOffsetR,
    reducedMotion?0:anim.micro.gazeX*0.28,
    reducedMotion?0:anim.micro.gazeY*0.24
  );

  // 7. Subtle pose accents (nap Zzz / celebration sparkles).
  if(frame.pose==='nap' && !reducedMotion){
    drawNapZzz(cx,rig,palette,anim.timeSec);
  }else if(frame.pose==='celebrate' && !reducedMotion){
    drawCelebrateSparkles(cx,rig,palette,anim.timeSec);
  }

  cx.restore();

  // 8. Curled tail wraps cleanly in front of haunch during nap (un-squashed world-aligned space).
  if(rig.napBlend>=0.6){
    drawTaperedTail(
      cx,frame,rig,anchorX,anchorY,spriteScale,catAlpha,
      rumpSpriteX,rumpSpriteY,bodySign,palette,anim.timeSec,reducedMotion
    );
  }
}

export type CatMoodPreset=PetMood;
