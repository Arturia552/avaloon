import {
  Canvas,
  Shader,
  cleanup,
  colorScheme,
  computed,
  createAnimatedValue,
  effect,
  reduceMotion,
  shadersAvailable,
  signal
} from 'nsh';
import type {PetAuraKind} from '../pet';
import {isMotionActive,isMotionLifecycleActive} from './Primitives';
import {color,withAlpha} from './tokens';

const AURA_KIND_CODE:Record<PetAuraKind,number>={
  none:0,
  focus:1,
  celebrate:2,
  storm:3,
  night:4,
  alert:5
};

const PET_AURORA_WGSL=`
struct Uniforms {
  intensity: f32,
  morph: f32,
  kind_id: f32,
  dark_mode: f32,
};

fn shade(uv: vec2f) -> vec4f {
  let p = uv - vec2f(0.5, 0.52);
  let d = length(p);
  var ang = 0.0;
  if (d > 0.0001) {
    ang = atan2(p.y, p.x);
  }
  let t = nsh.time;

  let edge_fade = smoothstep(0.49, 0.19, d);
  let base_alpha = clamp(uniforms.intensity, 0.0, 1.0) * edge_fade;
  if (base_alpha <= 0.002) {
    return vec4f(0.0, 0.0, 0.0, 0.0);
  }

  let mint = vec3f(0.298, 0.914, 0.769);
  let teal = vec3f(0.184, 0.420, 0.439);
  let gold = vec3f(0.925, 0.765, 0.392);
  let amber = vec3f(0.840, 0.482, 0.165);
  let crimson = vec3f(0.761, 0.298, 0.251);
  let storm_ink = mix(vec3f(0.22, 0.24, 0.26), vec3f(0.42, 0.46, 0.50), uniforms.dark_mode);

  let core_r = mix(0.16, 0.24, uniforms.morph);
  let core_u = d / max(core_r, 0.06);
  let core_glow = exp(-(core_u * core_u) * 1.9);
  let ribbon = 0.5 + 0.5 * sin(ang * 3.0 + t * 1.5 - d * 11.5);
  let ribbon2 = 0.5 + 0.5 * cos(ang * 2.0 - t * 1.1 + d * 8.0);
  let ring_u = (d - mix(0.22, 0.29, uniforms.morph)) * 12.0;
  let ring = exp(-(ring_u * ring_u));

  var rgb = mix(teal, mint, clamp(ribbon * 0.65 + uniforms.morph * 0.35, 0.0, 1.0));
  var a = (core_glow * 0.36 + ring * ribbon2 * 0.42) * base_alpha;

  if (uniforms.kind_id >= 1.5 && uniforms.kind_id < 2.5) {
    let wave = fract(t * 0.65 - d * 2.1);
    let ripple_u = (wave - 0.5) * 7.5;
    let ripple = exp(-(ripple_u * ripple_u)) * smoothstep(0.48, 0.12, d);
    let c = max(0.0, cos(ang * 4.0 + t * 0.9));
    let c2 = c * c;
    let c6 = c2 * c2 * c2;
    let star_rays = c6 * exp(-d * 5.2);
    rgb = mix(mint, gold, clamp(ripple * 0.5 + star_rays * 0.7, 0.0, 1.0));
    a = clamp((core_glow * 0.45 + ripple * 0.48 + star_rays * 0.55) * base_alpha, 0.0, 0.85);
  } else if (uniforms.kind_id >= 2.5 && uniforms.kind_id < 3.5) {
    let cloud_p = vec2f(p.x * 1.35, (p.y + 0.19) * 2.6);
    let cloud_d = length(cloud_p);
    let wisp = 0.5 + 0.5 * sin(p.x * 18.0 + t * 2.2) * cos(p.y * 14.0 - t * 1.6);
    let cloud = smoothstep(0.32, 0.06, cloud_d) * (0.65 + 0.35 * wisp);
    let s = max(0.0, sin(t * 9.0 + ang * 5.0));
    let s2 = s * s;
    let s4 = s2 * s2;
    let s8 = s4 * s4;
    let s14 = s8 * s4 * s2;
    let spark = s14 * smoothstep(0.24, 0.04, cloud_d);
    rgb = mix(storm_ink, amber, clamp(spark * 1.4, 0.0, 1.0));
    a = clamp((cloud * 0.52 + spark * 0.6) * base_alpha, 0.0, 0.78);
  } else if (uniforms.kind_id >= 3.5 && uniforms.kind_id < 4.5) {
    let breath = 0.70 + 0.30 * sin(t * 0.65);
    let halo_u = (d - (0.24 + 0.018 * sin(t * 0.65))) * 8.5;
    let halo = exp(-(halo_u * halo_u)) * 0.44 + core_glow * 0.24;
    let crescent = smoothstep(-0.1, 0.75, cos(ang + 1.15 - t * 0.18));
    let moon_veil = mix(vec3f(0.145, 0.275, 0.365), teal, 0.55);
    let star_wave = max(0.0, sin(ang * 5.0 + t * 0.45) * cos(d * 22.0 - t * 0.6));
    let star_glint = star_wave * star_wave * star_wave * smoothstep(0.42, 0.18, d) * 0.32;
    rgb = mix(moon_veil, mint, clamp(crescent * 0.34 + star_glint, 0.0, 0.65));
    a = clamp((halo * (0.72 + 0.28 * crescent) + star_glint) * breath * base_alpha * 0.76, 0.0, 0.52);
  } else if (uniforms.kind_id >= 4.5) {
    let pulse = 0.55 + 0.45 * sin(t * 5.6);
    let alert_u = (d - (0.23 + 0.05 * pulse)) * 13.0;
    let ring_alert = exp(-(alert_u * alert_u));
    rgb = mix(amber, crimson, 0.45 + 0.45 * sin(ang * 2.0 + t * 3.0));
    a = clamp((ring_alert * 0.68 + core_glow * 0.24) * (0.65 + 0.35 * pulse) * base_alpha, 0.0, 0.85);
  } else if (uniforms.kind_id < 0.5) {
    a = clamp(a * (0.48 + uniforms.morph * 0.75), 0.0, 0.65);
  }

  return vec4f(rgb, clamp(a, 0.0, 0.88));
}
`;

export type PetAuroraShaderProps={
  size:number|(()=>number);
  auraKind:()=>PetAuraKind;
  intensity:()=>number;
  morph:()=>number;
  paused?:()=>boolean;
  allowBackground?:boolean;
};

function fallbackAuraColor(kind:PetAuraKind):string{
  switch(kind){
    case 'alert':return color.error;
    case 'storm':return color.waiting;
    case 'celebrate':return color.brandMint;
    case 'night':return color.brandMintSecondary;
    case 'focus':return color.brandMintSecondary;
    default:return color.brandMint;
  }
}

/** GPU WGSL optical aurora halo beneath the pet sprite, gracefully falling back to 2D Canvas. */
export function PetAuroraShader(p:PetAuroraShaderProps){
  const shaderFailed=signal(false);
  const intensityVal=createAnimatedValue(0.14);
  const morphVal=createAnimatedValue(0);
  const kindVal=createAnimatedValue(0);
  const darkVal=createAnimatedValue(0);
  let disposed=false;
  cleanup(()=>{disposed=true;});

  effect(()=>{
    const intensity=Math.max(0,Math.min(1,p.intensity()));
    const morph=Math.max(0,Math.min(1,p.morph()));
    const kind=AURA_KIND_CODE[p.auraKind()]??0;
    const dark=colorScheme()==='dark'?1:0;
    if(disposed)return;
    intensityVal.set(intensity);
    morphVal.set(morph);
    kindVal.set(kind);
    darkVal.set(dark);
  });

  const size=()=>{
    const raw=typeof p.size==='function'?p.size():p.size;
    return Number.isFinite(raw) && raw>0?raw:1;
  };
  const isPaused=computed(()=>
    Boolean(p.paused?.())
    || (!p.allowBackground && !isMotionLifecycleActive())
    || reduceMotion()
    || !isMotionActive()
  );
  const useGpuShader=()=>shadersAvailable() && !shaderFailed() && !reduceMotion();

  return <If when={useGpuShader()} else={
    <Canvas accessible={false}
      style={{position:'absolute',left:0,top:0,width:size(),height:size(),pointerEvents:'none'}}
      draw={cx=>{
        const alpha=Math.max(0,Math.min(1,p.intensity()));
        if(alpha<=0.02)return;
        const s=size();
        const kind=p.auraKind();
        const cxMid=s*0.5;
        const cyMid=s*0.52;
        const baseColor=fallbackAuraColor(kind);
        const radiusOuter=s*(0.32+p.morph()*0.1);
        cx.save();
        cx.beginPath();
        cx.arc(cxMid,cyMid,radiusOuter,0,Math.PI*2);
        cx.fillStyle=withAlpha(baseColor,alpha*(kind==='night'?0.13:0.16));
        cx.fill();
        cx.beginPath();
        cx.arc(cxMid,cyMid,radiusOuter*0.68,0,Math.PI*2);
        cx.strokeStyle=withAlpha(kind==='night'?color.brandMint:baseColor,alpha*(kind==='night'?0.34:0.42));
        cx.lineWidth=kind==='night'?1.25:1.5;
        cx.stroke();
        cx.restore();
      }}/>
  }>
    <Shader accessible={false}
      source={PET_AURORA_WGSL}
      paused={isPaused()}
      renderScale={0.75}
      uniforms={{
        intensity:intensityVal,
        morph:morphVal,
        kind_id:kindVal,
        dark_mode:darkVal
      }}
      onError={()=>{shaderFailed.set(true);}}
      style={{position:'absolute',left:0,top:0,width:size(),height:size(),pointerEvents:'none'}}/>
  </If>;
}
