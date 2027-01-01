import {Animated,Canvas,cleanup,computed,createAnimatedValue,effect,linkedSignal,Path2D,reduceMotion,signal,untracked,type AnimatedNode,type CompositeAnimation} from 'nsh';
import {Button} from 'nsh/base';
import {codeFontFamily,color,focusRingClass,isMotionActive,isMotionLifecycleActive,radius,spring,withAlpha} from '../../shared/ui';

const back=new Path2D('M-73 46 L-84 -32 Q-85 -43 -74 -44 L-40 -47 Q-35 -48 -30 -43 L-21 -35 L57 -42 Q67 -43 68 -33 L72 34 L62 47 L-60 58 Q-71 59 -73 46Z');
const spine=new Path2D('M-84 -32 L-73 46 L-66 1 Q-65 -9 -54 -10 L-70 -12 Q-79 -13 -84 -32Z');
const pocket=new Path2D('M-73 46 L-66 1 Q-65 -9 -54 -10 L75 -22 Q86 -23 84 -12 L76 34 Q74 45 63 46 L-60 58 Q-75 59 -73 46Z');
const sheet=new Path2D('M-42 -35 Q-42 -42 -35 -42 H27 L42 -27 V36 Q42 42 36 42 H-36 Q-42 42 -42 36Z');
const corner=new Path2D('M27 -42 V-27 H42Z');
const star=new Path2D('M0 -5 Q0 0 4 0 Q0 0 0 5 Q0 0 -4 0 Q0 0 0 -5Z');
const wing=new Path2D('M-23 -15 L26 0 L-11 1Z');
const keel=new Path2D('M-11 0 L26 0 L-15 8Z');
const branch=new Path2D('M-7 -7 V8 M-7 5 C-7 -3 7 3 7 -6');

function track(value:AnimatedNode,inputRange:number[],outputRange:number[]){
  return value.interpolate({inputRange,outputRange,extrapolate:'clamp'});
}

// Time in ms. The plane crosses the foreground between the two outer turns.
const route=[
  [800,0,-65,-0.15],[980,49,-71,0],[1120,88,-63,0.4],[1250,112,-45,0.95],
  [1380,120,-17,1.55],[1510,113,13,2.05],[1650,88,42,2.55],[1820,43,62,2.9],
  [1990,-12,70,3.12],[2150,-61,66,3.38],[2300,-100,48,3.85],[2430,-118,22,4.45],
  [2550,-118,-2,5.04],[2680,-102,-20,5.8],[2830,-68,-29,6.2],[3150,38,-22,6.38],
  [3300,77,-24,6.05],[3420,99,-36,5.4],[3540,100,-55,4.25],[3650,81,-69,3.5],
  [3800,42,-73,3.1],[3980,0,-65,2.92]
];

const times=route.map(point=>point[0]);
const routeX=route.map(point=>point[1]);
const routeY=route.map(point=>point[2]);

function orbit(time:AnimatedNode,alpha:AnimatedNode){
  const front=track(time,[1300,1310,2420,2430],[0,1,1,0]);
  return {
    x:track(time,times,routeX),y:track(time,times,routeY),
    front:alpha.mul(front),back:alpha.mul(front.mul(-1).add(1))
  };
}

export function RepositoryWelcomeFolder(p:{mobile:boolean;addFeedback:()=>number}){
  const visible=computed(()=>isMotionLifecycleActive() && isMotionActive());
  const idle=createAnimatedValue(0);
  const flight=createAnimatedValue(0);
  const gather=createAnimatedValue(1);
  const pulse=createAnimatedValue(0);
  const reducedTap=signal(0);
  const flying=linkedSignal(()=>{
    void visible();
    void reduceMotion();
    return false;
  });
  let flightRun=0;
  let disposed=false;
  cleanup(()=>{disposed=true;});
  const trip=Animated.timing(flight,{toValue:4800,duration:4800,easing:'linear'});

  effect(()=>{
    if(!visible() || reduceMotion())return;
    let active=true;
    let started=false;
    let loop:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      started=true;
      loop=Animated.loop(Animated.sequence([
        Animated.timing(idle,{toValue:1,duration:4800,easing:'linear',frameRate:30}),
        Animated.timing(idle,{toValue:0,duration:0})
      ]));
      void loop.start();
    });
    return ()=>{
      active=false;
      flightRun++;
      loop?.stop();
      trip.stop();
      if(started){
        queueMicrotask(()=>{
          if(!disposed){idle.set(0);flight.set(0);}
        });
      }
    };
  });

  function launch(){
    if(!visible() || flying())return;
    if(reduceMotion()){
      reducedTap.update(n=>n+1);
      return;
    }
    const run=++flightRun;
    flight.set(0);
    flying.set(true);
    void trip.start(({finished})=>{if(finished && run===flightRun)flying.set(false);});
  }

  type ArrivalState={active:boolean;added:boolean;tapped:boolean;seq:number};
  let previous=untracked(()=>p.addFeedback()),lastTap=0;
  let entered=false;
  const arrivalState=computed<ArrivalState>((prev:ArrivalState|undefined)=>{
    const current=prev??{active:false,added:false,tapped:false,seq:0};
    const count=p.addFeedback(),tap=reducedTap(),added=count!==previous,tapped=tap!==lastTap;
    previous=count;
    lastTap=tap;
    if(!visible())return {active:false,added:false,tapped:false,seq:current.seq};
    const first=!entered;
    entered=true;
    if(reduceMotion()){
      return added || tapped
        ? {active:false,added,tapped,seq:current.seq+1}
        : {active:false,added:false,tapped:false,seq:current.seq};
    }
    if(!first && !added)return current;
    return {active:true,added,tapped:false,seq:current.seq+1};
  });
  const gathering=linkedSignal(()=>arrivalState().active);
  let arrivalDirty=false;
  effect(()=>{
    const state=arrivalState();
    const reduced=reduceMotion();
    if(!visible()){
      if(arrivalDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || disposed)return;
          arrivalDirty=false;
          gather.set(1);
          pulse.set(0);
        });
        return ()=>{active=false;};
      }
      return;
    }
    if(reduced){
      if(!state.added && !state.tapped)return;
      let active=true;
      let started=false;
      let timer:ReturnType<typeof setTimeout>|undefined;
      queueMicrotask(()=>{
        if(!active || disposed)return;
        started=true;
        arrivalDirty=true;
        pulse.set(1);
        timer=setTimeout(()=>{
          timer=undefined;
          if(active && !disposed){arrivalDirty=false;pulse.set(0);}
        },650);
      });
      return ()=>{
        active=false;
        if(timer!==undefined)clearTimeout(timer);
        if(started){
          arrivalDirty=false;
          queueMicrotask(()=>{if(!disposed)pulse.set(0);});
        }
      };
    }
    if(!state.active)return;
    let cancelled=false;
    let started=false;
    let arrival:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(cancelled || disposed)return;
      started=true;
      arrivalDirty=true;
      gather.set(0);
      pulse.set(state.added?1:0);
      arrival=Animated.parallel([
        Animated.timing(gather,{toValue:1,duration:1150,easing:'linear'}),
        Animated.spring(pulse,{toValue:0,...spring.fluid})
      ]);
      void arrival.start(({finished})=>{
        if(finished && !cancelled && !disposed && untracked(arrivalState).seq===state.seq){
          arrivalDirty=false;
          gathering.set(false);
        }
      });
    });
    return ()=>{
      cancelled=true;
      arrival?.stop();
      if(started){
        arrivalDirty=false;
        queueMicrotask(()=>{
          if(!disposed){gather.set(1);pulse.set(0);}
        });
      }
    };
  });

  const lift=idle.interpolate({inputRange:[0,0.5,1],outputRange:[0,-7,0],easing:'easeInOut'});
  const shine=track(idle,[0.18,0.55],[-120,120]);
  const zoom=pulse.mul(0.07).add(1);
  const tint=track(pulse,[0,1],[0,1]);
  const open=track(flight,[0,400,4300,4800],[0,1,1,0]);
  const pocketShift=open.mul(7),pocketHeight=open.mul(-0.14).add(1);
  const fold=track(flight,[360,800,3980,4420],[0,1,1,0]);
  const pageWidth=fold.mul(-0.84).add(1),pageHeight=fold.mul(-0.5).add(1);
  const tip=track(flight,[200,520,4260,4580],[42,0,0,42]);
  const edge=track(tip,[0,21,42],[21,21,42]);
  const tipY=tip.mul(-1),edgeY=edge.mul(-1);
  const pageY=track(flight,[0,180,420,800,3980,4380,4620,4800],[-10,-26,-51,-65,-65,-51,-26,-10]);
  const pageAngle=track(flight,[0,400,800,3980,4400,4800],[-0.1,0,1.42,-1.79,0,-0.1]);
  const planeAlpha=track(flight,[630,790,3990,4150],[0,1,1,0]);
  const pageAlpha=planeAlpha.mul(-1).add(1);
  const flapAlpha=track(tip,[0,18,21],[1,1,0]).mul(pageAlpha);
  const plane=orbit(flight,planeAlpha);
  const angle=track(flight,times,route.map(point=>point[3]));
  const scale=track(flight,[800,1350,1950,2450,3010,3550,3980],[0.86,1,1.23,0.9,0.54,0.72,0.86]);
  const dust=Array.from({length:7},(_,i)=>{
    const time=flight.sub(48*(i+1)),size=0.94-i*0.1;
    return {...orbit(time,track(time,[800,940,3630,3910],[0,size,size,0])),size};
  });
  const fragments=([
    ['</>',-126,-32],['{}',119,18],['=>',-85,-78],['[]',126,-60],['++',-120,35]
  ] as const).map(([text,x,y],i)=>{
    const t=track(gather,[i*0.09,i*0.09+0.64],[0,1]);
    return {
      text,x:track(t,[0,0.5,1],[x,i%2?76:-62,0]),
      y:track(t,[0,0.5,1],[y,-55+i*6,6]),
      alpha:track(t,[0,0.2,0.76,1],[0,1,0.9,0])
    };
  });

  return <Button accessibilityLabel="仓库文件夹" accessibilityHint={reduceMotion()?'高亮文件夹':'播放纸飞机环绕动画'} class={focusRingClass}
    onMouseEnter={()=>{if(!p.mobile)launch();}} onPress={launch}
    style={{width:p.mobile?248:304,maxWidth:'100%',height:p.mobile?176:216,flexShrink:0,borderRadius:radius.bubble}}>
    <Canvas accessible={false} style={{width:'100%',height:'100%',pointerEvents:'none'}} draw={(cx,size)=>{
      const inFlight=flying();
      const inGather=gathering();
      const unit=Math.min(size.width/304,size.height/216);
      const violet=color.prismPrimary,blue=color.prismSecondary,jade=color.prismTertiary;
      const light=color.actionInk;
      cx.translate(size.width/2,size.height/2);
      cx.scale(unit,unit);
      cx.lineCap='round';
      cx.lineJoin='round';
      function fill(path:Path2D,paint:string){
        cx.fillStyle=paint;
        cx.fill(path);
      }
      function drawPlane(layer:'front'|'back'){
        for(const mote of dust){
          cx.save();
          cx.translate(mote.x,mote.y);
          cx.scale(mote.size,mote.size);
          cx.globalAlpha=mote[layer];
          fill(star,mote.size>0.6?jade:violet);
          cx.restore();
        }
        cx.save();
        cx.translate(plane.x,plane.y);
        cx.rotate(angle);
        cx.scale(scale,scale);
        cx.globalAlpha=plane[layer];
        cx.strokeStyle=blue;
        cx.lineWidth=1;
        fill(wing,light);
        cx.stroke(wing);
        fill(keel,blue);
        cx.scale(1,-1);
        fill(wing,color.avatarLeadStart);
        cx.stroke(wing);
        cx.restore();
      }

      cx.save();
      cx.translate(0,68);
      cx.scale(1,0.13);
      const shadow=cx.createRadialGradient(0,0,0,0,0,88);
      shadow.addColorStop(0,withAlpha(violet,0.28));
      shadow.addColorStop(1,withAlpha(violet,0));
      cx.fillStyle=shadow;
      cx.fillRect(-88,-88,176,176);
      cx.restore();
      if(inFlight)drawPlane('back');
      cx.save();
      cx.translate(0,lift);
      if(!reduceMotion())cx.scale(zoom,zoom);
      const shell=cx.createLinearGradient(-76,-42,60,51);
      shell.addColorStop(0,withAlpha(violet,0.76));
      shell.addColorStop(1,withAlpha(blue,0.95));
      cx.fillStyle=shell;
      cx.fill(back);
      cx.strokeStyle=color.tintAccentBorderStrong;
      cx.stroke(back);
      fill(spine,withAlpha(color.action,0.35));

      cx.save();
      cx.translate(-9,-3);
      cx.rotate(-0.2);
      fill(sheet,color.avatarTaskStart);
      cx.restore();
      cx.save();
      if(inFlight){
        cx.translate(0,pageY);
        cx.rotate(pageAngle);
        cx.scale(pageWidth,pageHeight);
        // Each corner crosses its diagonal crease halfway through the fold.
        cx.beginPath();
        cx.moveTo(-42,42);
        cx.lineTo(-42,0);
        cx.lineTo(edgeY,edgeY);
        cx.lineTo(0,-42);
        cx.lineTo(edge,edgeY);
        cx.lineTo(42,0);
        cx.lineTo(42,42);
        cx.closePath();
        cx.clip();
        cx.globalAlpha=pageAlpha;
      }else{
        cx.translate(0,-10);
        cx.rotate(-0.1);
      }
      fill(sheet,color.paper);
      cx.strokeStyle=color.tintAccentBorderStrong;
      cx.stroke(sheet);
      fill(corner,color.avatarLeadEnd);
      cx.lineWidth=4;
      for(const [x,y,w,ink] of [[-29,-29,15,violet],[-7,-29,22,blue],[-21,-19,31,jade],[17,-19,9,violet],[-21,-9,19,blue]] as const){
        cx.strokeStyle=ink;
        cx.beginPath();
        cx.moveTo(x,y);
        cx.lineTo(x+w,y);
        cx.stroke();
      }
      if(inFlight){
        cx.globalAlpha=flapAlpha;
        for(const side of [-1,1]){
          cx.beginPath();
          cx.moveTo(0,-42);
          cx.lineTo(side*42,0);
          cx.lineTo(side<0?tipY:tip,tipY);
          cx.closePath();
          cx.fillStyle=side<0?color.avatarLeadEnd:color.avatarTaskEnd;
          cx.fill();
        }
      }
      cx.restore();

      if(inGather){
        cx.font='600 14px '+codeFontFamily;
        cx.textAlign='center';
        for(const part of fragments){
          cx.save();
          cx.globalAlpha=part.alpha;
          cx.fillStyle=color.leadInk;
          cx.fillText(part.text,part.x,part.y);
          cx.restore();
        }
      }

      if(inFlight){
        cx.translate(0,pocketShift);
        cx.scale(1,pocketHeight);
      }
      const glass=cx.createLinearGradient(-54,-14,60,60);
      glass.addColorStop(0,withAlpha(violet,0.58));
      glass.addColorStop(0.56,withAlpha(blue,0.8));
      glass.addColorStop(1,withAlpha(jade,0.67));
      cx.fillStyle=glass;
      cx.fill(pocket);
      cx.strokeStyle=withAlpha(light,0.75);
      cx.lineWidth=1.5;
      cx.stroke(pocket);
      cx.save();
      cx.clip(pocket);
      cx.globalAlpha=tint;
      fill(pocket,withAlpha(jade,0.52));
      cx.globalAlpha=1;
      cx.translate(shine,0);
      cx.rotate(0.35);
      const beam=cx.createLinearGradient(-18,0,18,0);
      beam.addColorStop(0,withAlpha(light,0));
      beam.addColorStop(0.55,color.prismHighlight);
      beam.addColorStop(1,withAlpha(light,0));
      cx.fillStyle=beam;
      cx.fillRect(-18,-65,36,165);
      cx.restore();
      cx.translate(5,18);
      cx.rotate(-0.1);
      cx.strokeStyle=light;
      cx.lineWidth=2.6;
      cx.stroke(branch);
      for(const [x,y] of [[-7,-10],[7,-9],[-7,11]]){
        cx.beginPath();
        cx.arc(x,y,3,0,2*Math.PI);
        cx.stroke();
      }
      cx.restore();
      if(inFlight)drawPlane('front');
    }}/>
  </Button>;
}
