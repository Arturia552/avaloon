import {
  Canvas,
  Path2D,
  View,
  colorScheme,
  effect,
  lifecycle,
  reduceMotion,
  untracked,
  type CanvasRenderingContext2D
} from 'nsh';
import type {PetFrameSnapshot,PetToySnapshot,PetWorkspaceKind} from '../pet';
import {brandPaths,iconDefs} from './icons.generated';
import {PetAuroraShader} from './PetAuroraShader';
import {
  createCatAnimState,
  drawArticulatedCat,
  stepCatAnimState,
  type CatPalette
} from './petCatRig';
import {isMotionActive} from './Primitives';
import {color,withAlpha} from './tokens';

const eyesPath=new Path2D(brandPaths.eyes);
const nosePath=new Path2D(brandPaths.nose);
const starPath=new Path2D(iconDefs.skill.d);
const headPoints=brandPaths.head.match(/\d+/g)!.map(Number);
const TAU=Math.PI*2;

export const PET_SPRITE_SIZE=152;
export const PET_SPRITE_ANCHOR_X=PET_SPRITE_SIZE*0.5;
export const PET_SPRITE_ANCHOR_Y=108;
const PET_AURORA_SIZE=128;
const PET_AURORA_LEFT=PET_SPRITE_ANCHOR_X-PET_AURORA_SIZE*0.5;
const PET_AURORA_TOP=PET_SPRITE_ANCHOR_Y-PET_AURORA_SIZE*0.75;

function canAnimate(allowBackground=false):boolean{
  return !reduceMotion() && (allowBackground || lifecycle()==='active') && isMotionActive();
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
  allowBackground?:boolean;
};

/** Procedural Warm-Paper Ink-Aurora articulated cat sprite driven by PetSimulationEngine + WGSL aura shader. */
export function PetSprite(p:PetSpriteProps){
  const anim=createCatAnimState();
  let lastResetKey=untracked(()=>p.resetKey?.());
  effect(()=>{
    const paused=Boolean(p.paused?.());
    const key=p.resetKey?.();
    if(paused || key!==lastResetKey){
      lastResetKey=key;
      anim.initialized=false;
    }
  });

  return <View accessible={false}
    style={{width:PET_SPRITE_SIZE,height:PET_SPRITE_SIZE,pointerEvents:'none'}}>
    <View accessible={false}
      style={{
        position:'absolute',
        left:PET_AURORA_LEFT,
        top:PET_AURORA_TOP,
        width:PET_AURORA_SIZE,
        height:PET_AURORA_SIZE,
        pointerEvents:'none'
      }}>
      <PetAuroraShader
        size={PET_AURORA_SIZE}
        auraKind={()=>p.frame().auraKind}
        intensity={()=>p.feedHover?.()?Math.max(0.75,p.frame().auraIntensity):p.frame().auraIntensity}
        morph={()=>p.frame().morph}
        paused={p.paused}/>
    </View>

    <Canvas testID="pet-sprite-canvas" accessible={false}
      style={{position:'absolute',left:0,top:0,width:PET_SPRITE_SIZE,height:PET_SPRITE_SIZE,pointerEvents:'none'}}
      draw={cx=>{
        const frame=p.frame();
        const dark=colorScheme()==='dark';
        const reduced=Boolean(p.paused?.()) || !canAnimate(p.allowBackground);
        stepCatAnimState(anim,frame,performance.now(),reduced);

        const ink=color.brandInk;
        const mint=color.brandMint;
        const mintSec=color.brandMintSecondary;
        const accent=color.accent;
        const morph=Math.max(0,Math.min(1,frame.morph));
        const catAlpha=Math.max(0,Math.min(1,1-morph*1.45));
        const orbAlpha=Math.max(0,Math.min(1,(morph-0.32)/0.68));
        const ax=PET_SPRITE_ANCHOR_X;
        const ay=PET_SPRITE_ANCHOR_Y;
        const hoverFeed=Boolean(p.feedHover?.());

        if(hoverFeed){
          cx.save();
          cx.beginPath();
          cx.arc(ax,ay-22,36,0,TAU);
          cx.strokeStyle=withAlpha(mint,0.82);
          cx.lineWidth=2;
          cx.setLineDash([5,4]);
          cx.stroke();
          cx.restore();
        }

        const nightRim=frame.auraKind==='night';
        const palette:CatPalette={
          ink:dark?'#141b29':'#10141f',
          inkLit:dark?'#253149':'#21293d',
          inkDeep:dark?'#0c101a':'#090c14',
          farInk:dark?'#1b2335':'#1a202e',
          rimHighlight:nightRim
            ? withAlpha(mint,0.34)
            : dark
              ? withAlpha(mint,0.30)
              : withAlpha('#e2ecf7',0.24),
          innerEar:dark?'#25404b':'#253642',
          mint,
          mintSec,
          irisDeep:'#136b5e',
          irisGlow:'#b4ffec',
          accent,
          paper:color.paper,
          whisker:dark?withAlpha(color.ink,0.52):withAlpha('#1b2232',0.46),
          dark
        };

        const rawEquipped=p.accessories?.()??[];
        const equipped:string[]=[];
        for(const item of rawEquipped){
          if(item && !equipped.includes(item))equipped.push(item);
        }

        drawArticulatedCat(cx,{
          frame,
          anim,
          anchorX:ax,
          anchorY:ay,
          scale:1.18,
          palette,
          accessories:equipped,
          languageHint:p.languageHint?.(),
          reducedMotion:reduced,
          catAlpha
        });

        if(orbAlpha>0.02){
          cx.save();
          cx.globalAlpha=orbAlpha;
          cx.translate(ax,ay-26);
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
