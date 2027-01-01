import {Animated,Canvas,cleanup,computed,createAnimatedValue,effect,Path2D,reduceMotion,signal,type AnimatedNode,type CanvasRenderingContext2D,type CompositeAnimation} from 'nsh';
import {brandPaths,iconDefs} from './icons.generated';
import {isMotionActive,isMotionLifecycleActive} from './Primitives';
import {color,motion,statusToneColor,withAlpha,type SemanticTone} from './tokens';

const body=new Path2D(brandPaths.body),tail=new Path2D(brandPaths.tail);
const eyes=new Path2D(brandPaths.eyes),nose=new Path2D(brandPaths.nose),whiskers=new Path2D(brandPaths.whiskers);
const head=brandPaths.head.match(/\d+/g)!.map(Number);
const orb=brandPaths.orb.match(/\d+/g)!.map(Number);
const star=new Path2D(iconDefs.skill.d);
const marks={
  waiting:new Path2D('M0 -5V0L4 2'),
  complete:new Path2D('M-5 0L-1.5 3.5L5 -3.5'),
  error:new Path2D('M0 -5V1M0 5V5.2')
};
const turn=2*Math.PI;
const canMove=()=>!reduceMotion() && isMotionLifecycleActive() && isMotionActive();

function phaseLoop(duration:number,enabled:()=>boolean){
  const phase=createAnimatedValue(0);
  const activeLoop=computed(()=>enabled() && canMove());
  let disposed=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    if(!activeLoop())return;
    let active=true;
    let started=false;
    let loop:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      started=true;
      loop=Animated.loop(Animated.sequence([
        Animated.timing(phase,{toValue:1,duration,easing:'linear',frameRate:30}),
        Animated.timing(phase,{toValue:0,duration:0})
      ]));
      void loop.start();
    });
    return ()=>{
      active=false;
      loop?.stop();
      if(started)queueMicrotask(()=>{if(!disposed)phase.set(0);});
    };
  });
  return phase;
}

function weave(cx:CanvasRenderingContext2D,phase:AnimatedNode,large:boolean,accent=color.accent){
  const mint=large?color.brandMint:accent;
  const mintSecondary=large?color.brandMintSecondary:accent;
  cx.save();
  cx.rotate(phase.mul(Math.PI));
  const count=large?8:3;
  cx.lineWidth=large?.55:1.55;
  for(let i=0;i<count;i++){
    cx.beginPath();
    cx.ellipse(0,0,9.6,large?4+i*.32:4.7,i*Math.PI/count,0,turn);
    cx.strokeStyle=large?(i%2?mint:mintSecondary):withAlpha(accent,i===0?1:.8);
    cx.stroke();
  }
  cx.scale(.38,.38);
  cx.translate(-11.5,-12.5);
  cx.fillStyle=mint;
  cx.fill(star);
  cx.restore();
}

export function AgentWelcome(p:{size:number}){
  const hovered=signal(false);
  const movable=computed(canMove);
  const idle=phaseLoop(5200,()=>true);
  const morph=createAnimatedValue(0),wake=createAnimatedValue(1);
  let morphDirty=false;
  let disposed=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    if(!movable())return;
    let active=true;
    let started=false;
    let animation:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      started=true;
      wake.set(0);
      animation=Animated.timing(wake,{toValue:1,duration:540,easing:'easeOut'});
      void animation.start();
    });
    return ()=>{
      active=false;
      animation?.stop();
      if(started)queueMicrotask(()=>{if(!disposed)wake.set(1);});
    };
  });
  effect(()=>{
    const toValue=hovered()?1:0;
    if(!movable()){
      if(!morphDirty)return;
      let active=true;
      queueMicrotask(()=>{
        if(!active || disposed)return;
        morphDirty=false;
        morph.set(0);
      });
      return ()=>{active=false;};
    }
    if(!morphDirty && toValue===0)return;
    let active=true;
    let animation:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      morphDirty=true;
      animation=Animated.timing(morph,{toValue,duration:420,easing:'easeInOut'});
      void animation.start();
    });
    return ()=>{
      active=false;
      animation?.stop();
    };
  });
  const cat=morph.interpolate({inputRange:[0,.55],outputRange:[1,0]});
  const core=morph.interpolate({inputRange:[.45,1],outputRange:[0,1]});
  const blink=idle.interpolate({inputRange:[0,.47,.49,.51,1],outputRange:[1,1,.04,1,1]}).mul(wake);
  const sway=idle.interpolate({inputRange:[0,.25,.5,.75,1],outputRange:[0,1,0,-1,0],easing:'easeInOut'});
  const points=head.map((v,i)=>morph.mul(orb[i]-v).add(v));
  return <Canvas testID="agent-welcome" accessible={false} class="mb-3 shrink-0"
    onMouseEnter={()=>hovered.set(true)} onMouseLeave={()=>hovered.set(false)}
    style={{width:p.size*2,height:p.size}} draw={cx=>{
      const ink=color.brandInk,mint=color.brandMint;
      const unit=p.size/1254;
      cx.scale(unit,unit);
      cx.translate(1254,627);
      cx.beginPath();
      cx.ellipse(0,0,576,576,0,0,turn);
      cx.fillStyle=color.brandBackdrop;
      cx.fill();
      cx.lineWidth=8;
      for(const side of [-1,1]){
        cx.save();
        cx.scale(side,1);
        for(let i=0;i<4;i++){
          cx.beginPath();
          cx.moveTo(298,124);
          cx.bezierCurveTo(700,360-i*115,866,-405+i*145,1220,-60);
          cx.strokeStyle=withAlpha(color.accent,.26);
          cx.stroke();
        }
        cx.translate(side===1?680:814,side===1?-310:215);
        cx.scale(7,7);
        cx.fillStyle=color.accent;
        cx.fill(star);
        cx.restore();
      }
      cx.save();
      const scale=morph.mul(.46).add(1);
      cx.scale(scale,scale);
      cx.translate(morph.mul(200).sub(610),morph.mul(275).sub(605));
      cx.fillStyle=ink;
      cx.save();
      cx.globalAlpha=cat;
      cx.fill(body);
      cx.translate(690,1080);
      cx.rotate(sway.mul(.067));
      cx.translate(-690,-1080);
      cx.lineCap='round';
      cx.lineWidth=89;
      cx.strokeStyle=ink;
      cx.setLineDash([1100,1100]);
      cx.lineDashOffset=wake.mul(-1100).add(1100);
      cx.stroke(tail);
      cx.restore();
      cx.translate(0,sway.mul(8).mul(cat));
      cx.beginPath();
      cx.moveTo(points[0],points[1]);
      for(let i=2;i<points.length;i+=6){
        cx.bezierCurveTo(points[i],points[i+1],points[i+2],points[i+3],points[i+4],points[i+5]);
      }
      cx.closePath();
      cx.fill();
      cx.globalAlpha=cat;
      cx.fill(whiskers);
      cx.fillStyle=mint;
      cx.fill(nose);
      cx.translate(0,375);
      cx.scale(1,blink);
      cx.translate(0,-375);
      cx.fill(eyes);
      cx.fillStyle=ink;
      cx.beginPath();
      cx.ellipse(426,354,13,35,.23,0,turn);
      cx.ellipse(579,392,9,28,.23,0,turn);
      cx.fill();
      cx.restore();
      cx.globalAlpha=core;
      cx.scale(49,49);
      weave(cx,idle,true);
    }}/>;
}

export type AgentState='thinking'|'dispatch'|'parallel'|'merge'|keyof typeof marks;

export function AgentStatus(p:{state:AgentState;size?:number;active?:boolean;tone?:SemanticTone}){
  const network=()=>p.state==='dispatch'||p.state==='parallel'||p.state==='merge';
  const movable=computed(()=>canMove() && p.active!==false);
  const phase=phaseLoop(2600,()=>p.active!==false && (p.state==='thinking'||network()));
  const arrival=createAnimatedValue(1);
  let disposed=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    const state=p.state;
    if(!movable())return;
    let active=true;
    let started=false;
    let animation:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      started=true;
      arrival.set(0);
      animation=Animated.timing(arrival,{toValue:1,duration:state==='merge'?motion.locate:motion.slow,easing:'easeOut'});
      void animation.start();
    });
    return ()=>{
      active=false;
      animation?.stop();
      if(started)queueMicrotask(()=>{if(!disposed)arrival.set(1);});
    };
  });
  const size=()=>p.size??18;
  return <Canvas testID={'agent-'+p.state} accessible={false} class="shrink-0" style={{width:size()*(network()?2:1),height:size(),pointerEvents:'none'}} draw={cx=>{
    const state=p.state;
    const explicit=p.tone?statusToneColor(p.tone):undefined;
    cx.scale(size()/24,size()/24);
    cx.translate(network()?24:12,12);
    cx.lineCap='round';cx.lineJoin='round';
    if(state==='complete'||state==='waiting'||state==='error'){
      cx.strokeStyle=explicit??(state==='error'?color.error:state==='waiting'?color.waiting:color.success);
      cx.lineWidth=2;
      cx.beginPath();
      cx.arc(0,0,9,0,turn);
      cx.stroke();
      cx.setLineDash([16,16]);
      cx.lineDashOffset=arrival.mul(-16).add(16);
      cx.stroke(marks[state]);
      return;
    }
    const accent=explicit??color.accent;
    if(network()){
      const distance=state==='merge'?arrival.mul(-.55).add(1):arrival.mul(.45).add(.55);
      for(const side of [-1,1]){
        cx.save();
        cx.scale(side,side);
        cx.lineWidth=1.5;
        cx.strokeStyle=accent;
        const x=distance.mul(19);
        cx.beginPath();
        cx.moveTo(3,0);
        cx.bezierCurveTo(11,6,12,-10,x,-6);
        cx.stroke();
        cx.beginPath();
        cx.arc(x,-6,2.8,0,turn);
        cx.fillStyle=accent;
        cx.fill();
        if(state==='parallel'){
          cx.beginPath();
          cx.arc(17,6,2.5,0,turn);
          cx.stroke();
        }
        cx.restore();
      }
      cx.scale(.68,.68);
    }
    weave(cx,phase,false,accent);
  }}/>;
}
