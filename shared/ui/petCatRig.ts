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
      shX:3.8,shY:-19.6,hipX:-5.6,hipY:-9.4,spineArch:4.4,bellyTuck:-1.3,
      chestR:7.3,hipR:8.5,headX:6.0,headY:-30.4,headRot:0,neckCurveX:5.0,neckCurveY:-25.2,
      frontNearX:7.2,frontNearY:0,frontNearPawRot:0,
      frontFarX:3.9,frontFarY:0,frontFarPawRot:0,
      hindNearX:-1.2,hindNearY:-0.3,hindNearPawRot:0,
      hindFarX:-4.4,hindFarY:-0.3,hindFarPawRot:0,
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
      const strideLen=frame.pose==='run'?42:30;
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

  const bellyOffset=Math.min(rC,rH)*0.84-rig.bellyTuck;
  const bellyX=midX-bnx*bellyOffset;
  const bellyY=midY-bny*bellyOffset;

  const hipBottomX=hx-bnx*rH*0.90+ux*rH*0.08;
  const hipBottomY=hy-bny*rH*0.90+uy*rH*0.08;
  const chestBottomX=sx-bnx*rC*0.84-ux*rC*0.24;
  const chestBottomY=sy-bny*rC*0.84-uy*rC*0.24;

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
  cx.quadraticCurveTo(backCtrlX,backCtrlY,backEndX,backEndY);
  cx.bezierCurveTo(
    hx+ux*rH*1.12+bnx*rH*0.60,hy+uy*rH*1.12+bny*rH*0.60,
    hx+ux*rH*1.08-bnx*rH*0.72,hy+uy*rH*1.08-bny*rH*0.72,
    hipBottomX,hipBottomY
  );
  cx.quadraticCurveTo(bellyX,bellyY,chestBottomX,chestBottomY);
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
    const apexX=0.25*backStartX+0.5*backCtrlX+0.25*backEndX;
    const apexY=0.25*backStartY+0.5*backCtrlY+0.25*backEndY+0.5;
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
  cx.quadraticCurveTo(backCtrlX-bnx*inset,backCtrlY-bny*inset,backEndX-bnx*inset,backEndY-bny*inset);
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

/** Draws a silky ink-brush tapered cat tail embedded cleanly into the rig's rump. */
function drawTaperedTail(
  cx:CatCanvas2D,
  frame:PetFrameSnapshot,
  rig:CatRigPose,
  palette:CatPalette,
  timeSec:number,
  reducedMotion:boolean
){
  const tones=resolvePaletteTones(palette);
  // Embed tail root slightly inside the rounded rump silhouette so no underside gap can open.
  const rumpX=rig.hipX-rig.hipR*0.36;
  const rumpY=rig.hipY-rig.hipR*0.18+rig.sitBlend*3.8+rig.napBlend*3.6;
  const facing=frame.facing>=0?1:-1;

  const rawPts:CatPoint[]=[];
  if(frame.tailPoints.length>=2){
    const raw0x=(frame.tailPoints[0].x-frame.x)*facing;
    const raw0y=frame.tailPoints[0].y-frame.y;
    const shiftX=rumpX-raw0x;
    const shiftY=rumpY-raw0y;
    for(const p of frame.tailPoints){
      rawPts.push({
        x:(p.x-frame.x)*facing+shiftX,
        y:(p.y-frame.y)+shiftY
      });
    }
  }else{
    const wag=reducedMotion?0:Math.sin(timeSec*2.4)*2.4;
    rawPts.push(
      {x:rumpX,y:rumpY},
      {x:rumpX-5.8,y:rumpY-3.2},
      {x:rumpX-11.2,y:rumpY-9.4},
      {x:rumpX-12.4+wag*0.45,y:rumpY-17.0},
      {x:rumpX-9.6+wag,y:rumpY-23.2}
    );
  }

  const relaxed=relaxTailPoints(rawPts,2);
  const samples=sampleCatmullRom(relaxed,5);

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
  const rimCol=palette.dark?withAlpha(palette.mint,0.30):withAlpha(palette.paper,0.18);
  const rimPts:CatPoint[]=[];
  for(let i=2;i<samples.length-1;i++){
    const insetFrac=palette.dark?1.0:0.62;
    rimPts.push({
      x:lerp(samples[i].x,leftEdge[i].x,insetFrac),
      y:lerp(samples[i].y,leftEdge[i].y,insetFrac)
    });
  }
  if(rimPts.length>=2){
    cx.strokeStyle=makeLinearPaint(
      cx,
      rimPts[0].x,rimPts[0].y,
      rimPts[rimPts.length-1].x,rimPts[rimPts.length-1].y,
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
    cx.moveTo(rimPts[0].x,rimPts[0].y);
    for(let i=1;i<rimPts.length;i++){
      cx.lineTo(rimPts[i].x,rimPts[i].y);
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
  reducedMotion:boolean
){
  const tones=resolvePaletteTones(palette);
  const earPin=frame.pose==='run'?-0.22:frame.pose==='bristle'?-0.44:frame.pose==='nap'?-0.16:0;
  const earL=clamp(frame.earAngleL+earPin,-0.62,0.42);
  const earR=clamp(frame.earAngleR+earPin,-0.62,0.42);

  cx.save();
  cx.translate(rig.headX,rig.headY);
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
    const px=clamp(frame.eyeOffsetX*frame.facing,-1,1)*0.85;
    const py=clamp(frame.eyeOffsetY,-1,1)*0.62;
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
  facing:number,
  spriteScale:number,
  palette:CatPalette,
  catAlpha:number
){
  if(frame.pose==='dragged')return;
  const airborne=frame.pose==='hop' || frame.pose==='fall';
  const airFade=airborne?0.34:1.0;
  const airScale=airborne?0.70:1.0;
  const shadowHalfW=(rig.sitBlend>0.6?14.5:rig.napBlend>0.6?18.5:19.0)*spriteScale*airScale;
  const shadowHalfH=3.4*spriteScale*airScale;
  const shadowCenterX=(rig.sitBlend>0.6?0:rig.napBlend>0.6?0.4:-0.6)*spriteScale;
  const baseColor=palette.dark?palette.mint:(palette.inkDeep??palette.ink);
  const centerAlpha=(palette.dark?0.17:0.16)*airFade;

  // Feathered radial ambient shadow eliminates the flat grey disc look.
  cx.save();
  cx.globalAlpha=catAlpha;
  cx.translate(anchorX+shadowCenterX*facing,anchorY+1.4);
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
      const sx=anchorX+(px+0.8)*facing*spriteScale;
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
  const spriteScale=opts.scale??1.18;
  const facing=frame.facing>=0?1:-1;
  const turnScaleX=1-anim.turnSquash*0.22;

  drawGroundShadow(cx,frame,rig,anchorX,anchorY,facing,spriteScale,palette,catAlpha);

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

  // 2. Far-side limbs with smooth underbelly shadow transition.
  if(rig.napBlend<0.75){
    drawHindLeg(cx,{x:hip.x+1.1,y:hip.y},farHindPaw,rig.hindFarPawRot,rig.sitBlend,palette,true);
    drawFrontLeg(cx,{x:shoulder.x+1.0,y:shoulder.y},farFrontPaw,rig.frontFarPawRot,palette,true);
  }

  // 3. Sculpted velvet spine-driven feline torso + seamless neck.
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

  // 6. Articulated head, independent ears, jewel aurora eyes, nose, whiskers, and head accessories.
  drawHead(cx,frame,rig,palette,anim.blinkOpen,accessories,anim.timeSec,reducedMotion);

  // 7. Curled tail wraps cleanly in front of haunch during nap.
  if(rig.napBlend>=0.6){
    drawTaperedTail(cx,frame,rig,palette,anim.timeSec,reducedMotion);
  }

  // 8. Subtle pose accents (nap Zzz / celebration sparkles).
  if(frame.pose==='nap' && !reducedMotion){
    drawNapZzz(cx,rig,palette,anim.timeSec);
  }else if(frame.pose==='celebrate' && !reducedMotion){
    drawCelebrateSparkles(cx,rig,palette,anim.timeSec);
  }

  cx.restore();
}

export type CatMoodPreset=PetMood;
