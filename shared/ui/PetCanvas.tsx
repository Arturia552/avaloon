import {
  Canvas,
  Path2D,
  View,
  colorScheme,
  computed,
  effect,
  pixelRatio,
  platform,
  reduceMotion,
  untracked,
  type CanvasRenderingContext2D
} from 'nsh';
import type {PetFrameSnapshot,PetToySnapshot,PetWorkspaceKind} from '../pet';
import {brandPaths,iconDefs} from './icons.generated';
import {PetAuroraShader} from './PetAuroraShader';
import {
  createPixelCatRenderer,
  PIXEL_CAT_FPS,
  PIXEL_CAT_FRAMES,
  type PixelCatAction
} from './petPixelCat';
import {isMotionActive,isMotionLifecycleActive} from './Primitives';
import {color,withAlpha} from './tokens';

const eyesPath=new Path2D(brandPaths.eyes);
const nosePath=new Path2D(brandPaths.nose);
const starPath=new Path2D(iconDefs.skill.d);
const headPoints=brandPaths.head.match(/\d+/g)!.map(Number);
const TAU=Math.PI*2;

const MOBILE_TARGET_SCALE=1.05;
const DESKTOP_TARGET_SCALE=1.3;
const SPRITE_SOURCE_SIZE=76;
const SPRITE_SOURCE_ANCHOR_Y=54;
const AURORA_SOURCE_SIZE=64;
const VISUAL_SOURCE_HEIGHT=42;
const SIDE_CLEARANCE_SOURCE=28;

export type PetSpriteMetrics={
  scale:number;
  dpr:number;
  size:number;
  anchorX:number;
  anchorY:number;
  auroraSize:number;
  auroraLeft:number;
  auroraTop:number;
  hitboxW:number;
  hitboxH:number;
  hitboxBottomOffset:number;
  visualHeight:number;
  sideClearance:number;
  bubbleOffsetY:number;
  floatingCardOffsetY:number;
  giftPillOffsetY:number;
  toyStopOffsetY:number;
  miniWhisperOffsetY:number;
};

function sanitizeDpr(raw?:number):number{
  return typeof raw==='number' && Number.isFinite(raw) && raw>0?raw:1;
}

function readPixelRatio():number{
  return typeof pixelRatio==='function'?sanitizeDpr(pixelRatio()):1;
}

export function resolvePetPixelScale(isMobile:boolean,dpr?:number):number{
  const ratio=dpr===undefined?readPixelRatio():sanitizeDpr(dpr);
  const target=isMobile?MOBILE_TARGET_SCALE:DESKTOP_TARGET_SCALE;
  return Math.max(1,Math.round(target*ratio))/ratio;
}

export function getPetSpriteMetrics(opts?:{
  isMobile?:boolean;
  scale?:number;
  dpr?:number;
}):PetSpriteMetrics{
  const isMobile=opts?.isMobile??!platform.desktop;
  const dpr=opts?.dpr===undefined?readPixelRatio():sanitizeDpr(opts.dpr);
  const rawScale=typeof opts?.scale==='number' && Number.isFinite(opts.scale) && opts.scale>0
    ? opts.scale
    : resolvePetPixelScale(isMobile,dpr);
  const scale=Math.max(1,Math.round(rawScale*dpr))/dpr;
  const size=Math.ceil(SPRITE_SOURCE_SIZE*scale);
  const anchorX=size*0.5;
  const anchorY=Math.round(SPRITE_SOURCE_ANCHOR_Y*scale);
  const auroraSize=Math.round(AURORA_SOURCE_SIZE*scale);
  const auroraLeft=anchorX-auroraSize*0.5;
  const auroraTop=anchorY-auroraSize*0.75;
  const hitboxW=Math.max(isMobile?48:44,Math.round(40*scale));
  const hitboxH=Math.max(isMobile?46:44,Math.round(42*scale));
  const hitboxBottomOffset=Math.max(4,Math.round(3*scale));
  const visualHeight=Math.round(VISUAL_SOURCE_HEIGHT*scale);
  const sideClearance=Math.round(SIDE_CLEARANCE_SOURCE*scale);
  return {
    scale,
    dpr,
    size,
    anchorX,
    anchorY,
    auroraSize,
    auroraLeft,
    auroraTop,
    hitboxW,
    hitboxH,
    hitboxBottomOffset,
    visualHeight,
    sideClearance,
    bubbleOffsetY:visualHeight+44,
    floatingCardOffsetY:visualHeight+52,
    giftPillOffsetY:Math.round(34*scale),
    toyStopOffsetY:visualHeight+8,
    miniWhisperOffsetY:visualHeight+12
  };
}

const DEFAULT_METRICS=getPetSpriteMetrics({isMobile:false,scale:1,dpr:1});
export const PET_SPRITE_SIZE=DEFAULT_METRICS.size;
export const PET_SPRITE_ANCHOR_X=DEFAULT_METRICS.anchorX;
export const PET_SPRITE_ANCHOR_Y=DEFAULT_METRICS.anchorY;

function canAnimate(allowBackground=false):boolean{
  return !reduceMotion() && (allowBackground || isMotionLifecycleActive()) && isMotionActive();
}

function wispRingColor(workspace:PetWorkspaceKind,isError:boolean):string{
  if(isError)return color.error;
  switch(workspace){
    case 'readonly':return color.link;
    case 'direct':return color.waiting;
    case 'worktree':return color.brandMint;
  }
}

function drawAuroraWeave(cx:CanvasRenderingContext2D,phase:number,mint:string,mintSec:string){
  cx.save();
  cx.rotate(phase*Math.PI);
  cx.lineWidth=1.15;
  for(let i=0;i<5;i++){
    cx.beginPath();
    cx.ellipse(0,0,15.5,6.2+i*0.55,(i*Math.PI)/5,0,TAU);
    cx.strokeStyle=i%2===0?mint:mintSec;
    cx.stroke();
  }
  cx.scale(0.62,0.62);
  cx.translate(-11.5,-12.5);
  cx.fillStyle=mint;
  cx.fill(starPath);
  cx.restore();
}

function drawPawprint(cx:CanvasRenderingContext2D,x:number,y:number,angle:number,alpha:number,ink:string){
  if(alpha<=0.01)return;
  cx.save();
  cx.translate(x,y);
  cx.rotate(angle);
  cx.fillStyle=withAlpha(ink,alpha);
  // Central cat metacarpal pad + four fanned toe beans.
  cx.beginPath();
  cx.ellipse(-0.4,0,2.6,2.15,0,0,TAU);
  cx.fill();
  cx.beginPath();
  cx.ellipse(2.6,-2.4,1.15,0.85,-0.35,0,TAU);
  cx.ellipse(3.8,-0.85,1.2,0.85,-0.1,0,TAU);
  cx.ellipse(3.8,0.85,1.2,0.85,0.1,0,TAU);
  cx.ellipse(2.6,2.4,1.15,0.85,0.35,0,TAU);
  cx.fill();
  cx.restore();
}

function drawToy(
  cx:CanvasRenderingContext2D,
  toy:PetToySnapshot,
  dark:boolean,
  mint:string,
  mintSec:string,
  accent:string,
  nowSec:number
){
  const fade=Math.max(0,Math.min(1,toy.ttlMs/900));
  if(fade<=0.02)return;

  if(toy.kind==='laser'){
    const speed=Math.hypot(toy.vx,toy.vy);
    const r=Math.max(3.5,toy.radius);
    const pulse=1+0.16*Math.sin(nowSec*10.5);
    cx.save();
    cx.globalAlpha=fade;
    if(speed>18){
      const tailLen=Math.min(34,speed*0.045);
      const tx=toy.x-(toy.vx/speed)*tailLen;
      const ty=toy.y-(toy.vy/speed)*tailLen;
      cx.lineCap='round';
      cx.strokeStyle=withAlpha(mint,0.34);
      cx.lineWidth=3.2;
      cx.beginPath();
      cx.moveTo(tx,ty);
      cx.lineTo(toy.x,toy.y);
      cx.stroke();
      cx.strokeStyle=withAlpha(accent,0.68);
      cx.lineWidth=1.35;
      cx.beginPath();
      cx.moveTo(tx+(toy.x-tx)*0.35,ty+(toy.y-ty)*0.35);
      cx.lineTo(toy.x,toy.y);
      cx.stroke();
    }
    cx.beginPath();
    cx.arc(toy.x,toy.y,r*2.0*pulse,0,TAU);
    cx.fillStyle=withAlpha(mint,dark?0.24:0.18);
    cx.fill();
    cx.beginPath();
    cx.arc(toy.x,toy.y,r*1.2*pulse,0,TAU);
    cx.fillStyle=withAlpha(accent,0.44);
    cx.fill();
    cx.beginPath();
    cx.arc(toy.x,toy.y,r*0.64,0,TAU);
    cx.fillStyle=accent;
    cx.fill();
    cx.beginPath();
    cx.arc(toy.x,toy.y,r*0.28,0,TAU);
    cx.fillStyle=color.paper;
    cx.fill();
    cx.restore();
    return;
  }

  // Star-core yarn orb with rolling aurora weave lines and subtle ground shadow.
  const r=Math.max(7,toy.radius);
  const roll=toy.x/Math.max(4,r)+toy.y*0.015;
  const speed=Math.hypot(toy.vx,toy.vy);
  cx.save();
  cx.globalAlpha=fade;
  cx.beginPath();
  cx.ellipse(toy.x,toy.y+r+2.4,r*0.86,2.4,0,0,TAU);
  cx.fillStyle=withAlpha(dark?mint:color.ink,dark?0.16:0.13);
  cx.fill();

  cx.translate(toy.x,toy.y);
  cx.beginPath();
  cx.arc(0,0,r*1.48,0,TAU);
  cx.fillStyle=withAlpha(mint,dark?0.22:0.16);
  cx.fill();

  // Trailing yarn whisker streaming slightly behind velocity vector.
  const trailAng=speed>25?Math.atan2(-toy.vy,-toy.vx):(roll+2.2);
  const tailX=Math.cos(trailAng)*(r+7.5);
  const tailY=Math.sin(trailAng)*(r+7.5);
  cx.strokeStyle=withAlpha(mintSec,0.78);
  cx.lineWidth=1.35;
  cx.lineCap='round';
  cx.beginPath();
  cx.moveTo(Math.cos(trailAng)*(r-1.5),Math.sin(trailAng)*(r-1.5));
  cx.quadraticCurveTo(
    Math.cos(trailAng+0.35)*(r+4.5),
    Math.sin(trailAng+0.35)*(r+4.5),
    tailX,
    tailY
  );
  cx.stroke();

  // Core yarn sphere with rotating meridian aurora strands.
  cx.beginPath();
  cx.arc(0,0,r,0,TAU);
  cx.fillStyle=dark?'#182332':'#252e3f';
  cx.fill();

  cx.save();
  cx.rotate(roll);
  cx.lineWidth=1.2;
  for(let i=0;i<3;i++){
    cx.beginPath();
    cx.ellipse(0,0,r*0.92,r*(0.34+i*0.18),(i*Math.PI)/3,0,TAU);
    cx.strokeStyle=i%2===0?mint:mintSec;
    cx.stroke();
  }
  cx.restore();

  cx.beginPath();
  cx.arc(0,0,r,0,TAU);
  cx.strokeStyle=withAlpha(mint,0.88);
  cx.lineWidth=1.15;
  cx.stroke();

  cx.beginPath();
  cx.arc(-r*0.24,-r*0.26,2.1,0,TAU);
  cx.fillStyle=withAlpha(color.paper,0.86);
  cx.fill();
  cx.restore();
}

export type PetTrailCanvasProps={
  width:()=>number;
  height:()=>number;
  frame:()=>PetFrameSnapshot;
  paused?:()=>boolean;
};

/** Full-stage non-interactive Canvas rendering fading ink pawprints, Swarm Wisps, and board light packets. */
export function PetTrailCanvas(p:PetTrailCanvasProps){
  return <Canvas testID="pet-trail-canvas" accessible={false}
    style={{
      position:'absolute',
      left:0,
      top:0,
      width:Math.max(1,p.width()),
      height:Math.max(1,p.height()),
      pointerEvents:'none'
    }}
    draw={cx=>{
      if(p.paused?.())return;
      const frame=p.frame();
      const dark=colorScheme()==='dark';
      const mint=color.brandMint;
      const mintSec=color.brandMintSecondary;
      const pawColor=dark?mint:color.ink;
      const zStroke=withAlpha(color.ink,dark?0.72:0.52);
      const nowSec=performance.now()*0.001;

      for(const paw of frame.pawprints){
        drawPawprint(cx,paw.x,paw.y,paw.angle,dark?Math.min(0.55,paw.alpha*1.35):paw.alpha,pawColor);
      }

      for(const pkt of frame.packets){
        if(pkt.alpha<=0.02)continue;
        cx.save();
        cx.beginPath();
        cx.arc(pkt.x,pkt.y,4.6,0,TAU);
        cx.fillStyle=withAlpha(mint,pkt.alpha*0.32);
        cx.fill();
        cx.beginPath();
        cx.arc(pkt.x,pkt.y,2.1,0,TAU);
        cx.fillStyle=withAlpha(mint,pkt.alpha*0.95);
        cx.fill();
        cx.restore();
      }

      for(const wisp of frame.wisps){
        const isError=wisp.state==='error';
        const ring=wispRingColor(wisp.workspace,isError);
        const pulse=0.82+0.18*Math.sin(wisp.phase*2.0);
        cx.save();
        cx.translate(wisp.x,wisp.y);

        cx.beginPath();
        cx.arc(0,0,wisp.sleeping?7.5:9.2*pulse,0,TAU);
        cx.fillStyle=withAlpha(ring,wisp.sleeping?0.14:0.2);
        cx.fill();

        if(wisp.sleeping){
          cx.beginPath();
          cx.arc(0,0,4.8,0.35,TAU-0.35);
          cx.strokeStyle=ring;
          cx.lineWidth=1.8;
          cx.lineCap='round';
          cx.stroke();
          cx.beginPath();
          cx.arc(0,0,2.2,0,TAU);
          cx.fillStyle=withAlpha(ring,0.75);
          cx.fill();
          const drift=(wisp.phase%1)*4.5;
          cx.strokeStyle=zStroke;
          cx.lineWidth=1.1;
          cx.beginPath();
          cx.moveTo(5.5,-5.5-drift);
          cx.lineTo(8.5,-5.5-drift);
          cx.lineTo(5.5,-2.5-drift);
          cx.lineTo(8.5,-2.5-drift);
          cx.stroke();
        }else{
          cx.save();
          cx.rotate(wisp.phase);
          cx.beginPath();
          cx.ellipse(0,0,7.2,3.4,0.4,0,TAU);
          cx.strokeStyle=ring;
          cx.lineWidth=1.45;
          cx.stroke();
          cx.restore();
          cx.beginPath();
          cx.arc(0,0,3.1*pulse,0,TAU);
          cx.fillStyle=ring;
          cx.fill();
          cx.beginPath();
          cx.arc(0,0,1.4,0,TAU);
          cx.fillStyle=color.paper;
          cx.fill();
        }
        cx.restore();
      }

      if(frame.toy){
        drawToy(cx,frame.toy,dark,mint,mintSec,color.accent,nowSec);
      }
    }}/>;
}

export type PetSpriteProps={
  frame:()=>PetFrameSnapshot;
  accessories?:()=>readonly string[];
  languageHint?:()=>string;
  feedHover?:()=>boolean;
  paused?:()=>boolean;
  resetKey?:()=>string|number|null|undefined;
  metrics?:()=>PetSpriteMetrics;
  isMobile?:boolean;
  allowBackground?:boolean;
};

const TURN_FRAMES=PIXEL_CAT_FRAMES.turn/2;
const STILL_FRAME:Record<PixelCatAction,number>={
  idle:0,perch:0,walk:4,run:2,turn:0,jump:16,wash:19,nap:47,celebrate:4,
  stretch:20,bristle:0,dragged:0,peek:12
};

function pixelAction(frame:PetFrameSnapshot,grounded:boolean):PixelCatAction{
  const {pose,mood}=frame;
  if(pose==='orb')return 'idle';
  if(pose==='dragged' || pose==='celebrate')return pose;
  if(!grounded)return 'jump';
  // A pose lock can keep hop active for several frames after touchdown.
  if(pose==='hop' || pose==='fall')return frame.perchedId?'perch':'idle';
  if(pose==='idle' || pose==='perch'){
    if(mood==='grumpy' || mood==='alert')return 'bristle';
    if(mood==='sleepy')return 'nap';
  }
  return pose;
}

function createPixelPlayback(){
  let previous:PetFrameSnapshot|undefined;
  let lastMs=0;
  let action:PixelCatAction='idle';
  let index=0;
  let turn=TURN_FRAMES;
  let launchSpeed=0;
  let pat=0;
  let resting=0;
  let washCooldown=12*PIXEL_CAT_FPS;

  return (frame:PetFrameSnapshot,now:number,reduced:boolean,scale:number)=>{
    const {pose,mood,x,y,vy}=frame;
    const pixelScale=scale>0?scale:1;
    const grounded=frame.grounded??(pose!=='hop' && pose!=='fall' && pose!=='dragged' && pose!=='orb');
    let next=pixelAction(frame,grounded);
    const facing=frame.facing<0?-1:1;
    if(reduced){
      previous=undefined;
      return {action:next,frameIndex:STILL_FRAME[next],facing,useLift:false,shadow:grounded};
    }

    const prev=previous??frame;
    const reset=!previous || Math.hypot(x-prev.x,y-prev.y)>64 || now-lastMs>500;
    const ticks=reset?0:Math.max(0,Math.min(100,now-lastMs))*PIXEL_CAT_FPS/1000;
    const distance=reset?0:Math.abs(x-prev.x);
    previous=frame;
    lastMs=now;
    if(reset){
      action=next;
      index=pat=resting=launchSpeed=0;
      turn=TURN_FRAMES;
      washCooldown=12*PIXEL_CAT_FPS;
    }

    // Keep the support pose through tiny downward corrections at a ledge.
    if(next==='jump' && (action!=='jump' || index>=23) && vy>=0 && vy<=60){
      next=action==='walk' || action==='run' || action==='perch'?action:'idle';
    }

    const atRest=pose==='idle' || pose==='perch';
    const petted=mood==='affectionate' && (prev.mood!==mood || (vy<-60 && prev.vy>=0));
    const proud=mood==='proud' && prev.mood!==mood;
    if(!atRest)pat=0;
    else if(!reset && (petted || proud))pat=PIXEL_CAT_FPS;
    else pat=Math.max(0,pat-ticks);
    const moving=next==='walk' || next==='run';
    const idle=pose!=='orb' && (next==='idle' || next==='perch');
    const canTurn=grounded && (moving || idle || next==='peek');
    // Mirror the first half of the turn clip. Reverse its progress on a quick second turn.
    if(!canTurn || pat>0)turn=TURN_FRAMES;
    else if(!reset && (prev.facing<0)!==(facing<0))turn=TURN_FRAMES-turn;
    else turn=Math.min(TURN_FRAMES,turn+Math.max(ticks,distance*TURN_FRAMES/(16*pixelScale)));

    const calm=idle && atRest && mood==='calm' && !frame.toy && turn===TURN_FRAMES &&
      Math.abs(frame.vx)<3 && distance<0.5;
    resting=calm?resting+ticks:0;
    washCooldown-=ticks;
    const touchdown=!reset && grounded && prev.grounded!==true && (
      frame.landingImpact===undefined
        ? action==='jump' && prev.vy>60
        : frame.landingImpact>(prev.landingImpact??0)+.08
    );
    const recovering=action==='jump' && index>=23;
    let cursor=action===next?index+ticks:0;
    if(next==='jump' || (next==='celebrate' && !grounded)){
      // Vertical velocity drives the pose only. Both windows already follow frame.y.
      if(reset || prev.grounded || action!==next || (vy<0 && prev.vy>=0))launchSpeed=0;
      launchSpeed=Math.max(launchSpeed,-vy);
      const phase=Math.max(-1,Math.min(1,vy/(launchSpeed || 320)));
      cursor=next==='jump'?Math.min(22,Math.round(16+phase*7)):Math.min(14,Math.round(10+phase*5));
    }else if(next==='celebrate'){
      if(!reset && action==='celebrate' && prev.grounded===false)cursor=15;
      cursor=Math.min(cursor,PIXEL_CAT_FRAMES.celebrate-1);
    }else if(next==='nap'){
      // Loop the breathing portion until the engine actually wakes the cat.
      if(cursor>=75)cursor-=32;
    }else if(canTurn && (touchdown || recovering)){
      const landing=touchdown?23:index+ticks*(moving?3:1);
      if(landing<(moving?27:PIXEL_CAT_FRAMES.jump)){
        next='jump';
        cursor=landing;
      }
    }else if(turn<TURN_FRAMES){
      next='turn';
      cursor=turn;
    }else if(moving){
      // The planted foot moves eight source pixels in eight walk or four run frames.
      const phase=action==='walk' || action==='run'?index/PIXEL_CAT_FRAMES[action]:0;
      cursor=phase*PIXEL_CAT_FRAMES[next]+distance/(pixelScale*(next==='run'?2:1));
    }else if(action==='nap' && idle && !pat && index>=17 && index+ticks<PIXEL_CAT_FRAMES.nap){
      next='nap';
      cursor=Math.max(75,index+ticks);
    }else if(calm && action==='wash' && index+ticks<PIXEL_CAT_FRAMES.wash){
      next='wash';
      cursor=index+ticks;
    }else if(resting>=2*PIXEL_CAT_FPS && washCooldown<=0){
      next='wash';
      washCooldown=30*PIXEL_CAT_FPS;
      cursor=0;
    }
    action=next;
    index=cursor%PIXEL_CAT_FRAMES[action];
    const look=action==='idle' || action==='perch';
    const tracking=frame.toy || Math.abs(frame.eyeOffsetX)>.3 || Math.abs(frame.eyeOffsetY)>.3;
    const gain=mood==='curious' || mood==='playful'?1.5:1;
    const gaze=look && (tracking || mood==='focused')
      ? {x:frame.eyeOffsetX*gain,y:frame.eyeOffsetY*gain}:undefined;
    return {
      action,frameIndex:index,facing:action==='turn'?-facing:facing,
      useLift:grounded && action!=='jump',shadow:grounded,gaze,
      patFrame:Math.ceil(pat)
    };
  };
}

export function PetSprite(p:PetSpriteProps){
  const drawCat=createPixelCatRenderer();
  const metrics=computed(()=>p.metrics?p.metrics():getPetSpriteMetrics({isMobile:p.isMobile}));
  let playback=createPixelPlayback();
  let lastResetKey=untracked(()=>p.resetKey?.());
  effect(()=>{
    const paused=Boolean(p.paused?.());
    const key=p.resetKey?.();
    if(paused || key!==lastResetKey){
      lastResetKey=key;
      playback=createPixelPlayback();
    }
  });

  return <View accessible={false}
    style={{width:metrics().size,height:metrics().size,pointerEvents:'none'}}>
    <View accessible={false}
      style={{
        position:'absolute',
        left:metrics().auroraLeft,
        top:metrics().auroraTop,
        width:metrics().auroraSize,
        height:metrics().auroraSize,
        pointerEvents:'none'
      }}>
      <PetAuroraShader
        size={()=>metrics().auroraSize}
        auraKind={()=>p.frame().auraKind}
        intensity={()=>p.feedHover?.()?Math.max(0.75,p.frame().auraIntensity):p.frame().auraIntensity}
        morph={()=>p.frame().morph}
        paused={p.paused}
        allowBackground={p.allowBackground}/>
    </View>

    <Canvas testID="pet-sprite-canvas" accessible={false}
      style={{position:'absolute',left:0,top:0,width:metrics().size,height:metrics().size,pointerEvents:'none'}}
      draw={cx=>{
        const frame=p.frame();
        const m=metrics();
        const dark=colorScheme()==='dark';
        const reduced=Boolean(p.paused?.()) || !canAnimate(p.allowBackground);
        const mint=color.brandMint;
        const mintSec=color.brandMintSecondary;
        const morph=Math.max(0,Math.min(1,frame.morph));
        const catAlpha=Math.max(0,Math.min(1,1-morph*1.45));
        const orbAlpha=Math.max(0,Math.min(1,(morph-0.32)/0.68));
        const ax=m.anchorX;
        const ay=m.anchorY;
        const hoverFeed=Boolean(p.feedHover?.());

        if(hoverFeed){
          cx.save();
          cx.beginPath();
          cx.arc(ax,ay-11*m.scale,18*m.scale,0,TAU);
          cx.strokeStyle=withAlpha(mint,0.82);
          cx.lineWidth=Math.max(1.5,m.scale);
          cx.setLineDash([5,4]);
          cx.stroke();
          cx.restore();
        }

        drawCat(cx,{
          ...playback(frame,performance.now(),reduced,m.scale),
          anchorX:ax,
          anchorY:ay,
          scale:m.scale,
          dpr:m.dpr,
          dark,
          accessories:p.accessories?.(),
          languageHint:p.languageHint?.(),
          alpha:catAlpha
        });

        if(orbAlpha>0.02){
          cx.save();
          cx.globalAlpha=orbAlpha;
          cx.translate(ax,ay-13*m.scale);
          const orbScale=Math.max(0.7,m.scale*0.5);
          cx.scale(orbScale,orbScale);
          const spin=(Math.abs(frame.vx)*0.002+frame.morph)*1.2+(frame.wisps[0]?.phase??0)*0.3;
          drawAuroraWeave(cx,spin,mint,mintSec);
          cx.restore();
        }
      }}/>
  </View>;
}

/** Compact vector cat badge for headers, interaction drawers, and titlebar toggles. */
export function PetMiniAvatar(p:{size?:number;active?:boolean;alert?:boolean}){
  const size=()=>p.size??22;
  return <Canvas accessible={false} class="shrink-0"
    style={{width:size(),height:size(),pointerEvents:'none'}}
    draw={cx=>{
      const s=size();
      const dark=colorScheme()==='dark';
      const unit=(s*0.92)/520;
      cx.save();
      cx.translate(s*0.5,s*0.5);
      cx.scale(unit,unit);
      cx.translate(-424,-312);
      cx.fillStyle=color.brandInk;
      cx.beginPath();
      cx.moveTo(headPoints[0],headPoints[1]);
      for(let i=2;i<headPoints.length;i+=6){
        cx.bezierCurveTo(
          headPoints[i],headPoints[i+1],
          headPoints[i+2],headPoints[i+3],
          headPoints[i+4],headPoints[i+5]
        );
      }
      cx.closePath();
      cx.fill();
      if(dark){
        cx.strokeStyle=withAlpha(color.brandMint,0.45);
        cx.lineWidth=24;
        cx.lineJoin='round';
        cx.stroke();
      }
      cx.fillStyle=p.alert?color.error:p.active===false?color.muted:color.brandMint;
      cx.fill(eyesPath);
      cx.fill(nosePath);
      cx.restore();
    }}/>;
}
