import {effect,keymap,platform,Text,View,type InputRef} from 'nsh';
import {Button} from 'nsh/base';
import type {ChatSkill} from '../../shared/skills';
import {AppInput,Glyph,color,focusRingClass,hapticImpact,mobileControlMetrics,pressScale,pressTransition,skillBadgeSurface,space,tooltip,typeClass,typeScale,type InputProps,type TypeMetric} from '../../shared/ui';
import {SkillStarIcon} from './SkillBadge';

export type ParsedLeadingSkills={skills:ChatSkill[];prefix:string;body:string};

export type KeyPressLike={
  key:string;
  shiftKey?:boolean;
  ctrlKey?:boolean;
  altKey?:boolean;
  metaKey?:boolean;
};

function hasKeyModifier(e:KeyPressLike):boolean{
  return Boolean(e.shiftKey || e.ctrlKey || e.altKey || e.metaKey);
}

function formatPredictionPlaceholder(text?:string|null):string{
  if(!text)return '';
  return text.replace(/\s*\n+\s*/g,' ').trim();
}

export function ComposerContextTag(p:{
  kind:'task'|'skill';
  label:string;
  compact?:()=>boolean;
  disabled?:boolean;
  onRemove?:()=>void;
}){
  const isCompact=()=>!!p.compact?.() || !platform.desktop;
  const touch=!platform.desktop;
  const closeSize=()=>touch?mobileControlMetrics.sm.minHeight:isCompact()?20:18;
  const closeSlop=()=>touch?undefined:isCompact()
    ? {top:4,bottom:4,left:2,right:4}
    : {top:3,bottom:3,left:2,right:2};
  const task=()=>p.kind==='task';
  const removeLabel=()=>(task()?'取消追问 ':'移除技能 ')+p.label;
  return <View testID={task()?'composer-task-tag':undefined} class="flex-row items-center rounded-full"
    style={{
      ...skillBadgeSurface({variant:'composer'}),
      maxWidth:'100%',minHeight:isCompact()?28:24,
      paddingLeft:isCompact()?space.md:space.sm,
      paddingRight:p.onRemove?space.xs:space.md,gap:space.xs
    }}>
    <If when={task()} else={<SkillStarIcon size={isCompact()?12:11}/>}>
      <Glyph name="tree" size={isCompact()?14:12} tone="lead" animate={false}/>
    </If>
    <Text class="text-lead-ink" style={{
      minWidth:0,flexShrink:1,...(isCompact()?typeScale.label:typeScale.caption),
      fontWeight:500,numberOfLines:1,textOverflow:task()?'ellipsis-middle':'ellipsis'
    }}>{p.label}</Text>
    <If when={!!p.onRemove}>
      <Button accessibilityLabel={removeLabel()} tooltip={tooltip(removeLabel())} disabled={p.disabled}
        class={'items-center justify-center rounded-full hover:bg-lead-ink/15 active:bg-lead-ink/25 disabled:opacity-45 '+focusRingClass}
        activeStyle={pressScale(true)}
        style={{width:closeSize(),height:closeSize(),flexShrink:0,...pressTransition(true)}}
        hitSlop={closeSlop()}
        onPress={()=>{hapticImpact('light');p.onRemove?.();}}>
        <Glyph name="close" size={isCompact()?11:10} tone="lead"/>
      </Button>
    </If>
  </View>;
}

export function ComposerSkillTags(p:{
  skills:()=>ChatSkill[];
  compact?:()=>boolean;
  onRemove:(name:string)=>void;
}){
  return <If when={p.skills().length>0}>
    <View testID="composer-skill-tags" class="flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
      <Each of={p.skills()} key={s=>s.name}>
        {skill=><ComposerContextTag kind="skill" compact={p.compact} label={skill().name} onRemove={()=>p.onRemove(skill().name)}/>}
      </Each>
    </View>
  </If>;
}

/** Multiline composer input that extracts leading `$skill` tokens into chips while preserving full text offsets. */
export function SkillInput(p:{
  parsed:()=>ParsedLeadingSkills;
  caret:()=>{start:number;end:number};
  composing:()=>boolean;
  height:()=>number;
  mobileMetric?:TypeMetric;
  compact?:()=>boolean;
  /** Whether to render leading `$skill` chips above the input. Defaults to `true`. */
  tags?:boolean;
  /** Vertical inset around the multiline input so measured content height excludes padding. Defaults to `space.xs`. */
  paddingVertical?:number;
  onRemove:(name:string)=>void;
  inputRef:(ref:InputRef)=>void;
  accessibilityLabel:string;
  placeholder:string;
  prediction?:()=>string|null;
  predictionActive?:()=>boolean;
  onAcceptPrediction?:()=>void;
  onDismissPrediction?:()=>void;
  submitBehavior:InputProps['submitBehavior'];
  onFocus:()=>void;
  onBlur:()=>void;
  onCompositionChange:InputProps['onCompositionChange'];
  onPaste:InputProps['onPaste'];
  onKeyPress?:(e:KeyPressLike)=>void;
  onSelectionChange:InputProps['onSelectionChange'];
  onContentSizeChange:InputProps['onContentSizeChange'];
  onSubmit:InputProps['onSubmit'];
  onChange:InputProps['onChange'];
}){
  const padY=()=>p.paddingVertical??space.xs;
  const predictionPlaceholder=()=>!p.parsed().prefix && !p.parsed().body
    ? formatPredictionPlaceholder(p.prediction?.())
    : '';
  const placeholder=()=>predictionPlaceholder() || p.placeholder;
  const canHandlePredictionKey=()=>
    !!predictionPlaceholder()
    && !p.composing()
    && (p.predictionActive?p.predictionActive():true);

  effect(()=>{
    if(!canHandlePredictionKey())return;
    return keymap.bind({
      tab:()=>{if(canHandlePredictionKey())p.onAcceptPrediction?.();},
      right:()=>{if(canHandlePredictionKey())p.onAcceptPrediction?.();},
      escape:()=>{if(canHandlePredictionKey())p.onDismissPrediction?.();}
    },{when:'always'});
  });

  return <View class="gap-1" style={{minWidth:0}}>
    <If when={p.tags!==false}>
      <ComposerSkillTags skills={()=>p.parsed().skills} compact={p.compact} onRemove={p.onRemove}/>
    </If>
    <View style={{minWidth:0,paddingVertical:padY()}}>
      <AppInput variant="plain" multiline autoCorrect={false} submitBehavior={p.submitBehavior}
        ref={p.inputRef}
        accessibilityLabel={p.accessibilityLabel}
        placeholder={placeholder()}
        onFocus={p.onFocus} onBlur={p.onBlur}
        onCompositionChange={p.onCompositionChange}
        onPaste={p.onPaste}
        onKeyPress={e=>{
          if(canHandlePredictionKey() && !hasKeyModifier(e)){
            if(e.key==='Tab' || e.key==='ArrowRight'){
              p.onAcceptPrediction?.();
              return;
            }
            if(e.key==='Escape'){
              p.onDismissPrediction?.();
              return;
            }
          }
          p.onKeyPress?.(e);
          if(e.key!=='Backspace' || p.composing())return;
          const {start,end}=p.caret();
          const {skills,prefix}=p.parsed();
          if(start===end && start<=prefix.length && skills.length)p.onRemove(skills.at(-1)!.name);
        }}
        onSelectionChange={e=>{
          const off=p.parsed().prefix.length;
          p.onSelectionChange?.({start:e.start+off,end:e.end+off});
        }}
        onContentSizeChange={p.onContentSizeChange}
        onSubmit={p.onSubmit}
        class={`bg-transparent text-foreground px-2 ${p.mobileMetric?'':typeClass.body}`}
        style={{
          minWidth:0,height:p.height(),paddingTop:0,paddingBottom:0,
          ...(p.mobileMetric?{...p.mobileMetric,placeholderColor:color.muted}:{})
        }}
        value={p.parsed().body} onChange={e=>p.onChange?.({value:p.parsed().prefix+e.value})}/>
    </View>
  </View>;
}
