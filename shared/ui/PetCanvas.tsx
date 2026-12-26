import {
  Animated,
  Canvas,
  Path2D,
  View,
  cleanup,
  colorScheme,
  createAnimatedValue,
  effect,
  lifecycle,
  reduceMotion,
  type AnimatedNode,
  type CanvasRenderingContext2D,
  type CompositeAnimation
} from 'nsh';
import type {PetFrameSnapshot,PetWorkspaceKind} from '../pet';
import {brandPaths,iconDefs} from './icons.generated';
import {PetAuroraShader} from './PetAuroraShader';
import {isMotionActive} from './Primitives';
import {color,withAlpha} from './tokens';

const bodyPath=new Path2D(brandPaths.body);
const eyesPath=new Path2D(brandPaths.eyes);
const nosePath=new Path2D(brandPaths.nose);
const whiskersPath=new Path2D(brandPaths.whiskers);
const starPath=new Path2D(iconDefs.skill.d);
const headPoints=brandPaths.head.match(/\d+/g)!.map(Number);
const orbPoints=brandPaths.orb.match(/\d+/g)!.map(Number);
const TAU=Math.PI*2;

export const PET_SPRITE_SIZE=116;
export const PET_SPRITE_ANCHOR_X=PET_SPRITE_SIZE*0.5;
export const PET_SPRITE_ANCHOR_Y=PET_SPRITE_SIZE*0.74;

function canAnimate():boolean{
  return !reduceMotion() && lifecycle()==='active' && isMotionActive();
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

function drawVerletTail(
  cx:CanvasRenderingContext2D,
  frame:PetFrameSnapshot,
  anchorX:number,
  anchorY:number,
  ink:string,
  mint:string,
  dark:boolean,
  catAlpha:number
){
  const pts=frame.tailPoints;
  if(pts.length<2 || catAlpha<=0.02)return;
  cx.save();
  cx.globalAlpha=catAlpha;
  cx.lineCap='round';
  cx.lineJoin='round';
  cx.beginPath();
  const lx0=anchorX+(pts[0].x-frame.x);
  const ly0=anchorY+(pts[0].y-frame.y);
  cx.moveTo(lx0,ly0);
  for(let i=1;i<pts.length-1;i++){
    const px=anchorX+(pts[i].x-frame.x);
    const py=anchorY+(pts[i].y-frame.y);
    const nx=anchorX+(pts[i+1].x-frame.x);
    const ny=anchorY+(pts[i+1].y-frame.y);
    cx.quadraticCurveTo(px,py,(px+nx)*0.5,(py+ny)*0.5);
  }
  const last=pts[pts.length-1];
  cx.lineTo(anchorX+(last.x-frame.x),anchorY+(last.y-frame.y));
  if(dark){
    cx.strokeStyle=withAlpha(mint,0.34);
    cx.lineWidth=6.2;
    cx.stroke();
  }
  cx.strokeStyle=ink;
  cx.lineWidth=4.6;
  cx.stroke();
  cx.restore();
}

function drawAccessories(
  cx:CanvasRenderingContext2D,
  accessories:readonly string[],
  mint:string,
  accent:string,
  catAlpha:number
){
  if(!accessories.length || catAlpha<=0.05)return;
  cx.save();
  cx.globalAlpha=catAlpha;
  for(const acc of accessories){
    if(acc==='aurora-collar'){
      cx.beginPath();
      cx.moveTo(312,520);
      cx.quadraticCurveTo(438,566,564,518);
      cx.strokeStyle=mint;
      cx.lineWidth=34;
      cx.lineCap='round';
      cx.stroke();
      cx.beginPath();
      cx.arc(445,556,34,0,TAU);
      cx.fillStyle=accent;
      cx.fill();
    }else if(acc==='star-pin'){
      cx.save();
      cx.translate(566,228);
      cx.scale(6.8,6.8);
      cx.fillStyle=mint;
      cx.fill(starPath);
      cx.restore();
    }else if(acc==='code-glasses'){
      cx.strokeStyle=mint;
      cx.lineWidth=18;
      cx.beginPath();
      cx.ellipse(416,356,74,56,0.16,0,TAU);
      cx.stroke();
      cx.beginPath();
      cx.ellipse(574,394,58,48,0.16,0,TAU);
      cx.stroke();
      cx.beginPath();
      cx.moveTo(486,374);
      cx.lineTo(520,382);
      cx.stroke();
    }else if(acc==='night-cap'){
      cx.beginPath();
      cx.moveTo(298,210);
      cx.quadraticCurveTo(410,36,566,184);
      cx.closePath();
      cx.fillStyle=withAlpha(accent,0.88);
      cx.fill();
      cx.beginPath();
      cx.arc(412,68,36,0,TAU);
      cx.fillStyle=mint;
      cx.fill();
    }else if(acc==='constellation-halo'){
      cx.strokeStyle=mint;
      cx.lineWidth=18;
      cx.beginPath();
      cx.ellipse(438,118,176,42,-0.08,0,TAU);
      cx.stroke();
      cx.fillStyle=accent;
      cx.beginPath();
      cx.arc(282,130,22,0,TAU);
      cx.arc(592,102,22,0,TAU);
      cx.arc(438,76,26,0,TAU);
      cx.fill();
    }
  }
  cx.restore();
}

function drawPawprint(cx:CanvasRenderingContext2D,x:number,y:number,angle:number,alpha:number,ink:string){
  if(alpha<=0.01)return;
  cx.save();
  cx.translate(x,y);
  cx.rotate(angle);
  cx.fillStyle=withAlpha(ink,alpha);
  cx.beginPath();
  cx.ellipse(0,0,3.2,2.4,0,0,TAU);
  cx.fill();
  cx.beginPath();
  cx.arc(4.2,-2.2,1.25,0,TAU);
  cx.arc(5.1,0,1.3,0,TAU);
  cx.arc(4.2,2.2,1.25,0,TAU);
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
      const pawColor=dark?mint:color.ink;
      const zStroke=withAlpha(color.ink,dark?0.72:0.52);

      for(const paw of frame.pawprints){
        drawPawprint(cx,paw.x,paw.y,paw.angle,dark?Math.min(0.65,paw.alpha*1.35):paw.alpha,pawColor);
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
    }}/>;
}

export type PetSpriteProps={
  frame:()=>PetFrameSnapshot;
  accessories?:()=>readonly string[];
  feedHover?:()=>boolean;
  paused?:()=>boolean;
};

/** Procedural Warm-Paper Ink-Aurora cat sprite driven by PetSimulationEngine + WGSL aura shader. */
export function PetSprite(p:PetSpriteProps){
  const breathPhase=createAnimatedValue(0);
  let disposed=false;
  cleanup(()=>{disposed=true;});

  effect(()=>{
    if(p.paused?.() || !canAnimate())return;
    let active=true;
    let loop:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      loop=Animated.loop(Animated.sequence([
        Animated.timing(breathPhase,{toValue:1,duration:4600,easing:'linear',frameRate:30}),
        Animated.timing(breathPhase,{toValue:0,duration:0})
      ]));
      void loop.start();
    });
    return ()=>{
      active=false;
      loop?.stop();
    };
  });

  const blink:AnimatedNode=breathPhase.interpolate({
    inputRange:[0,0.46,0.48,0.50,1],
    outputRange:[1,1,0.06,1,1]
  });
  const sway:AnimatedNode=breathPhase.interpolate({
    inputRange:[0,0.25,0.5,0.75,1],
    outputRange:[0,1,0,-1,0],
    easing:'easeInOut'
  });

  return <View accessible={false}
    style={{width:PET_SPRITE_SIZE,height:PET_SPRITE_SIZE,pointerEvents:'none'}}>
    <PetAuroraShader
      size={PET_SPRITE_SIZE}
      auraKind={()=>p.frame().auraKind}
      intensity={()=>p.feedHover?.()?Math.max(0.75,p.frame().auraIntensity):p.frame().auraIntensity}
      morph={()=>p.frame().morph}
      paused={p.paused}/>

    <Canvas testID="pet-sprite-canvas" accessible={false}
      style={{position:'absolute',left:0,top:0,width:PET_SPRITE_SIZE,height:PET_SPRITE_SIZE,pointerEvents:'none'}}
      draw={cx=>{
        const frame=p.frame();
        const dark=colorScheme()==='dark';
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
          cx.arc(ax,ay-22,34,0,TAU);
          cx.strokeStyle=withAlpha(mint,0.82);
          cx.lineWidth=2;
          cx.setLineDash([5,4]);
          cx.stroke();
          cx.restore();
        }

        if(frame.pose!=='dragged' && frame.pose!=='hop' && frame.pose!=='fall'){
          cx.save();
          cx.beginPath();
          cx.ellipse(ax,ay+2,19*(1-morph*0.3),4.2,0,0,TAU);
          cx.fillStyle=withAlpha(dark?mint:ink,0.14);
          cx.fill();
          cx.restore();
        }

        drawVerletTail(cx,frame,ax,ay,ink,mint,dark,catAlpha);

        let sx=1;
        let sy=1;
        let rot=0;
        let liftY=0;
        const speedAbs=Math.abs(frame.vx);
        if(frame.pose==='walk' || frame.pose==='run'){
          const bob=Math.abs(Math.sin(frame.x*0.18));
          liftY=-bob*(frame.pose==='run'?4.5:2.4);
          rot=frame.facing*(frame.pose==='run'?0.08:0.04);
          sx=1+bob*0.04;
          sy=1-bob*0.03;
        }else if(frame.pose==='hop'){
          sx=0.92;sy=1.1;rot=frame.facing*-0.06;
        }else if(frame.pose==='fall'){
          sx=1.08;sy=0.93;rot=frame.facing*0.05;
        }else if(frame.pose==='nap'){
          sx=1.14;sy=0.72;liftY=7;
        }else if(frame.pose==='stretch'){
          sx=1.22;sy=0.84;liftY=3;
        }else if(frame.pose==='bristle'){
          sx=0.95;sy=1.12;liftY=-2;
        }else if(frame.pose==='celebrate'){
          sx=1.04;sy=1.06;liftY=-4;
        }else if(frame.pose==='dragged'){
          sx=0.92;sy=1.14;rot=Math.max(-0.28,Math.min(0.28,frame.vx*0.0008));
        }else if(frame.pose==='peek'){
          rot=frame.facing*0.16;
        }

        cx.save();
        cx.translate(ax,ay+liftY);
        cx.rotate(rot);
        cx.scale(frame.facing*sx,sy);

        const unit=54/1124;
        cx.save();
        cx.scale(unit,unit);
        cx.translate(-445,-1120);

        if(catAlpha>0.02){
          cx.save();
          cx.globalAlpha=catAlpha;
          cx.fillStyle=ink;
          cx.fill(bodyPath);
          if(dark){
            cx.strokeStyle=withAlpha(mint,0.34);
            cx.lineWidth=22;
            cx.lineJoin='round';
            cx.stroke(bodyPath);
          }
          cx.beginPath();
          cx.arc(448,740,28,0,TAU);
          cx.fillStyle=withAlpha(mint,0.22+frame.auraIntensity*0.32);
          cx.fill();
          cx.restore();
        }

        cx.save();
        cx.translate(0,sway.mul(10).mul(catAlpha));
        cx.translate(430,360);
        cx.rotate((frame.earAngleL+frame.earAngleR)*0.18);
        cx.translate(-430,-360);

        cx.fillStyle=ink;
        cx.beginPath();
        const pts=headPoints.map((v,i)=>v+morph*(orbPoints[i]-v));
        cx.moveTo(pts[0],pts[1]);
        for(let i=2;i<pts.length;i+=6){
          cx.bezierCurveTo(pts[i],pts[i+1],pts[i+2],pts[i+3],pts[i+4],pts[i+5]);
        }
        cx.closePath();
        cx.fill();
        if(dark){
          cx.save();
          cx.strokeStyle=withAlpha(mint,0.38+morph*0.18);
          cx.lineWidth=22;
          cx.lineJoin='round';
          cx.stroke();
          cx.restore();
        }

        if(catAlpha>0.02){
          cx.globalAlpha=catAlpha;
          cx.fillStyle=dark?withAlpha(color.ink,0.48):ink;
          cx.fill(whiskersPath);
          cx.fillStyle=mint;
          cx.fill(nosePath);

          if(frame.pose==='nap'){
            cx.strokeStyle=mint;
            cx.lineWidth=20;
            cx.lineCap='round';
            cx.beginPath();
            cx.moveTo(356,368);
            cx.quadraticCurveTo(408,402,456,374);
            cx.moveTo(542,402);
            cx.quadraticCurveTo(576,426,608,402);
            cx.stroke();
          }else if(frame.mood==='affectionate' || frame.pose==='celebrate'){
            cx.strokeStyle=mint;
            cx.lineWidth=22;
            cx.lineCap='round';
            cx.beginPath();
            cx.moveTo(358,382);
            cx.quadraticCurveTo(410,322,458,386);
            cx.moveTo(542,412);
            cx.quadraticCurveTo(576,364,606,412);
            cx.stroke();
          }else{
            cx.save();
            cx.translate(0,375);
            cx.scale(1,blink);
            cx.translate(0,-375);
            cx.fillStyle=mint;
            cx.fill(eyesPath);
            const px=frame.eyeOffsetX*frame.facing*20;
            const py=frame.eyeOffsetY*16;
            cx.fillStyle=ink;
            cx.beginPath();
            cx.ellipse(426+px,354+py,14,frame.pose==='bristle'?40:34,0.23,0,TAU);
            cx.ellipse(579+px*0.85,392+py*0.85,10,frame.pose==='bristle'?32:27,0.23,0,TAU);
            cx.fill();
            cx.fillStyle=color.paper;
            cx.beginPath();
            cx.arc(416+px*0.6,340+py*0.6,7,0,TAU);
            cx.arc(572+px*0.6,380+py*0.6,5,0,TAU);
            cx.fill();
            cx.restore();
          }

          if(frame.pose==='bristle'){
            cx.strokeStyle=dark?withAlpha(color.ink,0.58):ink;
            cx.lineWidth=22;
            cx.lineCap='round';
            cx.beginPath();
            cx.moveTo(220,540);cx.lineTo(155,485);
            cx.moveTo(255,615);cx.lineTo(185,595);
            cx.moveTo(560,550);cx.lineTo(635,500);
            cx.stroke();
          }

          drawAccessories(cx,p.accessories?.()??[],mint,accent,catAlpha);
        }
        cx.restore();
        cx.restore();

        if(orbAlpha>0.02){
          cx.save();
          cx.globalAlpha=orbAlpha;
          cx.translate(0,-24);
          const spin=(speedAbs*0.002+frame.morph)*1.2+(frame.wisps[0]?.phase??0)*0.3;
          drawAuroraWeave(cx,spin,mint,mintSec);
          cx.restore();
        }
        cx.restore();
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
