import {Animated,cleanup,colorScheme,createAnimatedValue,effect,keyboardFrame,linkedSignal,reduceMotion,View,type CompositeAnimation,type JSX,type ViewStyle} from 'nsh';
import {color,easeOutCurve,isMobilePlatform,motion,radius,softShadow,withAlpha} from './tokens';

/** Props for PrismComposerShell. */
export interface PrismComposerShellProps{
  active:boolean;
  busy:boolean;
  dragOver:boolean;
  floating?:boolean;
  mobilePill?:boolean;
  style?:ViewStyle;
  children:JSX.Element;
}

/** Subtle border and soft shadow frame around the conversation composer. */
export function PrismComposerShell(p:PrismComposerShellProps){
  const mobile=isMobilePlatform();
  const dark=()=>colorScheme()==='dark';
  const activeBorder=()=>p.dragOver || (p.active && (!mobile || keyboardFrame().height>0));
  const borderColor=()=>p.dragOver
    ? withAlpha(color.focus,dark()?0.58:0.48)
    : activeBorder()
      ? withAlpha(color.accent,dark()?0.34:0.28)
      : p.mobilePill?color.glassBorder:'transparent';
  const shadow=()=>activeBorder()
    ? [{x:0,y:4,blur:16,color:withAlpha(color.shadowSoft,dark()?0.28:0.09)}]
    : p.mobilePill
      ? [{x:0,y:5,blur:17,color:color.shadowSoft},{x:0,y:1,blur:4,color:color.shadowSoft}]
      : p.floating
        ? [{x:0,y:3,blur:14,color:withAlpha(color.shadowSoft,dark()?0.22:0.06)}]
        : softShadow();
  return <View testID="composer-border" style={{
    borderRadius:(p.mobilePill?radius.composerPill:radius.composer)+1,
    borderWidth:1,
    borderColor:borderColor(),
    backgroundColor:'transparent',
    boxShadow:shadow(),
    ...(!reduceMotion()?{transitionProperty:'box-shadow, border-color',transitionDuration:motion.fast,transitionTimingFunction:easeOutCurve}:{}),
    ...p.style
  }}>
    {p.children}
  </View>;
}

/** Props for EvidenceScanBeam. */
export interface EvidenceScanBeamProps{
  /** Non-empty key whose changes trigger a single sweep animation. */
  triggerKey:string;
  /** Visual highlight tone for code-location or delivery-success sweeps. */
  tone?:'locate'|'success';
}

/** One-shot optical scan beam highlighting located evidence or delivery milestones. */
export function EvidenceScanBeam(p:EvidenceScanBeamProps){
  const sweep=createAnimatedValue(-160);
  const alpha=createAnimatedValue(0);
  const staticHit=linkedSignal(()=>Boolean(p.triggerKey && reduceMotion()));
  const isSuccess=()=>p.tone==='success';

  let beamDirty=false;
  let beamSeq=0;
  let disposed=false;
  cleanup(()=>{disposed=true;beamSeq++;});

  effect(()=>{
    const key=p.triggerKey;
    if(!key){
      if(beamDirty){
        const seq=++beamSeq;
        queueMicrotask(()=>{
          if(disposed || seq!==beamSeq)return;
          beamDirty=false;
          alpha.set(0);
        });
      }
      return;
    }
    if(reduceMotion()){
      if(beamDirty){
        const seq=++beamSeq;
        queueMicrotask(()=>{
          if(disposed || seq!==beamSeq)return;
          beamDirty=false;
          alpha.set(0);
        });
      }
      const timer=setTimeout(()=>staticHit.set(false),800);
      return ()=>{clearTimeout(timer);};
    }
    const dur=isSuccess()?420:motion.locate;
    const hold=isSuccess()?140:220;
    const seq=++beamSeq;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(disposed || seq!==beamSeq)return;
      beamDirty=true;
      sweep.set(-160);
      alpha.set(0.95);
      anim=Animated.parallel([
        Animated.timing(sweep,{toValue:720,duration:dur,easing:'easeOut'}),
        Animated.sequence([
          Animated.delay(hold),
          Animated.timing(alpha,{toValue:0,duration:dur-hold,easing:'easeOut'})
        ])
      ]);
      void anim.start();
    });
    return ()=>{
      if(seq===beamSeq)beamSeq++;
      anim?.stop();
    };
  });

  const beamGradient=()=>{
    if(isSuccess()){
      return `linear-gradient(90deg, ${withAlpha(color.success,0)} 0%, ${withAlpha(color.success,0.24)} 45%, ${color.prismHighlightSuccess} 55%, ${withAlpha(color.success,0)} 100%)`;
    }
    return `linear-gradient(90deg, ${withAlpha(color.prismSecondary,0)} 0%, ${withAlpha(color.prismSecondary,0.25)} 44%, ${color.prismHighlight} 55%, ${withAlpha(color.prismSecondary,0)} 100%)`;
  };

  return <If when={reduceMotion()} else={
    <View accessible={false} style={{
      position:'absolute',top:0,bottom:0,left:0,width:160,
      pointerEvents:'none',
      opacity:alpha,
      transform:[{translateX:sweep}],
      backgroundImage:beamGradient()
    }}/>
  }>
    <If when={staticHit()}>
      <View testID="evidence-scan-static-hit" accessible={false} class={isSuccess()?'bg-success/15':'bg-hit'} style={{
        position:'absolute',top:0,bottom:0,left:0,right:0,
        pointerEvents:'none'
      }}/>
    </If>
  </If>;
}
