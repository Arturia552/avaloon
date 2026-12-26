import type {PetFrameSnapshot,PetMood,PetPose} from '../pet';
import {withAlpha} from './tokens';

const TAU=Math.PI*2;

export type CatPoint={x:number;y:number};

export type CatPalette={
  ink:string;
  farInk:string;
  rimHighlight:string;
  innerEar:string;
  mint:string;
  mintSec:string;
  accent:string;
  paper:string;
  whisker:string;
  dark:boolean;
};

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
}

export type CatRigPose={
  shX:number;
  shY:number;
  hipX:number;
  hipY:number;
  spineArch:number;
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

export type CatAnimState={
  initialized:boolean;
  lastNowMs:number;
  lastFrameX:number;
  lastFacing:number;
  timeSec:number;
  gaitPhase:number;
  turnSquash:number;
  blinkClock:number;
  nextBlinkAt:number;
  blinkOpen:number;
  rig:CatRigPose;
};

function clamp(v:number,min:number,max:number):number{
  return Math.max(min,Math.min(max,v));
}

function lerp(a:number,b:number,t:number):number{
  return a+(b-a)*t;
}

/** Computes the local rump tail-attachment anchor matching the engine's Verlet tail root. */
export function rigTailRootLocal(pose:PetPose):CatPoint{
  switch(pose){
    case 'idle':
    case 'perch':
      return {x:-10.0,y:-8.0};
    case 'walk':
      return {x:-13.5,y:-17.5};
    case 'run':
      return {x:-15.0,y:-18.0};
    case 'hop':
      return {x:-13.0,y:-15.0};
    case 'fall':
      return {x:-13.0,y:-20.5};
    case 'stretch':
      return {x:-12.5,y:-23.0};
    case 'nap':
      return {x:-11.0,y:-6.5};
    case 'bristle':
      return {x:-12.5,y:-21.5};
    case 'celebrate':
      return {x:-9.5,y:-10.0};
    case 'dragged':
      return {x:-4.5,y:-9.0};
    case 'peek':
      return {x:-12.0,y:-12.5};
    case 'orb':
      return {x:-8.0,y:-16.0};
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
      pawRot:s>0.82?(s-0.82)*1.4:0
    };
  }
  const s=(u-stanceFrac)/(1-stanceFrac);
  const swingSin=Math.sin(s*Math.PI);
  const smooth=0.5-0.5*Math.cos(s*Math.PI);
  return {
    dx:lerp(-strideX,strideX,smooth),
    dy:-swingSin*liftY,
    pawRot:s<0.55?0.42*swingSin:-0.18*swingSin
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
  const purr=reducedMotion?0:(frame.mood==='affectionate'?Math.sin(timeSec*26)*0.3:0);
  const eyeY=clamp(frame.eyeOffsetY,-1,1);
  const eyeX=clamp(frame.eyeOffsetX*frame.facing,-1,1);

  if(frame.pose==='walk'){
    // Four-beat feline lateral walk: far hind -> far front -> near hind -> near front.
    const nh=evalGaitFoot(gaitPhase,0.0,6.8,4.6,0.58);
    const nf=evalGaitFoot(gaitPhase,0.28,7.0,4.8,0.58);
    const fh=evalGaitFoot(gaitPhase,0.50,6.8,4.6,0.58);
    const ff=evalGaitFoot(gaitPhase,0.78,7.0,4.8,0.58);
    const shBob=Math.sin(gaitPhase*TAU*2-0.4)*0.95;
    const hipBob=Math.sin(gaitPhase*TAU*2+1.2)*1.05;
    const headBob=Math.sin(gaitPhase*TAU*2-0.9)*0.55;
    return {
      shX:8.8,
      shY:-17.5+shBob,
      hipX:-10.4,
      hipY:-17.6+hipBob,
      spineArch:1.8+(hipBob-shBob)*0.4,
      bellyTuck:1.4,
      chestR:7.6,
      hipR:8.0,
      headX:17.2,
      headY:-25.4+headBob,
      headRot:0.05+eyeY*0.1+headBob*0.025,
      neckCurveX:13.4,
      neckCurveY:-21.4,
      frontNearX:9.4+nf.dx,
      frontNearY:nf.dy,
      frontNearPawRot:nf.pawRot,
      frontFarX:8.4+ff.dx,
      frontFarY:ff.dy,
      frontFarPawRot:ff.pawRot,
      hindNearX:-10.6+nh.dx,
      hindNearY:nh.dy,
      hindNearPawRot:nh.pawRot,
      hindFarX:-9.6+fh.dx,
      hindFarY:fh.dy,
      hindFarPawRot:fh.pawRot,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1,
      bodyScaleY:1,
      bodyRot:0.015
    };
  }

  if(frame.pose==='run'){
    // Rotary bounding gallop with dynamic spine flexion and extension.
    const nh=evalGaitFoot(gaitPhase,0.0,10.2,7.2,0.38);
    const fh=evalGaitFoot(gaitPhase,0.11,9.6,6.8,0.38);
    const nf=evalGaitFoot(gaitPhase,0.50,10.6,7.4,0.38);
    const ff=evalGaitFoot(gaitPhase,0.61,9.8,7.0,0.38);
    const flex=Math.sin(gaitPhase*TAU);
    const lift=Math.max(0,-Math.cos(gaitPhase*TAU))*2.8;
    const stretch=flex*2.2;
    return {
      shX:9.8+stretch,
      shY:-18.0-lift+flex*1.4,
      hipX:-11.0-stretch,
      hipY:-18.2-lift-flex*1.4,
      spineArch:-flex*3.6+1.6,
      bellyTuck:1.8-flex*0.6,
      chestR:7.4,
      hipR:7.8,
      headX:19.0+stretch*0.85,
      headY:-24.2-lift*0.65+flex*0.8,
      headRot:0.1-flex*0.05,
      neckCurveX:14.8+stretch,
      neckCurveY:-21.0-lift,
      frontNearX:10.4+nf.dx,
      frontNearY:nf.dy-lift*0.45,
      frontNearPawRot:nf.pawRot,
      frontFarX:9.0+ff.dx,
      frontFarY:ff.dy-lift*0.45,
      frontFarPawRot:ff.pawRot,
      hindNearX:-11.2+nh.dx,
      hindNearY:nh.dy-lift*0.45,
      hindNearPawRot:nh.pawRot,
      hindFarX:-9.8+fh.dx,
      hindFarY:fh.dy-lift*0.45,
      hindFarPawRot:fh.pawRot,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1.03,
      bodyScaleY:0.98,
      bodyRot:0.05-flex*0.06
    };
  }

  if(frame.pose==='hop'){
    return {
      shX:9.6,
      shY:-22.5,
      hipX:-10.2,
      hipY:-16.2,
      spineArch:1.8,
      bellyTuck:1.2,
      chestR:7.5,
      hipR:8.0,
      headX:17.2,
      headY:-30.2,
      headRot:-0.12,
      neckCurveX:13.8,
      neckCurveY:-26.2,
      frontNearX:19.5,
      frontNearY:-12.8,
      frontNearPawRot:0.45,
      frontFarX:16.5,
      frontFarY:-10.2,
      frontFarPawRot:0.42,
      hindNearX:-17.5,
      hindNearY:-1.2,
      hindNearPawRot:0.55,
      hindFarX:-14.5,
      hindFarY:-3.6,
      hindFarPawRot:0.5,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1.02,
      bodyScaleY:1.02,
      bodyRot:-0.08
    };
  }

  if(frame.pose==='fall'){
    return {
      shX:9.4,
      shY:-18.8,
      hipX:-10.2,
      hipY:-21.4,
      spineArch:4.2,
      bellyTuck:1.6,
      chestR:7.5,
      hipR:7.9,
      headX:17.2,
      headY:-25.4,
      headRot:0.15,
      neckCurveX:13.6,
      neckCurveY:-22.0,
      frontNearX:15.8,
      frontNearY:-2.8,
      frontNearPawRot:0.22,
      frontFarX:12.6,
      frontFarY:-4.2,
      frontFarPawRot:0.2,
      hindNearX:-13.6,
      hindNearY:-4.0,
      hindNearPawRot:0.32,
      hindFarX:-10.0,
      hindFarY:-5.4,
      hindFarPawRot:0.28,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1,
      bodyScaleY:1,
      bodyRot:0.06
    };
  }

  if(frame.pose==='stretch'){
    // Iconic cat front-down, rump-high stretch.
    const sway=reducedMotion?0:Math.sin(timeSec*2.8)*0.8;
    return {
      shX:8.6,
      shY:-9.2+sway*0.35,
      hipX:-10.5,
      hipY:-22.8-sway*0.45,
      spineArch:-3.6,
      bellyTuck:-0.4,
      chestR:7.2,
      hipR:8.0,
      headX:14.8,
      headY:-14.4+sway*0.35,
      headRot:-0.1,
      neckCurveX:12.0,
      neckCurveY:-11.8,
      frontNearX:22.2,
      frontNearY:0,
      frontNearPawRot:0,
      frontFarX:19.0,
      frontFarY:0,
      frontFarPawRot:0,
      hindNearX:-12.2,
      hindNearY:0,
      hindNearPawRot:0,
      hindFarX:-8.8,
      hindFarY:0,
      hindFarPawRot:0,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1.04,
      bodyScaleY:1,
      bodyRot:0
    };
  }

  if(frame.pose==='nap'){
    const sleepBreath=reducedMotion?0:Math.sin(timeSec*1.35);
    return {
      shX:3.2,
      shY:-9.4-sleepBreath*0.65,
      hipX:-9.2,
      hipY:-9.6-sleepBreath*0.55,
      spineArch:7.2+sleepBreath*0.65,
      bellyTuck:-2.6,
      chestR:7.8,
      hipR:8.8,
      headX:10.6,
      headY:-9.8-sleepBreath*0.3,
      headRot:0.22,
      neckCurveX:7.2,
      neckCurveY:-9.6,
      frontNearX:14.6,
      frontNearY:-0.8,
      frontNearPawRot:0,
      frontFarX:10.0,
      frontFarY:-0.8,
      frontFarPawRot:0,
      hindNearX:-4.6,
      hindNearY:-0.8,
      hindNearPawRot:0,
      hindFarX:-8.2,
      hindFarY:-0.8,
      hindFarPawRot:0,
      sitBlend:0.2,
      napBlend:1,
      bristleBlend:0,
      bodyScaleX:1.02+sleepBreath*0.015,
      bodyScaleY:1-sleepBreath*0.015,
      bodyRot:0
    };
  }

  if(frame.pose==='bristle'){
    const tremble=reducedMotion?0:Math.sin(timeSec*34)*0.4;
    return {
      shX:8.6,
      shY:-19.2+tremble,
      hipX:-9.6,
      hipY:-20.6-tremble,
      spineArch:10.5,
      bellyTuck:4.8,
      chestR:7.8,
      hipR:8.4,
      headX:16.2,
      headY:-22.5,
      headRot:0.14,
      neckCurveX:12.6,
      neckCurveY:-20.8,
      frontNearX:11.0,
      frontNearY:0,
      frontNearPawRot:0,
      frontFarX:7.4,
      frontFarY:0,
      frontFarPawRot:0,
      hindNearX:-11.4,
      hindNearY:0,
      hindNearPawRot:0,
      hindFarX:-7.8,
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
    const bounce=reducedMotion?0:Math.abs(Math.sin(timeSec*7.5))*4.2;
    const batL=reducedMotion?0:Math.sin(timeSec*14.5)*3.8;
    const batR=reducedMotion?0:Math.sin(timeSec*14.5+Math.PI)*3.8;
    return {
      shX:5.4,
      shY:-24.8-bounce,
      hipX:-5.8,
      hipY:-10.8-bounce*0.75,
      spineArch:3.8,
      bellyTuck:-0.8,
      chestR:7.8,
      hipR:9.2,
      headX:8.2,
      headY:-35.5-bounce,
      headRot:-0.08+Math.sin(timeSec*7.5)*0.07,
      neckCurveX:7.0,
      neckCurveY:-30.2-bounce,
      frontNearX:15.2+batL*0.45,
      frontNearY:-22.5-bounce-batL*0.55,
      frontNearPawRot:0.35,
      frontFarX:12.6+batR*0.45,
      frontFarY:-24.5-bounce-batR*0.55,
      frontFarPawRot:0.35,
      hindNearX:-1.2,
      hindNearY:-0.6-bounce*0.55,
      hindNearPawRot:bounce>1.5?0.25:0,
      hindFarX:-4.6,
      hindFarY:-0.6-bounce*0.55,
      hindFarPawRot:bounce>1.5?0.2:0,
      sitBlend:0.9,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1,
      bodyScaleY:1.02,
      bodyRot:-0.04
    };
  }

  if(frame.pose==='dragged'){
    const swing=reducedMotion?0:clamp(frame.vx*0.0009,-0.28,0.28)+Math.sin(timeSec*6.0)*0.07;
    const dangle=reducedMotion?0:Math.sin(timeSec*6.0-0.7)*2.2;
    return {
      shX:1.4,
      shY:-26.2,
      hipX:-2.2,
      hipY:-10.2,
      spineArch:0.8,
      bellyTuck:-1.4,
      chestR:7.6,
      hipR:8.0,
      headX:3.6,
      headY:-36.6,
      headRot:swing*0.45,
      neckCurveX:2.6,
      neckCurveY:-31.6,
      frontNearX:9.2+dangle*0.55,
      frontNearY:-15.0,
      frontNearPawRot:0.78,
      frontFarX:5.4-dangle*0.45,
      frontFarY:-14.0,
      frontFarPawRot:0.78,
      hindNearX:-4.6+dangle*0.85,
      hindNearY:4.6,
      hindNearPawRot:0.88,
      hindFarX:-0.2-dangle*0.65,
      hindFarY:5.4,
      hindFarPawRot:0.88,
      sitBlend:0,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:0.96,
      bodyScaleY:1.06,
      bodyRot:swing
    };
  }

  if(frame.pose==='peek'){
    const sway=reducedMotion?0:Math.sin(timeSec*2.0)*0.65;
    return {
      shX:8.0,
      shY:-13.5+sway*0.35,
      hipX:-9.6,
      hipY:-12.8,
      spineArch:3.6,
      bellyTuck:0.4,
      chestR:7.4,
      hipR:8.2,
      headX:16.2,
      headY:-20.6+sway*0.45,
      headRot:0.08+eyeY*0.14,
      neckCurveX:12.4,
      neckCurveY:-17.0,
      frontNearX:14.2,
      frontNearY:0,
      frontNearPawRot:0,
      frontFarX:10.6,
      frontFarY:0,
      frontFarPawRot:0,
      hindNearX:-8.6,
      hindNearY:0,
      hindNearPawRot:0,
      hindFarX:-11.6,
      hindFarY:0,
      hindFarPawRot:0,
      sitBlend:0.35,
      napBlend:0,
      bristleBlend:0,
      bodyScaleX:1,
      bodyScaleY:1,
      bodyRot:0.04
    };
  }

  // Default seated posture for idle, perch, and orb pre-morph.
  const isPerch=frame.pose==='perch';
  const headTilt=frame.mood==='curious'?0.13:frame.mood==='affectionate'?-0.11:eyeX*0.06;
  const frontShift=isPerch?1.2:0;
  return {
    shX:4.4+frontShift,
    shY:-22.5-breath*0.6+purr,
    hipX:-6.2,
    hipY:-9.8-breath*0.2,
    spineArch:4.8+breath*0.25,
    bellyTuck:-1.4,
    chestR:7.8,
    hipR:9.2,
    headX:6.8+frontShift+eyeX*1.0,
    headY:-33.4-breath*0.75+eyeY*0.85+purr,
    headRot:headTilt+eyeY*0.11,
    neckCurveX:5.8+frontShift,
    neckCurveY:-28.0-breath*0.55,
    frontNearX:8.0+frontShift,
    frontNearY:0,
    frontNearPawRot:0,
    frontFarX:4.2+frontShift,
    frontFarY:0,
    frontFarPawRot:0,
    hindNearX:-1.6,
    hindNearY:-0.4,
    hindNearPawRot:0,
    hindFarX:-5.0,
    hindFarY:-0.4,
    hindFarPawRot:0,
    sitBlend:1,
    napBlend:0,
    bristleBlend:0,
    bodyScaleX:1,
    bodyScaleY:1,
    bodyRot:isPerch?0.035:0
  };
}

function blendRigPose(cur:CatRigPose,target:CatRigPose,alpha:number):CatRigPose{
  const t=clamp(alpha,0,1);
  return {
    shX:lerp(cur.shX,target.shX,t),
    shY:lerp(cur.shY,target.shY,t),
    hipX:lerp(cur.hipX,target.hipX,t),
    hipY:lerp(cur.hipY,target.hipY,t),
    spineArch:lerp(cur.spineArch,target.spineArch,t),
    bellyTuck:lerp(cur.bellyTuck,target.bellyTuck,t),
    chestR:lerp(cur.chestR,target.chestR,t),
    hipR:lerp(cur.hipR,target.hipR,t),
    headX:lerp(cur.headX,target.headX,t),
    headY:lerp(cur.headY,target.headY,t),
    headRot:lerp(cur.headRot,target.headRot,t),
    neckCurveX:lerp(cur.neckCurveX,target.neckCurveX,t),
    neckCurveY:lerp(cur.neckCurveY,target.neckCurveY,t),
    frontNearX:lerp(cur.frontNearX,target.frontNearX,t),
    frontNearY:lerp(cur.frontNearY,target.frontNearY,t),
    frontNearPawRot:lerp(cur.frontNearPawRot,target.frontNearPawRot,t),
    frontFarX:lerp(cur.frontFarX,target.frontFarX,t),
    frontFarY:lerp(cur.frontFarY,target.frontFarY,t),
    frontFarPawRot:lerp(cur.frontFarPawRot,target.frontFarPawRot,t),
    hindNearX:lerp(cur.hindNearX,target.hindNearX,t),
    hindNearY:lerp(cur.hindNearY,target.hindNearY,t),
    hindNearPawRot:lerp(cur.hindNearPawRot,target.hindNearPawRot,t),
    hindFarX:lerp(cur.hindFarX,target.hindFarX,t),
    hindFarY:lerp(cur.hindFarY,target.hindFarY,t),
    hindFarPawRot:lerp(cur.hindFarPawRot,target.hindFarPawRot,t),
    sitBlend:lerp(cur.sitBlend,target.sitBlend,t),
    napBlend:lerp(cur.napBlend,target.napBlend,t),
    bristleBlend:lerp(cur.bristleBlend,target.bristleBlend,t),
    bodyScaleX:lerp(cur.bodyScaleX,target.bodyScaleX,t),
    bodyScaleY:lerp(cur.bodyScaleY,target.bodyScaleY,t),
    bodyRot:lerp(cur.bodyRot,target.bodyRot,t)
  };
}

export function createCatAnimState():CatAnimState{
  return {
    initialized:false,
    lastNowMs:0,
    lastFrameX:0,
    lastFacing:-1,
    timeSec:0,
    gaitPhase:0,
    turnSquash:0,
    blinkClock:0,
    nextBlinkAt:3.4,
    blinkOpen:1,
    rig:{
      shX:4.4,shY:-22.5,hipX:-6.2,hipY:-9.8,spineArch:4.8,bellyTuck:-1.4,
      chestR:7.8,hipR:9.2,headX:6.8,headY:-33.4,headRot:0,neckCurveX:5.8,neckCurveY:-28.0,
      frontNearX:8.0,frontNearY:0,frontNearPawRot:0,
      frontFarX:4.2,frontFarY:0,frontFarPawRot:0,
      hindNearX:-1.6,hindNearY:-0.4,hindNearPawRot:0,
      hindFarX:-5.0,hindFarY:-0.4,hindFarPawRot:0,
      sitBlend:1,napBlend:0,bristleBlend:0,bodyScaleX:1,bodyScaleY:1,bodyRot:0
    }
  };
}

/** Advances animation timers, displacement-locked gait phase, blinking, and smooth pose blending. */
export function stepCatAnimState(
  state:CatAnimState,
  frame:PetFrameSnapshot,
  nowMs:number,
  reducedMotion:boolean
):void{
  if(!state.initialized){
    state.initialized=true;
    state.lastNowMs=nowMs;
    state.lastFrameX=frame.x;
    state.lastFacing=frame.facing>=0?1:-1;
    state.rig=computeTargetRigPose(frame,state.gaitPhase,state.timeSec,reducedMotion);
    return;
  }

  const dtSec=clamp((nowMs-state.lastNowMs)/1000,0,0.05);
  state.lastNowMs=nowMs;

  const facingSign=frame.facing>=0?1:-1;
  if(facingSign!==state.lastFacing){
    state.lastFacing=facingSign;
    if(!reducedMotion)state.turnSquash=1;
  }
  state.turnSquash=Math.max(0,state.turnSquash-dtSec*7.5);

  if(!reducedMotion){
    state.timeSec+=dtSec;
    const dx=Math.abs(frame.x-state.lastFrameX);
    if(frame.pose==='walk' || frame.pose==='run'){
      // Advance gait directly with ground travel to avoid foot skating.
      const strideLen=frame.pose==='run'?44:32;
      const distStep=dx>0.05?dx:Math.abs(frame.vx)*dtSec;
      state.gaitPhase=(state.gaitPhase+distStep/strideLen)%1;
    }

    state.blinkClock+=dtSec;
    if(state.blinkClock>=state.nextBlinkAt){
      const dur=0.16;
      const t=(state.blinkClock-state.nextBlinkAt)/dur;
      if(t>=1){
        state.blinkClock=0;
        state.nextBlinkAt=2.8+((Math.sin(state.timeSec*12.7)+1)*1.4);
        state.blinkOpen=1;
      }else{
        state.blinkOpen=Math.max(0.06,1-Math.sin(t*Math.PI)*0.94);
      }
    }else{
      state.blinkOpen=1;
    }
  }else{
    state.blinkOpen=1;
  }
  state.lastFrameX=frame.x;

  const target=computeTargetRigPose(frame,state.gaitPhase,state.timeSec,reducedMotion);
  const blendRate=reducedMotion
    ? 1
    : (frame.pose==='walk' || frame.pose==='run')
      ? 1-Math.exp(-22*dtSec)
      : 1-Math.exp(-12*dtSec);
  state.rig=blendRigPose(state.rig,target,blendRate);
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

function drawPaw(cx:CatCanvas2D,paw:CatPoint,rot:number,scale=1){
  cx.save();
  cx.translate(paw.x,paw.y);
  cx.rotate(rot);
  cx.beginPath();
  cx.ellipse(1.5*scale,-1.15*scale,3.1*scale,1.8*scale,-0.08,0,TAU);
  cx.fill();
  cx.restore();
}

function drawFrontLeg(
  cx:CatCanvas2D,
  shoulder:CatPoint,
  paw:CatPoint,
  pawRot:number,
  fill:string
){
  // Calibrated lengths keep standing/walking front legs graceful without harsh V-kinks.
  const elbow=solveTwoBoneIK(shoulder,paw,9.3,9.1,1);
  cx.save();
  cx.fillStyle=fill;
  drawTaperedSegment(cx,shoulder,elbow,3.5,2.4);
  drawTaperedSegment(cx,elbow,paw,2.4,1.85);
  drawPaw(cx,paw,pawRot,0.98);
  cx.restore();
}

function drawHindLeg(
  cx:CatCanvas2D,
  hip:CatPoint,
  paw:CatPoint,
  pawRot:number,
  sitBlend:number,
  fill:string
){
  cx.save();
  cx.fillStyle=fill;
  if(sitBlend>0.65){
    // Folded seated haunch resting warmly on the ground with tucked paw peeking forward.
    cx.beginPath();
    cx.ellipse(hip.x+0.4,hip.y+2.2,8.8,7.6,-0.16,0,TAU);
    cx.fill();
    drawPaw(cx,paw,pawRot,1.02);
    cx.restore();
    return;
  }

  const hock=solveTwoBoneIK(hip,paw,9.1,9.0,1);
  // Muscular upper thigh curves smoothly forward toward the knee before narrowing at the hock.
  drawTaperedSegment(cx,hip,hock,5.5,2.45,2.2,0.7);
  drawTaperedSegment(cx,hock,paw,2.45,1.85);
  drawPaw(cx,paw,pawRot,1.0);
  cx.restore();
}

function drawTorso(cx:CatCanvas2D,rig:CatRigPose,palette:CatPalette){
  const sx=rig.shX,sy=rig.shY;
  const hx=rig.hipX,hy=rig.hipY;
  const rC=rig.chestR,rH=rig.hipR;
  const midX=(sx+hx)*0.5;
  const midY=(sy+hy)*0.5;

  // Spine-perpendicular normal (points toward the back in both horizontal and vertical/dragged poses).
  const sdx=hx-sx;
  const sdy=hy-sy;
  const slen=Math.max(0.001,Math.hypot(sdx,sdy));
  const ux=sdx/slen;
  const uy=sdy/slen;
  const bnx=-uy;
  const bny=ux;

  const backStartX=sx+bnx*rC*0.82-ux*rC*0.18;
  const backStartY=sy+bny*rC*0.82-uy*rC*0.18;
  const backEndX=hx+bnx*rH*0.88+ux*rH*0.16;
  const backEndY=hy+bny*rH*0.88+uy*rH*0.16;
  const backOffset=Math.max(rC,rH)*0.88+rig.spineArch;
  const backCtrlX=midX+bnx*backOffset;
  const backCtrlY=midY+bny*backOffset;

  const bellyOffset=Math.min(rC,rH)*0.86-rig.bellyTuck;
  const bellyX=midX-bnx*bellyOffset;
  const bellyY=midY-bny*bellyOffset;

  const hipBottomX=hx-bnx*rH*0.92+ux*rH*0.1;
  const hipBottomY=hy-bny*rH*0.92+uy*rH*0.1;
  const chestBottomX=sx-bnx*rC*0.86-ux*rC*0.24;
  const chestBottomY=sy-bny*rC*0.86-uy*rC*0.24;

  // Seamless full feline neck bridging shoulders/chest directly into skull base.
  const neckTopX=rig.headX-0.8;
  const neckTopY=rig.headY+4.2;
  const neckFrontX=sx-ux*rC*0.82-bnx*rC*0.1;
  const neckFrontY=sy-uy*rC*0.82-bny*rC*0.1;

  cx.save();
  cx.fillStyle=palette.ink;

  cx.beginPath();
  cx.moveTo(backStartX,backStartY);
  cx.quadraticCurveTo(backCtrlX,backCtrlY,backEndX,backEndY);
  cx.bezierCurveTo(
    hx+ux*rH*1.12+bnx*rH*0.62,hy+uy*rH*1.12+bny*rH*0.62,
    hx+ux*rH*1.10-bnx*rH*0.72,hy+uy*rH*1.10-bny*rH*0.72,
    hipBottomX,hipBottomY
  );
  cx.quadraticCurveTo(bellyX,bellyY,chestBottomX,chestBottomY);
  cx.bezierCurveTo(
    sx-ux*rC*1.12-bnx*rC*0.56,sy-uy*rC*1.12-bny*rC*0.56,
    sx-ux*rC*1.08+bnx*rC*0.36,sy-uy*rC*1.08+bny*rC*0.36,
    neckFrontX,neckFrontY
  );
  cx.quadraticCurveTo(rig.neckCurveX+4.4,rig.neckCurveY+1.4,neckTopX+5.4,neckTopY+1.4);
  cx.lineTo(neckTopX-5.2,neckTopY-1.2);
  cx.quadraticCurveTo(rig.neckCurveX-4.2,rig.neckCurveY-1.4,backStartX,backStartY);
  cx.closePath();
  cx.fill();

  // Raised fur hackles anchored directly onto the evaluated midpoint apex of the arched spine.
  if(rig.bristleBlend>0.25){
    const apexX=0.25*backStartX+0.5*backCtrlX+0.25*backEndX;
    const apexY=0.25*backStartY+0.5*backCtrlY+0.25*backEndY+0.6;
    const amp=rig.bristleBlend*3.8;
    cx.beginPath();
    cx.moveTo(apexX-6.2,apexY+2.6);
    cx.lineTo(apexX-4.6,apexY-amp*0.85);
    cx.lineTo(apexX-1.8,apexY+0.8);
    cx.lineTo(apexX+0.4,apexY-amp);
    cx.lineTo(apexX+2.8,apexY+0.9);
    cx.lineTo(apexX+5.0,apexY-amp*0.78);
    cx.lineTo(apexX+6.8,apexY+2.6);
    cx.closePath();
    cx.fill();
  }

  // Subtle spine rim sheen for crisp readability against dark and warm paper surfaces.
  cx.strokeStyle=palette.dark?withAlpha(palette.mint,0.34):palette.rimHighlight;
  cx.lineWidth=palette.dark?1.15:0.95;
  cx.lineCap='round';
  cx.beginPath();
  cx.moveTo(backStartX,backStartY);
  cx.quadraticCurveTo(backCtrlX,backCtrlY,backEndX,backEndY);
  cx.stroke();
  cx.restore();
}

/** Draws a smoothly tapered organic cat tail anchored directly to the rig's rump. */
function drawTaperedTail(
  cx:CatCanvas2D,
  frame:PetFrameSnapshot,
  rig:CatRigPose,
  palette:CatPalette,
  timeSec:number,
  reducedMotion:boolean
){
  const rumpX=rig.hipX-rig.hipR*0.66;
  const rumpY=rig.hipY-rig.hipR*0.24+rig.sitBlend*4.2+rig.napBlend*3.8;
  const facing=frame.facing>=0?1:-1;

  // Transform engine Verlet tail nodes into right-facing local cat coordinates and pin node 0 to the rump.
  const pts:CatPoint[]=[];
  if(frame.tailPoints.length>=2){
    const raw0x=(frame.tailPoints[0].x-frame.x)*facing;
    const raw0y=frame.tailPoints[0].y-frame.y;
    const shiftX=rumpX-raw0x;
    const shiftY=rumpY-raw0y;
    for(const p of frame.tailPoints){
      pts.push({
        x:(p.x-frame.x)*facing+shiftX,
        y:(p.y-frame.y)+shiftY
      });
    }
  }else{
    const wag=reducedMotion?0:Math.sin(timeSec*2.6)*3.0;
    pts.push(
      {x:rumpX,y:rumpY},
      {x:rumpX-5.5,y:rumpY-3},
      {x:rumpX-10.5,y:rumpY-9},
      {x:rumpX-11.5+wag*0.4,y:rumpY-16.5},
      {x:rumpX-8.5+wag,y:rumpY-22.5}
    );
  }

  // Subdivide via quadratic midpoint spline for silky smooth curvature.
  const samples:CatPoint[]=[pts[0]];
  for(let i=1;i<pts.length-1;i++){
    const prev=i===1?pts[0]:{x:(pts[i-1].x+pts[i].x)*0.5,y:(pts[i-1].y+pts[i].y)*0.5};
    const ctrl=pts[i];
    const next=i===pts.length-2?pts[i+1]:{x:(pts[i].x+pts[i+1].x)*0.5,y:(pts[i].y+pts[i+1].y)*0.5};
    for(let s=1;s<=3;s++){
      const t=s/3,inv=1-t;
      samples.push({
        x:inv*inv*prev.x+2*inv*t*ctrl.x+t*t*next.x,
        y:inv*inv*prev.y+2*inv*t*ctrl.y+t*t*next.y
      });
    }
  }
  samples.push(pts[pts.length-1]);

  const puff=1+rig.bristleBlend*0.62;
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
    const bristleWave=rig.bristleBlend>0.2?Math.sin(frac*Math.PI*8)*0.65*rig.bristleBlend:0;
    const halfW=(lerp(3.05,1.75,Math.pow(frac,0.85))+bristleWave)*puff;
    leftEdge.push({x:samples[i].x+nx*halfW,y:samples[i].y+ny*halfW});
    rightEdge.push({x:samples[i].x-nx*halfW,y:samples[i].y-ny*halfW});
  }

  cx.save();
  cx.beginPath();
  cx.moveTo(leftEdge[0].x,leftEdge[0].y);
  for(let i=1;i<leftEdge.length;i++)cx.lineTo(leftEdge[i].x,leftEdge[i].y);
  for(let i=rightEdge.length-1;i>=0;i--)cx.lineTo(rightEdge[i].x,rightEdge[i].y);
  cx.closePath();
  if(palette.dark){
    cx.strokeStyle=withAlpha(palette.mint,0.32);
    cx.lineWidth=1.35;
    cx.lineJoin='round';
    cx.stroke();
  }
  cx.fillStyle=palette.ink;
  cx.fill();
  const tip=samples[samples.length-1];
  cx.beginPath();
  cx.arc(tip.x,tip.y,1.75*puff,0,TAU);
  cx.fill();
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
  cx.save();
  cx.translate(rootX,rootY);
  cx.rotate(angle);
  cx.beginPath();
  cx.moveTo(-baseHalf,2.6);
  cx.quadraticCurveTo(-baseHalf*0.92,tipY*0.56,tipX,tipY);
  cx.quadraticCurveTo(baseHalf*0.92,tipY*0.50,baseHalf,2.6);
  cx.closePath();
  cx.fillStyle=near?palette.ink:palette.farInk;
  cx.fill();
  if(palette.dark){
    cx.strokeStyle=withAlpha(palette.mint,near?0.34:0.22);
    cx.lineWidth=0.95;
    cx.lineJoin='round';
    cx.stroke();
  }
  // Subtle triangular feline inner ear cavity.
  cx.beginPath();
  cx.moveTo(-baseHalf*0.5,1.2);
  cx.quadraticCurveTo(-baseHalf*0.42,tipY*0.48,tipX*0.74,tipY*0.7);
  cx.quadraticCurveTo(baseHalf*0.42,tipY*0.44,baseHalf*0.5,1.2);
  cx.closePath();
  cx.fillStyle=palette.innerEar;
  cx.fill();
  cx.restore();
}

/** Draws a pointed feline almond eye shape via upper/lower Bezier arcs. */
function traceAlmondEye(
  cx:CatCanvas2D,
  x:number,
  y:number,
  rx:number,
  ry:number,
  tilt:number
){
  cx.save();
  cx.translate(x,y);
  cx.rotate(tilt);
  cx.beginPath();
  cx.moveTo(-rx,0.1);
  cx.quadraticCurveTo(-rx*0.1,-ry*1.45,rx,-0.1);
  cx.quadraticCurveTo(rx*0.1,ry*1.45,-rx,0.1);
  cx.closePath();
  cx.fill();
  cx.restore();
}

function drawNeckCollar(
  cx:CatCanvas2D,
  rig:CatRigPose,
  palette:CatPalette,
  timeSec:number,
  reducedMotion:boolean
){
  const cxNeck=lerp(rig.shX+1.4,rig.headX-0.4,0.46);
  const cyNeck=lerp(rig.shY-1.4,rig.headY+6.6,0.52);
  const shimmer=reducedMotion?0.7:0.55+0.45*Math.sin(timeSec*2.4);
  const bellSwing=reducedMotion?0:Math.sin(timeSec*3.1)*0.32;
  cx.save();
  cx.translate(cxNeck,cyNeck);
  cx.rotate(rig.headRot*0.45);
  // Subtle aurora halo beneath collar band.
  cx.strokeStyle=withAlpha(palette.mint,0.28*shimmer);
  cx.lineWidth=3.6;
  cx.lineCap='round';
  cx.beginPath();
  cx.moveTo(-5.8,-0.7);
  cx.quadraticCurveTo(1.2,2.8,7.0,-0.2);
  cx.stroke();
  // Main collar band + secondary teal edge sheen.
  cx.strokeStyle=palette.mint;
  cx.lineWidth=2.15;
  cx.beginPath();
  cx.moveTo(-5.8,-0.7);
  cx.quadraticCurveTo(1.2,2.8,7.0,-0.2);
  cx.stroke();
  cx.strokeStyle=withAlpha(palette.paper,0.42*shimmer);
  cx.lineWidth=0.75;
  cx.beginPath();
  cx.moveTo(-3.4,0.1);
  cx.quadraticCurveTo(1.0,2.0,4.8,0.4);
  cx.stroke();
  // Bell pendant with subtle swing & glint.
  cx.fillStyle=palette.accent;
  cx.beginPath();
  cx.arc(3.8+bellSwing,2.55,1.85,0,TAU);
  cx.fill();
  cx.strokeStyle=withAlpha(palette.ink,0.45);
  cx.lineWidth=0.55;
  cx.beginPath();
  cx.moveTo(2.4+bellSwing,3.1);
  cx.quadraticCurveTo(3.8+bellSwing,3.5,5.2+bellSwing,3.0);
  cx.stroke();
  cx.fillStyle=withAlpha(palette.paper,0.85*shimmer);
  cx.beginPath();
  cx.arc(3.3+bellSwing,1.95,0.6,0,TAU);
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

  // Layered order prevents overlap clashes when wearing multiple equipped accessories.
  if(hasGlasses){
    cx.save();
    cx.fillStyle=withAlpha(palette.mint,palette.dark?0.15:0.1);
    cx.beginPath();
    cx.ellipse(0.0,-0.2,3.35,2.45,0.08,0,TAU);
    cx.fill();
    cx.beginPath();
    cx.ellipse(7.2,0.1,2.65,2.25,-0.04,0,TAU);
    cx.fill();
    cx.strokeStyle=palette.mint;
    cx.lineWidth=1.1;
    cx.lineCap='round';
    cx.beginPath();
    cx.ellipse(0.0,-0.2,3.4,2.5,0.08,0,TAU);
    cx.stroke();
    cx.beginPath();
    cx.ellipse(7.2,0.1,2.7,2.3,-0.04,0,TAU);
    cx.stroke();
    cx.beginPath();
    cx.moveTo(3.4,-0.1);
    cx.lineTo(4.5,0.0);
    cx.moveTo(-3.4,-0.4);
    cx.lineTo(-6.6,-1.1);
    cx.stroke();
    cx.restore();
  }

  if(hasNightCap){
    const bob=reducedMotion?0:Math.sin(timeSec*2.1)*0.85;
    const sway=reducedMotion?0:Math.cos(timeSec*1.7)*0.45;
    cx.save();
    cx.beginPath();
    cx.moveTo(-5.8,-6.2);
    cx.quadraticCurveTo(-3.2+sway,-17.2,4.8,-7.0);
    cx.quadraticCurveTo(-0.6,-5.4,-5.8,-6.2);
    cx.closePath();
    cx.fillStyle=withAlpha(palette.accent,0.92);
    cx.fill();
    cx.strokeStyle=palette.mint;
    cx.lineWidth=1.4;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(-5.6,-6.1);
    cx.quadraticCurveTo(-0.4,-5.2,4.6,-6.8);
    cx.stroke();
    cx.beginPath();
    cx.arc(-3.0+sway,-14.3+bob,2.0,0,TAU);
    cx.fillStyle=palette.mint;
    cx.fill();
    cx.beginPath();
    cx.arc(-3.5+sway,-14.8+bob,0.6,0,TAU);
    cx.fillStyle=withAlpha(palette.paper,0.75);
    cx.fill();
    cx.restore();
  }

  if(hasStarPin){
    const pulse=reducedMotion?1:0.92+0.12*Math.sin(timeSec*3.2);
    const pinX=hasNightCap?-6.6:-5.8;
    const pinY=hasNightCap?-5.6:-5.0;
    const r=2.65*pulse;
    cx.save();
    cx.translate(pinX,pinY);
    cx.fillStyle=palette.mint;
    cx.beginPath();
    cx.moveTo(0,-r);
    cx.quadraticCurveTo(0.42,-0.42,r,0);
    cx.quadraticCurveTo(0.42,0.42,0,r);
    cx.quadraticCurveTo(-0.42,0.42,-r,0);
    cx.quadraticCurveTo(-0.42,-0.42,0,-r);
    cx.closePath();
    cx.fill();
    cx.fillStyle=withAlpha(palette.paper,0.85);
    cx.beginPath();
    cx.arc(0,0,0.62,0,TAU);
    cx.fill();
    cx.restore();
  }

  if(hasHalo){
    const hover=reducedMotion?0:Math.sin(timeSec*2.2)*0.75;
    const baseY=hasNightCap?-18.2:-14.8;
    const orbitPhase=reducedMotion?0.4:timeSec*0.95;
    cx.save();
    cx.translate(0.2,baseY+hover);
    cx.rotate(-0.08);
    cx.strokeStyle=withAlpha(palette.mint,0.34);
    cx.lineWidth=2.2;
    cx.beginPath();
    cx.ellipse(0,0,9.8,2.35,0,0,TAU);
    cx.stroke();
    cx.strokeStyle=withAlpha(palette.mint,0.92);
    cx.lineWidth=1.05;
    cx.beginPath();
    cx.ellipse(0,0,9.8,2.35,0,0,TAU);
    cx.stroke();
    for(let i=0;i<3;i++){
      const ang=orbitPhase+(i*TAU)/3;
      const sx=Math.cos(ang)*9.8;
      const sy=Math.sin(ang)*2.35;
      const depth=0.72+0.28*Math.sin(ang);
      cx.fillStyle=i===0?palette.mint:palette.accent;
      cx.beginPath();
      cx.arc(sx,sy,1.25*depth,0,TAU);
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
  reducedMotion:boolean
){
  const earPin=frame.pose==='run'?-0.24:frame.pose==='bristle'?-0.46:frame.pose==='nap'?-0.18:0;
  const earL=clamp(frame.earAngleL+earPin,-0.65,0.45);
  const earR=clamp(frame.earAngleR+earPin,-0.65,0.45);

  cx.save();
  cx.translate(rig.headX,rig.headY);
  cx.rotate(rig.headRot);

  // Broad feline ears seated naturally on the sides of the crown.
  drawEar(cx,5.2,-4.4,0.28-earR*0.65,2.2,-8.6,4.0,palette,false);
  drawEar(cx,-5.6,-4.4,-0.32-earL*0.75,-2.6,-9.4,4.7,palette,true);

  // Wide feline head with gently rounded crown, fluffy cheeks, and soft tapered chin.
  cx.beginPath();
  cx.moveTo(0,-7.6);
  cx.bezierCurveTo(6.8,-7.6,10.8,-3.8,10.6,0.6);
  cx.bezierCurveTo(10.5,4.6,7.8,7.6,3.6,8.0);
  cx.quadraticCurveTo(0.4,8.2,-3.0,7.8);
  cx.bezierCurveTo(-8.4,7.2,-11.4,3.8,-11.0,-0.4);
  cx.bezierCurveTo(-10.6,-4.8,-6.4,-7.6,0,-7.6);
  cx.closePath();
  cx.fillStyle=palette.ink;
  cx.fill();

  // Soft feline cheek fluff tuft on near cheek.
  cx.beginPath();
  cx.moveTo(-9.8,1.0);
  cx.lineTo(-12.2,2.5);
  cx.lineTo(-9.4,4.2);
  cx.closePath();
  cx.fill();

  // Subtle dark-mode crown highlight (top arc only so neck blend remains seamless).
  if(palette.dark){
    cx.strokeStyle=withAlpha(palette.mint,0.34);
    cx.lineWidth=1.05;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(-8.2,-4.6);
    cx.quadraticCurveTo(0,-8.4,8.2,-4.4);
    cx.stroke();
  }

  // Expressive pointed-almond feline eyes in Avalonz mint.
  const isNap=frame.pose==='nap';
  const isHappy=frame.mood==='affectionate' || frame.pose==='celebrate' || frame.pose==='stretch';
  const isGrumpy=frame.pose==='bristle' || frame.mood==='grumpy' || frame.mood==='alert';

  if(isNap){
    cx.strokeStyle=palette.mint;
    cx.lineWidth=1.4;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(-2.8,0.2);
    cx.quadraticCurveTo(0.0,2.5,2.8,0.4);
    cx.moveTo(5.4,0.5);
    cx.quadraticCurveTo(7.2,2.2,9.0,0.5);
    cx.stroke();
  }else if(isHappy){
    cx.strokeStyle=palette.mint;
    cx.lineWidth=1.5;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(-2.8,0.9);
    cx.quadraticCurveTo(0.0,-2.0,2.8,1.0);
    cx.moveTo(5.4,0.9);
    cx.quadraticCurveTo(7.2,-1.5,9.0,1.0);
    cx.stroke();
  }else{
    const px=clamp(frame.eyeOffsetX*frame.facing,-1,1)*1.15;
    const py=clamp(frame.eyeOffsetY,-1,1)*0.75;
    const pupilRx=isGrumpy?0.62:(frame.mood==='playful' || frame.mood==='curious'?1.35:1.0);
    const pupilRy=isGrumpy?1.9:1.78;

    cx.save();
    cx.translate(0,0);
    cx.scale(1,blinkOpen);

    cx.fillStyle=palette.mint;
    traceAlmondEye(cx,0.0,-0.2,3.1,2.05,0.16);
    traceAlmondEye(cx,7.2,0.1,2.45,1.88,-0.12);

    // Vertical feline slit pupils tracking cursor.
    cx.fillStyle=palette.ink;
    cx.beginPath();
    cx.ellipse(0.3+px,-0.2+py,pupilRx,pupilRy,0.1,0,TAU);
    cx.ellipse(7.2+px*0.8,0.1+py*0.8,pupilRx*0.82,pupilRy*0.88,0.04,0,TAU);
    cx.fill();

    // Crisp catchlights.
    if(blinkOpen>0.45){
      cx.fillStyle=palette.paper;
      cx.beginPath();
      cx.arc(-0.7+px*0.45,-0.95+py*0.45,0.68,0,TAU);
      cx.arc(6.5+px*0.4,-0.65+py*0.45,0.54,0,TAU);
      cx.fill();
    }

    // Slanted grumpy/alert brow lids.
    if(isGrumpy){
      cx.fillStyle=palette.ink;
      cx.beginPath();
      cx.moveTo(-3.4,-2.9);
      cx.lineTo(3.4,-0.9);
      cx.lineTo(3.4,-3.1);
      cx.closePath();
      cx.fill();
      cx.beginPath();
      cx.moveTo(4.6,-0.7);
      cx.lineTo(10.0,-2.6);
      cx.lineTo(10.0,-3.1);
      cx.lineTo(4.6,-3.1);
      cx.closePath();
      cx.fill();
    }
    cx.restore();
  }

  // Cute mint triangle nose.
  cx.fillStyle=palette.mint;
  cx.beginPath();
  cx.moveTo(3.6,2.4);
  cx.lineTo(6.0,2.4);
  cx.lineTo(4.8,3.7);
  cx.closePath();
  cx.fill();

  // Subtle cat 'w' smile or joyful open meow.
  if(frame.pose==='celebrate'){
    cx.fillStyle=withAlpha(palette.mint,0.78);
    cx.beginPath();
    cx.ellipse(4.8,5.1,1.2,0.95,0,0,TAU);
    cx.fill();
  }else if(isHappy || frame.mood==='proud' || frame.mood==='playful'){
    cx.strokeStyle=withAlpha(palette.mint,0.62);
    cx.lineWidth=0.95;
    cx.lineCap='round';
    cx.beginPath();
    cx.moveTo(2.8,4.4);
    cx.quadraticCurveTo(3.8,5.5,4.8,4.2);
    cx.quadraticCurveTo(5.7,5.5,6.6,4.4);
    cx.stroke();
  }

  // Graceful cat whiskers fanning from both cheeks.
  const whiskWiggle=reducedMotion?0:Math.sin(timeSec*3.6)*0.32;
  cx.strokeStyle=palette.whisker;
  cx.lineWidth=0.88;
  cx.lineCap='round';
  cx.beginPath();
  cx.moveTo(-2.4,2.4);
  cx.quadraticCurveTo(-7.8,1.4,-13.0,2.0+whiskWiggle);
  cx.moveTo(-2.6,3.6);
  cx.quadraticCurveTo(-8.2,3.6,-13.4,4.6+whiskWiggle*0.7);
  cx.moveTo(-2.2,4.8);
  cx.quadraticCurveTo(-7.0,5.6,-11.4,7.0);
  cx.moveTo(8.6,2.6);
  cx.quadraticCurveTo(12.4,2.0,15.8,2.8-whiskWiggle*0.6);
  cx.moveTo(8.4,3.9);
  cx.quadraticCurveTo(12.0,4.4,15.0,5.6);
  cx.stroke();

  drawHeadAccessories(cx,accessories,palette,timeSec,reducedMotion);
  cx.restore();
}

function drawNapZzz(cx:CatCanvas2D,rig:CatRigPose,palette:CatPalette,timeSec:number){
  cx.save();
  cx.strokeStyle=withAlpha(palette.mint,0.68);
  cx.lineWidth=1.2;
  cx.lineCap='round';
  cx.lineJoin='round';
  for(let i=0;i<2;i++){
    const phase=(timeSec*0.42+i*0.5)%1;
    const alpha=Math.sin(phase*Math.PI)*0.75;
    if(alpha<=0.04)continue;
    const x=rig.headX+6+i*5+Math.sin(phase*TAU)*2.5;
    const y=rig.headY-10-phase*16;
    const sz=2.6+i*1.1;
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
    const x=rig.headX+(i===0?-14:15);
    const y=rig.headY-6-phase*10;
    const r=2.6*(0.7+0.4*Math.sin(phase*Math.PI));
    cx.globalAlpha=alpha;
    cx.fillStyle=i===0?palette.mint:palette.accent;
    cx.beginPath();
    cx.moveTo(x,y-r);
    cx.quadraticCurveTo(x+0.3,y-0.3,x+r,y);
    cx.quadraticCurveTo(x+0.3,y+0.3,x,y+r);
    cx.quadraticCurveTo(x-0.3,y+0.3,x-r,y);
    cx.quadraticCurveTo(x-0.3,y-0.3,x,y-r);
    cx.closePath();
    cx.fill();
  }
  cx.restore();
}

type LanguageEmblemKind='rust'|'typescript'|'javascript'|'python'|'go'|'sql'|'generic';

function resolveLanguageEmblem(raw:string|undefined):LanguageEmblemKind|null{
  if(!raw)return null;
  const norm=raw.trim().toLowerCase();
  if(!norm)return null;
  if(norm==='rust' || norm==='rs')return 'rust';
  if(norm==='typescript' || norm==='ts' || norm==='tsx')return 'typescript';
  if(norm==='javascript' || norm==='js' || norm==='jsx')return 'javascript';
  if(norm==='python' || norm==='py')return 'python';
  if(norm==='go' || norm==='golang')return 'go';
  if(norm==='sql')return 'sql';
  return 'generic';
}

/** Draws a subtle floating aurora micro-emblem reflecting the repository's dominant language. */
function drawLanguageEmblem(
  cx:CatCanvas2D,
  rig:CatRigPose,
  palette:CatPalette,
  languageHint:string|undefined,
  facing:number,
  catAlpha:number,
  timeSec:number,
  reducedMotion:boolean
){
  const kind=resolveLanguageEmblem(languageHint);
  if(!kind)return;
  const bob=reducedMotion?0:Math.sin(timeSec*1.9)*1.15;
  const pulse=reducedMotion?0.68:0.62+0.12*Math.sin(timeSec*2.5);
  const ex=rig.headX+13.2;
  const ey=rig.headY-9.4+bob;
  const primary=kind==='rust'?palette.accent:palette.mint;
  const secondary=kind==='rust'?palette.mint:palette.mintSec;

  cx.save();
  cx.translate(ex,ey);
  // Undo horizontal facing flip so micro-glyph geometry never mirrors.
  cx.scale(facing,1);
  cx.globalAlpha=catAlpha*(palette.dark?0.74:0.64)*pulse;

  // Soft aurora mist halo behind the emblem.
  cx.beginPath();
  cx.arc(0,0,5.2,0,TAU);
  cx.fillStyle=withAlpha(primary,palette.dark?0.22:0.14);
  cx.fill();

  cx.strokeStyle=primary;
  cx.fillStyle=primary;
  cx.lineWidth=1.05;
  cx.lineCap='round';
  cx.lineJoin='round';

  if(kind==='rust'){
    // Minimal 6-tooth micro gear ring + core dot.
    cx.beginPath();
    cx.arc(0,0,2.7,0,TAU);
    cx.stroke();
    for(let i=0;i<6;i++){
      const ang=(i*TAU)/6+(reducedMotion?0:timeSec*0.35);
      cx.beginPath();
      cx.moveTo(Math.cos(ang)*2.7,Math.sin(ang)*2.7);
      cx.lineTo(Math.cos(ang)*4.1,Math.sin(ang)*4.1);
      cx.stroke();
    }
    cx.fillStyle=secondary;
    cx.beginPath();
    cx.arc(0,0,0.95,0,TAU);
    cx.fill();
  }else if(kind==='typescript'){
    // Crisp diamond frame with minimalist 'T' glyph inside.
    cx.beginPath();
    cx.moveTo(0,-4.0);
    cx.lineTo(4.0,0);
    cx.lineTo(0,4.0);
    cx.lineTo(-4.0,0);
    cx.closePath();
    cx.stroke();
    cx.strokeStyle=secondary;
    cx.beginPath();
    cx.moveTo(-1.7,-1.0);
    cx.lineTo(1.7,-1.0);
    cx.moveTo(0,-1.0);
    cx.lineTo(0,1.9);
    cx.stroke();
  }else if(kind==='javascript'){
    // Rounded micro-diamond with twin spark brackets.
    cx.beginPath();
    cx.moveTo(-1.8,-2.4);
    cx.lineTo(-3.6,0);
    cx.lineTo(-1.8,2.4);
    cx.moveTo(1.8,-2.4);
    cx.lineTo(3.6,0);
    cx.lineTo(1.8,2.4);
    cx.stroke();
    cx.fillStyle=palette.accent;
    cx.beginPath();
    cx.arc(0,0,1.1,0,TAU);
    cx.fill();
  }else if(kind==='python'){
    // Twin interlocking aurora arcs evoking Python's dual-coil emblem.
    cx.beginPath();
    cx.arc(-0.9,-0.8,2.3,Math.PI*0.95,Math.PI*2.15);
    cx.stroke();
    cx.strokeStyle=palette.accent;
    cx.beginPath();
    cx.arc(0.9,0.8,2.3,-Math.PI*0.05,Math.PI*1.15);
    cx.stroke();
    cx.fillStyle=palette.paper;
    cx.beginPath();
    cx.arc(-1.1,-1.9,0.55,0,TAU);
    cx.arc(1.1,1.9,0.55,0,TAU);
    cx.fill();
  }else if(kind==='go'){
    // Three staggered speed streaks + leading aurora orb.
    cx.beginPath();
    cx.moveTo(-3.8,-1.6);
    cx.lineTo(-0.8,-1.6);
    cx.moveTo(-4.2,0);
    cx.lineTo(-0.4,0);
    cx.moveTo(-3.4,1.6);
    cx.lineTo(-1.0,1.6);
    cx.stroke();
    cx.fillStyle=secondary;
    cx.beginPath();
    cx.arc(2.1,0,1.8,0,TAU);
    cx.fill();
  }else if(kind==='sql'){
    // Minimal 3-tier stacked cylinder mark.
    cx.beginPath();
    cx.ellipse(0,-2.0,3.1,1.15,0,0,TAU);
    cx.stroke();
    cx.beginPath();
    cx.ellipse(0,0.2,3.1,1.15,0,0.15,Math.PI-0.15);
    cx.stroke();
    cx.beginPath();
    cx.ellipse(0,2.2,3.1,1.15,0,0.15,Math.PI-0.15);
    cx.stroke();
  }else{
    // Subtle aurora code chevrons '<>' for other recognized languages.
    cx.beginPath();
    cx.moveTo(-1.3,-2.3);
    cx.lineTo(-3.4,0);
    cx.lineTo(-1.3,2.3);
    cx.moveTo(1.3,-2.3);
    cx.lineTo(3.4,0);
    cx.lineTo(1.3,2.3);
    cx.stroke();
  }
  cx.restore();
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
  const spriteScale=opts.scale??1.18;
  const facing=frame.facing>=0?1:-1;
  const turnScaleX=1-anim.turnSquash*0.24;

  // Ground contact shadow (fades cleanly while jumping, falling, or dragged).
  if(frame.pose!=='dragged' && frame.pose!=='hop' && frame.pose!=='fall'){
    const shadowHalfW=(rig.sitBlend>0.6?15.5:rig.napBlend>0.6?19.5:21.5)*spriteScale;
    const shadowCenterX=(rig.sitBlend>0.6?0:rig.napBlend>0.6?0.5:-1)*spriteScale;
    cx.save();
    cx.globalAlpha=catAlpha;
    cx.beginPath();
    cx.ellipse(
      anchorX+shadowCenterX*facing,
      anchorY+1.8,
      shadowHalfW,
      3.6*spriteScale,
      0,
      0,
      TAU
    );
    cx.fillStyle=withAlpha(palette.dark?palette.mint:palette.ink,palette.dark?0.15:0.13);
    cx.fill();
    cx.restore();
  }

  cx.save();
  cx.globalAlpha=catAlpha;
  cx.translate(anchorX,anchorY);
  cx.rotate(rig.bodyRot*facing);
  cx.scale(facing*rig.bodyScaleX*turnScaleX*spriteScale,rig.bodyScaleY*spriteScale);

  const shoulder:CatPoint={x:rig.shX,y:rig.shY};
  const hip:CatPoint={x:rig.hipX,y:rig.hipY};
  const farFrontPaw:CatPoint={x:rig.frontFarX,y:rig.frontFarY};
  const nearFrontPaw:CatPoint={x:rig.frontNearX,y:rig.frontNearY};
  const farHindPaw:CatPoint={x:rig.hindFarX,y:rig.hindFarY};
  const nearHindPaw:CatPoint={x:rig.hindNearX,y:rig.hindNearY};

  // 1. Tail behind torso unless curled forward in a nap.
  if(rig.napBlend<0.6){
    drawTaperedTail(cx,frame,rig,palette,anim.timeSec,reducedMotion);
  }

  // 2. Far-side limbs (slightly lifted charcoal tone for clear 4-limb visual separation).
  if(rig.napBlend<0.75){
    drawHindLeg(cx,{x:hip.x+1.4,y:hip.y},farHindPaw,rig.hindFarPawRot,rig.sitBlend,palette.farInk);
    drawFrontLeg(cx,{x:shoulder.x+1.3,y:shoulder.y},farFrontPaw,rig.frontFarPawRot,palette.farInk);
  }

  // 3. Organic spine-driven feline torso + seamless neck.
  drawTorso(cx,rig,palette);

  // 4. Near-side limbs (rich ink foreground silhouette).
  if(rig.napBlend>=0.75){
    cx.save();
    cx.fillStyle=palette.ink;
    drawPaw(cx,nearFrontPaw,0,1.05);
    cx.restore();
  }else{
    drawHindLeg(cx,hip,nearHindPaw,rig.hindNearPawRot,rig.sitBlend,palette.ink);
    drawFrontLeg(cx,shoulder,nearFrontPaw,rig.frontNearPawRot,palette.ink);
  }

  // 5. Collar wraps around neck between torso and head.
  if(accessories.includes('aurora-collar')){
    drawNeckCollar(cx,rig,palette,anim.timeSec,reducedMotion);
  }

  // 6. Articulated head, independent ears, expressive eyes, nose, whiskers, and head accessories.
  drawHead(cx,frame,rig,palette,anim.blinkOpen,accessories,anim.timeSec,reducedMotion);

  // 7. Curled tail wraps cleanly in front of haunch during nap.
  if(rig.napBlend>=0.6){
    drawTaperedTail(cx,frame,rig,palette,anim.timeSec,reducedMotion);
  }

  // 8. Subtle pose accents (nap Zzz / celebration sparkles) & restrained repo language micro-emblem.
  if(frame.pose==='nap' && !reducedMotion){
    drawNapZzz(cx,rig,palette,anim.timeSec);
  }else if(frame.pose==='celebrate' && !reducedMotion){
    drawCelebrateSparkles(cx,rig,palette,anim.timeSec);
  }
  if(opts.languageHint && frame.pose!=='nap' && frame.pose!=='dragged' && frame.pose!=='peek' && catAlpha>0.3){
    drawLanguageEmblem(cx,rig,palette,opts.languageHint,facing,catAlpha,anim.timeSec,reducedMotion);
  }

  cx.restore();
}

export type CatMoodPreset=PetMood;
