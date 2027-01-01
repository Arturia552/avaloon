import {Animated,Canvas,cleanup,computed,createAnimatedValue,effect,Path2D,platform,reduceMotion,type AnimatedNode,type AnimatedValue,type CanvasRenderingContext2D,type CompositeAnimation} from 'nsh';
import {iconDefs,type IconDef,type SymbolName} from './icons.generated';
import {isMotionLifecycleActive} from './Primitives';
import {color,motion,toneColor,type IconTone} from './tokens';
import type {Provider} from '../agents';

export type {SymbolName};

const pathCache=new Map<string,Path2D>();
function getPath(key:string,d:string):Path2D{
  let cached=pathCache.get(key);
  if(!cached){
    cached=new Path2D(d);
    pathCache.set(key,cached);
  }
  return cached;
}

const providerPaths:Record<Provider,string>={
  codex:'M22.2819 9.8211a5.9847 5.9847 0 0 0-.5157-4.9108 6.0462 6.0462 0 0 0-6.5098-2.9A6.0651 6.0651 0 0 0 4.9807 4.1818a5.9847 5.9847 0 0 0-3.9977 2.9 6.0462 6.0462 0 0 0 .7427 7.0966 5.98 5.98 0 0 0 .511 4.9107 6.051 6.051 0 0 0 6.5146 2.9001A5.9847 5.9847 0 0 0 13.2599 24a6.0557 6.0557 0 0 0 5.7718-4.2058 5.9894 5.9894 0 0 0 3.9977-2.9001 6.0557 6.0557 0 0 0-.7475-7.0729zm-9.022 12.6081a4.4755 4.4755 0 0 1-2.8764-1.0408l.1419-.0804 4.7783-2.7582a.7948.7948 0 0 0 .3927-.6813v-6.7369l2.02 1.1686a.071.071 0 0 1 .038.052v5.5826a4.504 4.504 0 0 1-4.4945 4.4944zm-9.6607-4.1254a4.4708 4.4708 0 0 1-.5346-3.0137l.142.0852 4.783 2.7582a.7712.7712 0 0 0 .7806 0l5.8428-3.3685v2.3324a.0804.0804 0 0 1-.0332.0615L9.74 19.9502a4.4992 4.4992 0 0 1-6.1408-1.6464zM2.3408 7.8956a4.485 4.485 0 0 1 2.3655-1.9728V11.6a.7664.7664 0 0 0 .3879.6765l5.8144 3.3543-2.0201 1.1685a.0757.0757 0 0 1-.071 0l-4.8303-2.7865A4.504 4.504 0 0 1 2.3408 7.872zm16.5963 3.8558L13.1038 8.364 15.1192 7.2a.0757.0757 0 0 1 .071 0l4.8303 2.7913a4.4944 4.4944 0 0 1-.6765 8.1042v-5.6772a.79.79 0 0 0-.407-.667zm2.0107-3.0231l-.142-.0852-4.7735-2.7818a.7759.7759 0 0 0-.7854 0L9.409 9.2297V6.8974a.0662.0662 0 0 1 .0284-.0615l4.8303-2.7866a4.4992 4.4992 0 0 1 6.6802 4.66zM8.3065 12.863l-2.02-1.1638a.0804.0804 0 0 1-.038-.0567V6.0742a4.4992 4.4992 0 0 1 7.3757-3.4537l-.142.0805L8.704 5.459a.7948.7948 0 0 0-.3927.6813zm1.0976-2.3654l2.602-1.4998 2.6069 1.4998v2.9994l-2.5974 1.4997-2.6067-1.4997Z',
  antigravity:'M19.94 20.59c1.09.82 2.73.27 1.23-1.23C16.67 15 17.62 3 12.03 3S7.39 15 2.89 19.36c-1.64 1.64.14 2.05 1.23 1.23c4.23-2.86 3.95-7.91 7.91-7.91s3.68 5.05 7.91 7.91'
};

/** Props for ProviderGlyph. */
export interface ProviderGlyphProps{
  /** AI provider identifier. */
  provider:Provider;
  /** Semantic icon tone backed by shared/theme.json. */
  tone?:IconTone;
  /** @deprecated Prefer semantic tone over raw color strings. */
  ink?:string;
  /** Icon width and height in points (default 18). */
  size?:number;
}

/** Renders a provider brand mark on an NSH Canvas. */
export function ProviderGlyph(p:ProviderGlyphProps){
  return <Canvas accessible={false} style={{width:p.size??18,height:p.size??18,pointerEvents:'none',flexShrink:0}} draw={cx=>{
    const size=p.size??18;
    const ink=p.ink??toneColor(p.tone);
    const s=size/24;
    cx.scale(s,s);
    cx.fillStyle=ink;
    cx.fill(getPath(`provider:${p.provider}`,providerPaths[p.provider]));
  }}/>;
}

/** Props for Glyph. */
export interface GlyphProps{
  /** Symbol name from the generated icon set. */
  name:SymbolName;
  /** Semantic icon tone backed by shared/theme.json. */
  tone?:IconTone;
  /** @deprecated Prefer semantic tone over raw color strings. */
  ink?:string;
  /** Icon width and height in points (default 18). */
  size?:number;
  /** Optional stroke width override for stroked icons. */
  strokeWidth?:number;
  hovered?:boolean;
  selected?:boolean;
  navigation?:boolean;
  /** Disable hover/check animation wiring when the caller knows this glyph is static. */
  animate?:boolean;
}

function move(cx:CanvasRenderingContext2D,motion:string,phase:AnimatedNode){
  const pulse=phase.interpolate({inputRange:[0,0.55,1],outputRange:[0,1,0],easing:'easeInOut'});
  const offset=pulse.mul(1.7);
  const negative=offset.mul(-1);
  switch(motion){
    case 'left':case 'back':cx.translate(negative,0);break;
    case 'right':case 'forward':cx.translate(offset,0);break;
    case 'send':case 'lift':cx.translate(0,negative);break;
    case 'down':cx.translate(0,offset);break;
    case 'launch':cx.translate(offset,negative);break;
    case 'contract':case 'separate':cx.translate(negative,offset);break;
    case 'extend':cx.translate(offset,offset);break;
    case 'trace':
      cx.setLineDash([30,30]);
      cx.lineDashOffset=phase.mul(-30).add(30);
      break;
    default:{
      const x=motion==='spark'?19:12,y=motion==='spark'?5:12;
      cx.translate(x,y);
      if(motion==='spin')cx.rotate(phase.mul(2*Math.PI));
      else if(motion==='grow')cx.scale(1,pulse.mul(.24).add(1));
      else if(motion==='pop'||motion==='shrink'){
        const scale=pulse.mul(motion==='pop'?.22:-.18).add(1);
        cx.scale(scale,scale);
      }else{
        if(motion==='lid')cx.translate(0,negative);
        const degrees=motion==='lid'?-9:motion==='reverse'?-42:motion==='rotate'?45:90;
        cx.rotate(pulse.mul(degrees*Math.PI/180));
      }
      cx.translate(-x,-y);
    }
  }
}

function isReactiveProp(obj:object,key:string):boolean{
  const desc=Object.getOwnPropertyDescriptor(obj,key);
  return !!desc && typeof desc.get==='function';
}

function canAnimateGlyph(p:GlyphProps):boolean{
  if(p.animate===false)return false;
  if(isReactiveProp(p,'hovered') || !!p.hovered)return true;
  const canBeCheck=isReactiveProp(p,'name') || p.name==='check';
  const canBeSuccess=isReactiveProp(p,'tone') || p.tone==='success';
  return canBeCheck && canBeSuccess;
}

export function Glyph(p:GlyphProps){
  let activeName:(()=>SymbolName|undefined)|undefined;
  let phase:AnimatedValue|undefined;
  const getPhase=()=>phase??=(createAnimatedValue(0));
  if(canAnimateGlyph(p)){
    const current=computed<SymbolName|undefined>(()=>{
      if(!p.hovered && !(p.name==='check' && p.tone==='success'))return undefined;
      if(reduceMotion() || !isMotionLifecycleActive())return undefined;
      return p.name;
    });
    activeName=current;
    let disposed=false;
    cleanup(()=>{disposed=true;});
    effect(()=>{
      const name=current();
      if(!name)return;
      const value=getPhase();
      const kind=iconDefs[name].motion;
      const duration=kind==='spin'?motion.locate:kind==='trace'?motion.slow:motion.base;
      let active=true;
      let animation:CompositeAnimation|null=null;
      queueMicrotask(()=>{
        if(!active || disposed)return;
        value.set(0);
        animation=Animated.timing(value,{toValue:1,duration,easing:'easeOut'});
        void animation.start();
      });
      return ()=>{
        active=false;
        animation?.stop();
      };
    });
  }
  return <Canvas accessible={false} style={{width:p.size??18,height:p.size??18,pointerEvents:'none',flexShrink:0}} draw={cx=>{
    const def:IconDef=iconDefs[p.name];
    const size=p.size??18;
    const highlighted=!!p.hovered || (!!p.navigation && !!p.selected);
    const accent=highlighted && (!p.tone || p.tone==='default' || p.tone==='muted');
    const ink=p.ink??(accent?color.accent:toneColor(p.tone));
    const currentPhase=activeName?.()?getPhase():undefined;
    cx.scale(size/24,size/24);
    const weight=def.weight??((size<16?2.1:size<=18?1.95:size===20?1.85:1.75)+(platform.desktop?0:.1));
    cx.lineWidth=p.strokeWidth??(p.selected?weight+.45:weight);
    cx.strokeStyle=ink;cx.fillStyle=ink;cx.lineCap='round';cx.lineJoin='round';
    const whole=!def.detail || ['spin','reverse','rotate','send','down'].includes(def.motion);
    if(currentPhase && whole)move(cx,def.motion,currentPhase);
    const drawPart=(key:string,d:string)=>{
      const path=getPath(key,d);
      if(def.fill)cx.fill(path);
      else if(highlighted && d.endsWith('Z')){
        cx.globalAlpha=p.navigation && p.selected ? .23 : .13;
        cx.fill(path);
        cx.globalAlpha=1;
      }
      cx.stroke(path);
    };
    drawPart(p.name,def.d);
    if(def.detail){
      if(currentPhase && !whole)move(cx,def.motion,currentPhase);
      drawPart(p.name+':detail',def.detail);
    }
  }}/>;
}
