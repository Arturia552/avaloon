import {platform,reduceMotion,Text,View} from 'nsh';
import {Button} from 'nsh/base';
import type {ChatSkill} from '../../shared/skills';
import {
  Glyph,easeOutCurve,focusRingClass,hapticImpact,mobileTouchSize,motion,pressTransition,
  skillBadgeActiveSurface,skillBadgeHoverSurface,skillBadgeSurface,skillDetailCardSurface,space,tooltip,typeClass,typeScale
} from '../../shared/ui';

export function SkillStarIcon(p:{size?:number}){
  return <View accessible={false} style={{flexShrink:0}}>
    <Glyph name="skill" size={p.size??11} tone="lead" strokeWidth={2}/>
  </View>;
}

export function SkillBadge(p:{
  skill:ChatSkill;
  expanded:boolean;
  compact?:boolean;
  onPress:()=>void;
}){
  const compact=()=>!!p.compact || !platform.desktop;
  const height=()=>compact()?28:24;
  const hitSlop=()=>{
    const touch=mobileTouchSize();
    if(!touch)return undefined;
    const y=Math.max(4,Math.ceil((touch-height())/2));
    return {top:y,bottom:y,left:4,right:4};
  };
  return <Button
    accessibilityLabel={p.skill.name}
    accessibilityHint={p.skill.description||undefined}
    tooltip={tooltip([p.skill.name,p.skill.description].filter(Boolean).join('\n'))}
    expanded={p.expanded}
    selected={p.expanded}
    hitSlop={hitSlop()}
    class={'flex-row items-center rounded-full '+focusRingClass}
    hoverStyle={skillBadgeHoverSurface(p.expanded)}
    activeStyle={skillBadgeActiveSurface(p.expanded)}
    style={{
      ...skillBadgeSurface({variant:'bubble',expanded:p.expanded}),
      ...pressTransition(true),
      maxWidth:'100%',
      minHeight:height(),
      paddingLeft:compact()?space.md:space.sm,
      paddingRight:space.sm,
      gap:space.xs
    }}
    onPress={()=>{
      hapticImpact('light');
      p.onPress();
    }}>
    <SkillStarIcon size={compact()?12:11}/>
    <Text class="text-lead-ink" style={{
      minWidth:0,
      flexShrink:1,
      ...(compact()?typeScale.label:typeScale.caption),
      fontWeight:p.expanded?600:500,
      numberOfLines:1,
      textOverflow:'ellipsis'
    }}>
      {p.skill.name}
    </Text>
    <View accessible={false} style={{
      flexShrink:0,
      opacity:p.expanded?0.95:0.72,
      transform:[{rotate:p.expanded?'180deg':'0deg'}],
      transitionProperty:'transform, opacity',
      transitionDuration:reduceMotion()?0:p.expanded?motion.reveal:motion.dismiss,
      transitionTimingFunction:easeOutCurve
    }}>
      <Glyph name="chevronDown" size={compact()?12:11} tone="lead" strokeWidth={2.1}/>
    </View>
  </Button>;
}

export function SkillBadgeStrip(p:{
  id?:string;
  skills:ChatSkill[];
  expandedName:string;
  compact?:boolean;
  onToggle:(name:string)=>void;
}){
  return <View testID={p.id?'message-skill-strip-'+p.id:'message-skill-strip'} class="flex-row flex-wrap items-center gap-2" style={{maxWidth:'100%',minWidth:0}}>
    <Each of={p.skills} key={s=>s.name}>
      {skill=><SkillBadge
        skill={skill()}
        expanded={p.expandedName===skill().name}
        compact={p.compact}
        onPress={()=>p.onToggle(skill().name)}/>}
    </Each>
  </View>;
}

export function InlineSkillBadge(p:{
  skill:ChatSkill;
  expanded:boolean;
  size?:number;
  onPress:()=>void;
}){
  const compact=()=>!platform.desktop;
  const hitSlop=()=>{
    const touch=mobileTouchSize();
    return touch?{top:10,bottom:10,left:4,right:4}:undefined;
  };
  return <View copyText={'$'+p.skill.name} style={{maxWidth:'100%',verticalAlign:'baseline'}}>
    <Button
      accessibilityLabel={p.skill.name}
      accessibilityHint={p.skill.description||undefined}
      tooltip={tooltip([p.skill.name,p.skill.description].filter(Boolean).join('\n'))}
      expanded={p.expanded}
      selected={p.expanded}
      hitSlop={hitSlop()}
      class={'flex-row items-center rounded-full '+focusRingClass}
      hoverStyle={skillBadgeHoverSurface(p.expanded)}
      activeStyle={skillBadgeActiveSurface(p.expanded)}
      style={{
        ...skillBadgeSurface({variant:'inline',expanded:p.expanded}),
        ...pressTransition(true),
        maxWidth:'100%',
        paddingHorizontal:space.sm,
        gap:space.xs
      }}
      onPress={()=>{
        hapticImpact('light');
        p.onPress();
      }}>
      <SkillStarIcon size={compact()?12:11}/>
      <Text class="text-lead-ink" style={{
        minWidth:0,
        flexShrink:1,
        ...typeScale.label,
        fontWeight:p.expanded?600:500,
        numberOfLines:1,
        textOverflow:'ellipsis'
      }}>
        {p.skill.name}
      </Text>
    </Button>
  </View>;
}

export function SkillDetailCard(p:{
  id?:string;
  skill:ChatSkill;
  compact?:boolean;
}){
  return <View testID={p.id?'message-skill-detail-'+p.id:'message-skill-detail'} class="rounded-[10px] gap-1" style={{
    ...skillDetailCardSurface(),
    paddingHorizontal:space.md,
    paddingVertical:space.sm,
    maxWidth:'100%',
    minWidth:0
  }}>
    <View class="flex-row items-center gap-1" style={{minWidth:0}}>
      <SkillStarIcon size={12}/>
      <Text class={`${typeClass.caption} font-semibold text-lead-ink`} style={{
        minWidth:0,
        flexShrink:1,
        numberOfLines:1,
        textOverflow:'ellipsis'
      }}>
        {p.skill.name}
      </Text>
    </View>
    <Text class={`${typeClass.caption} ${p.skill.description?'text-foreground/85':'text-muted-foreground'}`}>
      {p.skill.description||'已启用'}
    </Text>
  </View>;
}
