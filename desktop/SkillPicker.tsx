import {announce,computed,effect,keymap,platform,reduceMotion,signal,Text,View} from 'nsh';
import {filterSkills,type ChatSkill,type SkillWorkflow} from '../shared/skills';
import {Action,AppProgress,Command,type CommandRef,captionClass,chatType,createDelayedReveal,focusRingClass,hapticSelection,layoutSpace,textScale,typeClass} from '../shared/ui';

export function SkillPicker(p:{
  query:string;active:()=>boolean;catalog:ChatSkill[]|null;workflows?:SkillWorkflow[];
  loading:boolean;error:string;reload:()=>void;pick:(s:ChatSkill)=>void;pickWorkflow:(name:string)=>void;dismiss:()=>void;
}){
  const selection=signal<{query:string|null;index:number}>({query:'',index:0});
  let cmd:CommandRef|undefined;
  const query=()=>p.workflows?null:p.query;
  const items=computed(()=>{
    if(p.workflows){
      return p.workflows.map(w=>({id:w.name,label:w.name+(w.deprecated?' (已弃用)':''),keywords:[w.description]}));
    }
    const catalog=p.catalog;
    if(!catalog?.length)return [];
    const matched=p.query.trim()?filterSkills(catalog,p.query):catalog;
    return matched.map(s=>({id:s.name,label:'$'+s.name,keywords:[s.description]}));
  });
  const hasItems=computed(()=>items().length>0);
  const activeIndex=computed(()=>{
    const list=items();
    if(!list.length)return 0;
    const saved=selection();
    const raw=saved.query===query()?saved.index:0;
    return Math.min(Math.max(0,raw),list.length-1);
  });
  function move(delta:number){
    if(!p.active())return;
    const list=items();
    if(!list.length)return;
    const i=(activeIndex()+delta+list.length)%list.length;
    selection.set({query:query(),index:i});
    cmd?.highlight(list[i].id);
    announce(list[i].label+'，'+list[i].keywords[0]);
  }
  function select(id:string){
    if(p.workflows){
      if(p.workflows.some(w=>w.name===id)){hapticSelection();p.pickWorkflow(id);}
    }else{
      const skill=p.catalog?.find(s=>s.name===id);
      if(skill){hapticSelection();p.pick(skill);}
    }
  }
  function pickCurrent(){
    if(!p.active())return;
    const item=items()[activeIndex()];
    if(item)select(item.id);
  }
  effect(()=>{
    if(!p.active())return;
    const releases=[keymap.bind('escape',()=>{if(p.active())p.dismiss();},{when:'always'})];
    if(hasItems()){
      releases.push(
        keymap.bind({down:()=>move(1),up:()=>move(-1)},{when:'always',repeat:true}),
        keymap.bind({enter:pickCurrent,tab:pickCurrent},{when:'always'})
      );
    }
    return ()=>{for(const release of releases)release();};
  });
  const showLoading=createDelayedReveal(()=>p.loading);
  const itemMinHeightClass=platform.os==='android'?'min-h-12':'min-h-11';
  const rowHeight=()=>Math.round((platform.os==='android'?48:46)*textScale());
  return <View testID={p.workflows?'workflow-picker':'skill-picker'} class="p-1">
    <If when={p.workflows}><Text class={'px-2 py-1 '+captionClass}>工作流 (可选)</Text></If>
    <If when={p.error && !p.catalog} else={
      <Command ref={ref=>{cmd=ref;}}
        accessibilityLabel={p.workflows?'技能工作流列表':'技能列表'} searchable={false} filterable={false} loading={p.loading && !p.catalog}
        items={items()}
        listStyle={{maxHeight:Math.min(rowHeight()*4,Math.max(rowHeight(),items().length*rowHeight()))}}
        itemClass={`${itemMinHeightClass} px-2 py-1 justify-center rounded-lg hover:bg-muted focus:bg-accent active:bg-accent ${focusRingClass}`+(reduceMotion()?'':' transition')}
        empty={<View class="px-2 py-2"><Text class={captionClass}>{p.catalog?.length?'无匹配技能':'暂无可用技能'}</Text></View>}
        footer={<If when={showLoading()}><View class="px-2 py-2"><AppProgress class="w-full" indeterminate accessibilityLabel="技能加载中"/></View></If>}
        onHighlightChange={e=>{
          const i=items().findIndex(item=>item.id===e.highlighted);
          if(i>=0 && i!==activeIndex())selection.set({query:query(),index:i});
        }}
        onSelect={e=>select(e.id)}
        renderItem={item=><View style={{minWidth:0}}>
          <Text class="text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{item.label}</Text>
          <If when={item.keywords[0]}>{desc=><Text class={captionClass} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{desc()}</Text>}</If>
        </View>}/>
    }>
      <View class={`${layoutSpace.inlineGap} p-2`}>
        <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>{p.error}</Text>
        <View class="flex-row">
          <Action variant="ghost" size={platform.desktop?'sm':'md'} touch={!platform.desktop} label="重试" busy={p.loading} busyLabel="技能加载中" onPress={p.reload}/>
        </View>
      </View>
    </If>
  </View>;
}
