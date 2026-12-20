import {batch,computed,effect,linkedSignal,platform,signal,Text,untracked,View,windowSize} from 'nsh';
import {Button,Toggle,ToggleGroup} from 'nsh/base';
import {APP_SHEET_DETENTS,Action,AppPopover,AppScroll,AppSheet,AppSheetHeader,AppSwitch,AppTab,AppTabs,Glyph,IconButton,ProviderGlyph,Spinner,captionClass,chatType,createRetainedOpen,focusRingClass,hapticSelection,layoutSpace,mobileMinimalCardSurface,mobileTouchSize,pressScale,pressTransition,radius,softShadow,space,tooltip,typeClass,typeScale} from '../../shared/ui';
import {modelOptions,unavailableOption,type AgentConfig,type AgentOption,type AgentOptions,type AgentSelection,type Provider} from '../../shared/agents';
import type {RepoStore} from '../store/repoStore';

export const providerLabels={codex:'Codex CLI',antigravity:'Antigravity'} satisfies Record<Provider,string>;
const effortNames:Record<string,string>={low:'低',medium:'中',high:'高',xhigh:'很高',max:'最高',ultra:'极限'};
const displayEffort=(effort:string)=>effortNames[effort]??effort;
const DESKTOP_POPOVER_MAX_WIDTH=432;

function formatEffortLabel(effort:string,opts:AgentOptions|null,provider:Provider):string{
  if(provider==='antigravity' && !platform.desktop)return opts?.efforts.find(e=>e.id===effort)?.label || displayEffort(effort);
  if(effort in effortNames)return effortNames[effort];
  return opts?.efforts.find(e=>e.id===effort)?.label || effort;
}

function titleWord(word:string):string{
  if(!word)return '';
  if(/^\d/.test(word))return word;
  const lower=word.toLowerCase();
  if(lower==='gpt')return 'GPT';
  if(lower==='ai')return 'AI';
  if(lower==='pro')return 'Pro';
  if(lower==='cli')return 'CLI';
  if(lower==='1m')return '1M';
  return lower[0].toUpperCase()+lower.slice(1);
}

export function formatModelShortName(model?:string|null,provider?:Provider):string{
  const raw=model?.trim()??'';
  if(!raw)return provider?(providerLabels[provider]??provider):'';
  const normalized=raw
    .replace(/\[([^\]]+)\]/g,'-$1')
    .replace(/-(?:low|medium|high|xhigh|max|ultra)$/i,'')
    .trim();
  const base=normalized || raw;
  const lower=base.toLowerCase();

  const gpt=lower.match(/^gpt-([0-9]+(?:\.[0-9]+)?)(?:-(.+))?$/);
  if(gpt){
    const rest=gpt[2]?gpt[2].split('-').filter(Boolean).map(titleWord).join(' '):'';
    return rest?`GPT-${gpt[1]} ${rest}`:`GPT-${gpt[1]}`;
  }

  const claude=lower.match(/^claude-([a-z]+)(?:-(\d+)-(\d+)|-(\d+))?(?:-(.+))?$/);
  if(claude){
    const family=titleWord(claude[1]);
    const ver=claude[2] && claude[3]?`${claude[2]}.${claude[3]}`:claude[4]??'';
    const rest=claude[5]?claude[5].split('-').filter(Boolean).map(titleWord).join(' '):'';
    return [family,ver,rest].filter(Boolean).join(' ');
  }

  const geminiOrch=lower.match(/^gemini-pro-orchestrator(?:-(.+))?$/);
  if(geminiOrch){
    const rest=geminiOrch[1]?geminiOrch[1].split('-').filter(Boolean).map(titleWord).join(' '):'';
    return rest?`Gemini Pro ${rest}`:'Gemini Pro';
  }

  const gemini=lower.match(/^gemini-([0-9]+(?:\.[0-9]+)?)(?:-([0-9]+))?(?:-(.+))?$/);
  if(gemini){
    const ver=gemini[2]?`${gemini[1]}.${gemini[2]}`:gemini[1];
    const rest=gemini[3]?gemini[3].split('-').filter(Boolean).map(titleWord).join(' '):'';
    return rest?`Gemini ${ver} ${rest}`:`Gemini ${ver}`;
  }

  return base.split('-').filter(Boolean).map(titleWord).join(' ');
}

export function formatAgentModelShort(config?:AgentConfig|null):string{
  if(!config)return '';
  return formatModelShortName(config.model,config.provider);
}

function configSummary(config:AgentConfig){
  return [providerLabels[config.provider],config.model??'默认模型',config.effort?displayEffort(config.effort):'默认推理强度'].join(' · ');
}

function triggerSummary(selection:AgentSelection,includeFallback=false){
  const {lead}=selection;
  const parts:string[]=[];
  if(includeFallback){
    const shortName=formatAgentModelShort(lead);
    if(shortName)parts.push(shortName);
  }else if(lead.model){
    parts.push(platform.desktop?formatAgentModelShort(lead):lead.model);
  }
  if(lead.effort)parts.push(displayEffort(lead.effort));
  return parts.join(' · ');
}

type OptionSource={agentCatalog:RepoStore['agentCatalog'];root:string;existing?:boolean};
const inputNames:Record<string,string>={text:'文本',image:'图片',audio:'音频'};

function RoleEditor(p:OptionSource & {open:boolean;retained?:boolean;config:AgentConfig;disabled:boolean;inSheet?:boolean;change:(config:AgentConfig)=>void}){
  const inSheet=!!p.inSheet;
  const retained=()=>p.retained??p.open;
  const initialModel=computed<string|null>(()=>{
    if(!inSheet || !retained())return null;
    return untracked(()=>p.config.model);
  });
  let lastLive:ReturnType<RepoStore['agentCatalog']>|null=null;
  const live=computed<ReturnType<RepoStore['agentCatalog']>|null>(()=>{
    if(!p.open){
      if(!retained())lastLive=null;
      return lastLive;
    }
    lastLive=p.agentCatalog(p.root,p.config.provider,p.config.model);
    return lastLive;
  });
  effect(()=>{
    if(!p.open)return;
    const entry=live();
    if(!entry)return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled)return;
      if(untracked(()=>p.open) && untracked(live)===entry){
        untracked(()=>{void entry.load();});
      }
    });
    return ()=>{cancelled=true;};
  });

  let prevOpen=untracked(()=>p.open);
  let prevProvider=untracked(()=>p.config.provider);
  const drillResetSeq=computed<number>((prev:number|undefined)=>{
    const current=prev??0;
    const isOpen=p.open;
    const isRetained=retained();
    const provider=p.config.provider;
    const reset=!isRetained || (isOpen && !prevOpen) || provider!==prevProvider;
    prevOpen=isOpen;
    prevProvider=provider;
    return reset?current+1:current;
  });
  const drillLevel=linkedSignal<'models'|'efforts'>(()=>{
    void drillResetSeq();
    return 'models';
  });

  function optionsFor(model:string|null){
    const catalog=live()?.options();
    return catalog?modelOptions(catalog,model):null;
  }
  const options=computed(()=>optionsFor(p.config.model));

  let cachedProviderKey='';
  let cachedModels:AgentOption[]=[];
  let cachedDefaultModel:string|null|undefined=undefined;
  const modelListSource=computed(()=>{
    if(!retained()){
      cachedProviderKey='';
      cachedModels=[];
      cachedDefaultModel=undefined;
      return {models:[] as AgentOption[],defaultModel:undefined as string|null|undefined};
    }
    const key=p.root+'\0'+p.config.provider;
    if(key!==cachedProviderKey){
      cachedProviderKey=key;
      cachedModels=[];
      cachedDefaultModel=undefined;
    }
    const current=options();
    if(current){
      cachedModels=current.models;
      cachedDefaultModel=current.defaultModel;
      return {models:current.models,defaultModel:current.defaultModel};
    }
    return {models:cachedModels,defaultModel:cachedDefaultModel};
  });
  const models=computed(()=>{
    const list=modelListSource().models;
    const id=initialModel();
    if(!id || list[0]?.id===id)return list;
    const first=list.find(m=>m.id===id);
    return first?[first,...list.filter(m=>m.id!==id)]:list;
  });
  const defaultModelName=()=>{
    const {models:list,defaultModel:id}=modelListSource();
    if(!id || id==='default')return '';
    return list.find(m=>m.id===id)?.label??id;
  };
  const activeModelTitle=()=>{
    if(!p.config.model){
      const def=defaultModelName();
      return def?`默认模型 (${def})`:'默认模型';
    }
    return modelListSource().models.find(m=>m.id===p.config.model)?.label??p.config.model;
  };
  const inputs=()=>options()?.inputModalities?.map(input=>inputNames[input]??input).join('、');
  const defaultEffortLabel=()=>{
    const opts=options();
    const effort=opts?.defaultEffort;
    if(!opts || !effort || effort==='default')return '';
    if(effort==='none' && !opts.efforts.some(e=>e.id==='none'))return '';
    return formatEffortLabel(effort,opts,p.config.provider);
  };
  const effortSummary=()=>{
    const opts=options();
    if(p.config.effort)return formatEffortLabel(p.config.effort,opts,p.config.provider);
    const def=defaultEffortLabel();
    return def?`默认 · ${def}`:'默认';
  };
  const effortsLoading=()=>{
    const entry=live();
    return !options() && !!entry && (entry.loading() || (p.open && !entry.error()));
  };
  const warning=()=>{
    const list=options();
    return list?unavailableOption(p.config,list):'';
  };
  const touch=!platform.desktop;
  const rowHeight=touch?(mobileTouchSize()??44):28;
  const modelListMinHeight=rowHeight*2.5;
  const rowTextStyle=touch?{fontSize:typeScale.heading.fontSize,lineHeight:typeScale.heading.lineHeight}:typeScale.caption;
  const sectionLabelClass=inSheet?'text-foreground':touch?`${typeClass.label} text-muted-foreground`:`${typeClass.caption} font-medium text-muted-foreground`;
  const sectionLabelStyle=inSheet?chatType.role:undefined;
  const sheetListMaxHeight=()=>Math.min(rowHeight*6,Math.max(modelListMinHeight,windowSize().height*0.38));

  function canDrillIntoEfforts(model:string|null):boolean{
    if(p.config.provider!=='codex')return true;
    const rowOpts=optionsFor(model);
    return !!rowOpts && rowOpts.efforts.length>0;
  }
  function setProvider(provider:Provider){
    if(provider===p.config.provider)return;
    hapticSelection();
    batch(()=>{
      drillLevel.set('models');
      p.change({provider,model:null,effort:null});
    });
  }
  function setModel(model:string|null){
    if(model===p.config.model)return;
    const effort=p.config.effort;
    let next:AgentOptions|null=null;
    if(p.config.provider==='codex'){
      next=optionsFor(model);
    }else{
      const cached=p.agentCatalog(p.root,p.config.provider,model).options();
      next=cached?modelOptions(cached,model):null;
    }
    const keepEffort=!effort?true:next?next.efforts.some(e=>e.id===effort):false;
    p.change({...p.config,model,effort:keepEffort?effort:null});
  }
  function setEffort(effort:string|null){
    hapticSelection();
    if(effort===p.config.effort)return;
    p.change({...p.config,effort});
  }
  function selectDesktopModel(model:string|null){
    hapticSelection();
    setModel(model);
  }
  function selectMobileModel(model:string|null){
    hapticSelection();
    batch(()=>{
      setModel(model);
      if(canDrillIntoEfforts(model)){
        drillLevel.set('efforts');
      }
    });
  }

  function refreshAction(){
    return <If when={live()}>{entry=><Action size="sm" variant="ghost" touch={touch} leadingIcon={inSheet?'refresh':undefined} label="刷新" busyLabel="正在刷新"
      busy={entry().loading()} disabled={p.disabled} onPress={()=>void entry().load(true)}/>}</If>;
  }

  function desktopModelRow(model:()=>string|null,label:()=>string,subLabel?:()=>string){
    const active=()=>model()===null?!p.config.model:p.config.model===model();
    const sub=()=>subLabel?.()??'';
    const rowTooltip=()=>sub()?`${label()} (${sub()})`:label();
    return <Button disabled={p.disabled} selected={active()} accessibilityLabel={label()}
      accessibilityHint={sub()?`默认模型 ${sub()}`:undefined}
      tooltip={tooltip(rowTooltip())}
      onPress={()=>selectDesktopModel(model())}
      class={'flex-row items-center justify-between gap-2 px-2 py-1 rounded-md '+focusRingClass}
      classList={{'bg-accent':active(),'hover:bg-muted':!active()}}
      style={{minHeight:rowHeight,...pressTransition()}}>
      <View class="flex-1 flex-row items-center gap-1" style={{minWidth:0}}>
        <Text
          style={{...rowTextStyle,fontWeight:active()?600:400,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}
          class="text-foreground">
          {label()}
        </Text>
        <If when={sub()}>{val=>
          <Text class="text-muted-foreground"
            style={{...typeScale.micro,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{`(${val()})`}</Text>
        }</If>
      </View>
      <If when={active()}>
        <View accessible={false} class="flex-row items-center gap-1" style={{flexShrink:0}}>
          <Glyph name="check" size={touch?15:12} tone="default"/>
          <Glyph name="chevronRight" size={touch?14:12} tone="muted"/>
        </View>
      </If>
    </Button>;
  }

  function mobileModelRow(model:()=>string|null,label:()=>string,subLabel?:()=>string){
    const active=()=>model()===null?!p.config.model:p.config.model===model();
    const drillable=()=>canDrillIntoEfforts(model());
    const sub=()=>subLabel?.()??'';
    return <Button disabled={p.disabled} selected={active()} accessibilityLabel={label()}
      accessibilityHint={active()?`当前推理强度 ${effortSummary()}`:undefined}
      onPress={()=>selectMobileModel(model())}
      class={'flex-row items-center justify-between gap-2 px-3 py-1 rounded-lg '+focusRingClass}
      classList={{'bg-action-soft':active(),'active:bg-muted':!active()}}
      activeStyle={p.disabled?undefined:pressScale()}
      style={{minHeight:rowHeight,...pressTransition()}}>
      <View class="flex-1 flex-row items-center gap-1" style={{minWidth:0}}>
        <Text
          style={{...rowTextStyle,fontWeight:active()?600:400,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}
          classList={{'text-action-soft-foreground':active(),'text-foreground':!active()}}>
          {label()}
        </Text>
        <If when={sub()}>{val=>
          <Text class={active()?'text-action-soft-foreground/80':'text-muted-foreground'}
            style={{...typeScale.caption,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{`(${val()})`}</Text>
        }</If>
      </View>
      <View class="flex-row items-center gap-2" style={{flexShrink:0}}>
        <If when={active()}>
          <>
            <Text class="text-action-soft-foreground/80" style={{...typeScale.caption,fontWeight:500}}>
              {effortSummary()}
            </Text>
            <Glyph name="check" size={18} tone="action-soft"/>
          </>
        </If>
        <If when={drillable()}>
          <View accessible={false} testID={'agent-model-chevron-'+(model()??'default')} style={{flexShrink:0}}>
            <Glyph name="chevronRight" size={16} tone={active()?'action-soft':'muted'}/>
          </View>
        </If>
      </View>
    </Button>;
  }

  function effortRow(effort:()=>string|null,label:()=>string,annotation?:()=>string){
    const active=()=>effort()===null?!p.config.effort:p.config.effort===effort();
    const note=()=>annotation?.()??'';
    return <Button disabled={p.disabled} selected={active()} accessibilityLabel={label()}
      accessibilityHint={note()?`默认强度 ${note()}`:undefined}
      onPress={()=>setEffort(effort())}
      class={'flex-row items-center justify-between gap-2 '+(inSheet?'px-3 py-1 rounded-lg ':'px-2 py-1 rounded-md ')+focusRingClass}
      classList={inSheet?{'bg-action-soft':active(),'active:bg-muted':!active()}:{'bg-accent':active(),'hover:bg-muted':!active()}}
      activeStyle={inSheet && !p.disabled?pressScale():undefined}
      style={{minHeight:rowHeight,...pressTransition()}}>
      <View class="flex-1 flex-row items-center gap-1" style={{minWidth:0}}>
        <Text
          style={{...rowTextStyle,fontWeight:active()?600:400,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}
          classList={{'text-action-soft-foreground':inSheet && active(),'text-foreground':!inSheet || !active()}}>
          {label()}
        </Text>
        <If when={note()}>{val=>
          <Text class={inSheet && active()?'text-action-soft-foreground/80':'text-muted-foreground'}
            style={{...(inSheet?typeScale.caption:typeScale.micro),flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{`(${val()})`}</Text>
        }</If>
      </View>
      <If when={active()}>
        <Glyph name="check" size={inSheet?18:touch?15:12} tone={inSheet?'action-soft':'default'}/>
      </If>
    </Button>;
  }

  function effortListContent(){
    return <If when={effortsLoading()} else={<>
      {effortRow(()=>null,()=>'默认',defaultEffortLabel)}
      <Each of={options()?.efforts??[]} key={e=>e.id}>
        {e=>effortRow(()=>e().id,()=>formatEffortLabel(e().id,options(),p.config.provider))}
      </Each>
      <If when={options()?.efforts.length===0}>
        <View class={inSheet?'px-3 py-2':'px-2 py-1'}>
          <Text class={captionClass}>该模型无额外推理强度</Text>
        </View>
      </If>
    </>}>
      <View class={inSheet?'flex-row items-center justify-center gap-2 px-3 py-4':'flex-row items-center gap-2 px-2 py-3'}
        style={inSheet?{minHeight:modelListMinHeight}:undefined}
        accessibilityLiveRegion="polite">
        <Spinner size={inSheet?16:12} tone="muted"/>
        <Text class={inSheet?`${typeClass.label} text-muted-foreground`:captionClass} style={{flexShrink:1}}>正在加载推理强度...</Text>
      </View>
    </If>;
  }

  return <View class={inSheet?layoutSpace.cardGap:touch?layoutSpace.sectionGapMobile:layoutSpace.inlineGap}>
    <View class={inSheet?`${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`:touch?layoutSpace.inlineGap:layoutSpace.tightGap}
      style={inSheet?mobileMinimalCardSurface():undefined}>
      <If when={inSheet || platform.desktop} else={
        <View class="flex-row items-center justify-between">
          <Text class={sectionLabelClass} style={sectionLabelStyle}>代理引擎</Text>
          <Text class={touch?`${typeClass.label} text-foreground`:captionClass}>{providerLabels[p.config.provider]}</Text>
        </View>
      }>
        <Text class={sectionLabelClass} style={sectionLabelStyle}>代理引擎</Text>
      </If>
      <ToggleGroup axis="horizontal" disabled={p.disabled || p.existing} accessibilityLabel="代理引擎"
        class={inSheet?'flex-row gap-2':'flex-row gap-1 p-1 rounded-lg bg-muted/75'}>
        <Each of={Object.keys(providerLabels) as Provider[]} key={item=>item}>
          {item=>{
            const active=()=>p.config.provider===item();
            return <Toggle pressed={active()} disabled={p.disabled || p.existing} accessibilityLabel={providerLabels[item()]}
              tooltip={tooltip(providerLabels[item()])}
              onChange={e=>{if(e.pressed)setProvider(item());}}
              class={'flex-1 flex-row gap-2 items-center justify-center px-2 py-1 '+(inSheet?'rounded-[10px] border ':'rounded-[7px] ')+focusRingClass}
              classList={inSheet?{
                'bg-action-soft border-action-soft-foreground/50':active(),
                'bg-background/60 border-border disabled:opacity-50':!active()
              }:{'bg-card':active(),'hover:bg-card/50':!active()}}
              style={{minWidth:0,minHeight:rowHeight,...(!inSheet && active()?{boxShadow:softShadow()}:{}),...pressTransition()}}>
              <ProviderGlyph provider={item()} size={touch?20:16} tone={active()?(inSheet?'action-soft':'default'):'muted'}/>
              <If when={inSheet || platform.desktop}>
                <Text class={active()?(inSheet?'text-action-soft-foreground':'text-foreground'):'text-muted-foreground'}
                  style={{...typeScale.label,fontWeight:active()?600:500,minWidth:0,flexShrink:1}}>{providerLabels[item()]}</Text>
              </If>
            </Toggle>;
          }}
        </Each>
      </ToggleGroup>
    </View>

    <If when={live()?.error()}>{message=>
      <If when={inSheet} else={<Text class={`${typeClass.caption} text-destructive`}>{message()}</Text>}>
        <View class={layoutSpace.cardPadMobile} style={mobileMinimalCardSurface({tone:'danger'})}>
          <Text class={`${typeClass.label} text-destructive`}>{message()}</Text>
        </View>
      </If>
    }</If>
    <If when={!!warning()}>
      <If when={inSheet} else={<Text class={`${typeClass.caption} text-destructive`}>{warning()}</Text>}>
        <View class={layoutSpace.cardPadMobile} style={mobileMinimalCardSurface({tone:'danger'})}>
          <Text class={`${typeClass.label} text-destructive`}>{warning()}</Text>
        </View>
      </If>
    </If>

    <If when={inSheet} else={
      <View class={touch?layoutSpace.inlineGap:layoutSpace.tightGap}>
        <View class="flex-row items-center justify-between gap-2">
          <Text class={sectionLabelClass} style={sectionLabelStyle}>模型与推理强度</Text>
          {refreshAction()}
        </View>
        <View testID="agent-cascade-panel" class="flex-row rounded-lg border border-border/80 bg-sidebar/55 overflow-hidden"
          style={{minHeight:132}}>
          <View testID="agent-cascade-models" class="border-r border-border/70" style={{flex:1.25,minWidth:0}}>
            <View class="px-2 py-1 border-b border-border/60 bg-sidebar/70">
              <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>模型</Text>
            </View>
            <AppScroll style={{maxHeight:196}}>
              <View class="p-1 gap-1">
                {desktopModelRow(()=>null,()=>'默认模型',defaultModelName)}
                <Each of={models()} key={m=>m.id}>
                  {m=>desktopModelRow(()=>m().id,()=>m().label)}
                </Each>
              </View>
            </AppScroll>
          </View>
          <View testID="agent-cascade-efforts" style={{flex:1,minWidth:0}}>
            <View class="px-2 py-1 border-b border-border/60 bg-sidebar/70">
              <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>推理强度</Text>
            </View>
            <AppScroll style={{maxHeight:196}}>
              <View class="p-1 gap-1">
                {effortListContent()}
              </View>
            </AppScroll>
          </View>
        </View>
        <If when={inputs()}>{value=><Text class={captionClass}>{`支持输入 ${value()}`}</Text>}</If>
      </View>
    }>
      <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`} style={mobileMinimalCardSurface()}>
        <If when={drillLevel()==='efforts'} else={<>
          <View class="flex-row items-center justify-between gap-2">
            <Text class={sectionLabelClass} style={sectionLabelStyle}>模型与推理强度</Text>
            {refreshAction()}
          </View>
          <If when={inputs()}>{value=><Text class={captionClass}>{`支持输入 ${value()}`}</Text>}</If>
          <View testID="agent-mobile-models" class="rounded-xl bg-background/55 border border-border/60 overflow-hidden"
            style={{minHeight:modelListMinHeight}}>
            <AppScroll style={{maxHeight:sheetListMaxHeight()}}>
              <View class="p-1 gap-1">
                {mobileModelRow(()=>null,()=>'默认模型',defaultModelName)}
                <Each of={models()} key={m=>m.id}>
                  {m=>mobileModelRow(()=>m().id,()=>m().label)}
                </Each>
              </View>
            </AppScroll>
          </View>
        </>}>
          <>
            <View class="flex-row items-center justify-between gap-2">
              <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
                <IconButton icon="back" label="返回模型列表" size="sm" compact touch
                  onPress={()=>{hapticSelection();drillLevel.set('models');}}/>
                <View class="flex-1" style={{minWidth:0}}>
                  <Text class="text-foreground" style={{...chatType.role,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {activeModelTitle()}
                  </Text>
                  <Text class={captionClass} style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                    {inputs()?`推理强度 · 支持输入 ${inputs()}`:'推理强度'}
                  </Text>
                </View>
              </View>
              {refreshAction()}
            </View>
            <View testID="agent-mobile-efforts" class="rounded-xl bg-background/55 border border-border/60 overflow-hidden"
              style={{minHeight:modelListMinHeight}}>
              <AppScroll style={{maxHeight:sheetListMaxHeight()}}>
                <View class="p-1 gap-1">
                  {effortListContent()}
                </View>
              </AppScroll>
            </View>
          </>
        </If>
      </View>
    </If>
  </View>;
}

/** Popover/sheet picker for lead/worker agent provider, model, and reasoning effort. */
export function SessionAgentFields(p:OptionSource & {
  value:AgentSelection;
  reviewer?:AgentConfig|null;
  onReviewerChange?:(config:AgentConfig|null)=>void;
  reviewerBusy?:boolean;
  reviewerDisabled?:boolean;
  sessionReadOnly:boolean;
  disabled:boolean;
  compact?:boolean;
  topBar?:boolean;
  topBarStacked?:boolean;
  topBarBottomInteractive?:boolean;
  open?:boolean;
  onOpenChange?:(open:boolean)=>void;
  hideTrigger?:boolean;
  popoverOffset?:()=>number;
  change:(value:AgentSelection)=>void;
}){
  const localOpen=signal(false);
  const open=()=>p.open!==undefined?!!p.open:localOpen();
  const sheetRetained=createRetainedOpen(open);
  const setOpen=(next:boolean)=>{
    if(p.open===undefined)localOpen.set(next);
    p.onOpenChange?.(next);
  };
  const touch=!platform.desktop;
  const usesSheet=()=>!!p.hideTrigger || (touch && (!!p.compact || !!p.topBar));
  let prevOpenState=untracked(open);
  const tabResetSeq=computed<number>((prev:number|undefined)=>{
    const current=prev??0;
    const isOpen=open();
    const reopened=isOpen && !prevOpenState;
    prevOpenState=isOpen;
    return reopened?current+1:current;
  });
  const tab=linkedSignal<'lead'|'worker'|'reviewer'>(()=>{
    void (usesSheet()?sheetRetained.visible():open());
    void tabResetSeq();
    return 'lead';
  });
  const popoverWidth=()=>Math.min(DESKTOP_POPOVER_MAX_WIDTH,Math.max(0,windowSize().width-space.md*2));
  const stackedTopBar=()=>!!p.topBar && !!p.topBarStacked;
  const compactPill=()=>!!p.existing && !p.topBar;
  const triggerClass=()=>stackedTopBar()
    ? ('flex-row items-center gap-1 pl-0 pr-1 bg-transparent hover:bg-muted/60 active:bg-accent/65 '+focusRingClass)
    : p.topBar
      ? ('flex-row items-center gap-2 px-2 bg-transparent hover:bg-muted/60 active:bg-accent/65 '+focusRingClass)
      : compactPill()
        ? ('flex-row items-center justify-center gap-1 px-2.5 rounded-full bg-secondary/75 border border-border/60 hover:bg-muted active:bg-accent '+focusRingClass)
        : ('flex-row items-center justify-center gap-1 px-2 hover:bg-muted active:bg-accent '+focusRingClass);
  const triggerStyle=()=>({
    minHeight:stackedTopBar()?20:p.topBar?(mobileTouchSize()??44):compactPill()?(p.compact?28:26):p.compact?36:32,
    minWidth:stackedTopBar()?0:p.topBar?(mobileTouchSize()??44):0,
    alignSelf:p.topBar?'flex-start' as const:undefined,
    maxWidth:'100%' as const,
    borderRadius:stackedTopBar()?radius.sm:compactPill()?999:radius.composerInner,
    flexShrink:1,
    ...pressTransition()
  });
  const triggerHitSlop=()=>{
    if(touch && stackedTopBar()){
      const target=mobileTouchSize()??44;
      const visual=21;
      const extra=Math.max(0,target-visual);
      const top=Math.max(10,Math.ceil(extra/2));
      const bottom=p.topBarBottomInteractive?2:Math.max(10,extra-top);
      return {top,bottom,left:4,right:8};
    }
    if(compactPill() && (touch || p.compact)){
      const target=mobileTouchSize()??36;
      const visual=p.compact?28:26;
      const pad=Math.max(4,Math.ceil((target-visual)/2));
      return {top:pad,bottom:pad,left:4,right:4};
    }
    return undefined;
  };

  const showWorker=()=>!p.sessionReadOnly;
  const showReviewer=()=>!p.sessionReadOnly && !!p.onReviewerChange;
  const activeTab=()=>{
    const current=tab();
    if(current==='worker')return showWorker()?'worker':'lead';
    if(current==='reviewer')return showReviewer()?'reviewer':'lead';
    return 'lead';
  };
  const reviewerDisabled=()=>p.disabled || !!p.reviewerDisabled || !!p.reviewerBusy;
  const hint=()=>{
    if(p.sessionReadOnly)return '主代理：'+configSummary(p.value.lead);
    const lines=[
      '主代理：'+configSummary(p.value.lead),
      '子代理：'+(p.value.worker?configSummary(p.value.worker):'沿用主代理配置')
    ];
    if(showReviewer()){
      lines.push('审查员：'+(p.reviewer?configSummary(p.reviewer):'沿用主代理配置'));
    }
    return lines.join('\n');
  };
  const inheritDisabled=()=>!!p.value.worker && !!p.existing && p.value.worker.provider!==p.value.lead.provider;

  function changeLead(lead:AgentConfig){
    p.change({lead,worker:p.value.worker});
  }

  function changeReviewer(config:AgentConfig|null){
    if(reviewerDisabled())return;
    p.onReviewerChange?.(config);
  }

  function openPicker(){
    if(p.disabled)return;
    batch(()=>{
      tab.set('lead');
      setOpen(true);
    });
  }

  function triggerContent(){
    const summary=()=>triggerSummary(p.value,!!p.topBar || compactPill());
    return <>
      <View accessibilityLabel={providerLabels[p.value.lead.provider]} style={{flexShrink:0}}>
        <ProviderGlyph provider={p.value.lead.provider} size={compactPill()?13:stackedTopBar()?16:p.topBar?18:15} tone={p.disabled?'muted':'default'}/>
      </View>
      <If when={!!summary()}>
        <Text class={p.topBar?`${typeClass.heading} text-foreground`:compactPill()?`${typeClass.micro} font-medium text-foreground`:`${typeClass.caption} font-medium text-foreground`}
          style={{numberOfLines:1,textOverflow:'ellipsis',flexShrink:1,minWidth:0}}>
          {summary()}
        </Text>
      </If>
      <If when={showWorker() && !!p.value.worker && !compactPill()}>
        <View class={stackedTopBar()?'px-1 rounded bg-secondary':'px-2 rounded bg-secondary'} style={{flexShrink:0}}>
          <Text class={(stackedTopBar()?typeClass.micro:typeClass.caption)+' font-medium text-muted-foreground'}
            style={{numberOfLines:1,textOverflow:'ellipsis'}}>
            子代理独立
          </Text>
        </View>
      </If>
      <View style={{flexShrink:0}}>
        <Glyph name={open()?'chevronUp':'chevronDown'} size={compactPill()?11:stackedTopBar()?12:13} tone="muted"/>
      </View>
    </>;
  }

  function roleTabs(inSheet=false){
    return <AppTabs variant="segmented" equal={inSheet} orientation="horizontal" accessibilityLabel="代理角色切换" class="self-stretch w-full" style={{alignSelf:'stretch',width:'100%'}}>
      <AppTab class="flex-1 items-center" label="主代理" selected={activeTab()==='lead'} onPress={()=>tab.set('lead')}/>
      <AppTab class="flex-1 items-center" label={'子代理 '+(p.value.worker?'独立':'沿用')} selected={activeTab()==='worker'} onPress={()=>tab.set('worker')}/>
      <If when={showReviewer()}>
        <AppTab class="flex-1 items-center" label={'审查 '+(p.reviewer?'独立':'沿用')} selected={activeTab()==='reviewer'} onPress={()=>tab.set('reviewer')}/>
      </If>
    </AppTabs>;
  }

  function editorBody(inSheet=false){
    return <View class={inSheet?`${layoutSpace.sheetPad} pt-1 ${layoutSpace.cardGap}`:touch?`${layoutSpace.cardPadMobile} ${layoutSpace.sectionGapMobile}`:`${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap} bg-popover`}>
      <If when={!inSheet && showWorker()}>{roleTabs()}</If>

      <If when={activeTab()==='lead'}>
        <RoleEditor config={p.value.lead} disabled={p.disabled} existing={p.existing} open={open()} retained={inSheet?sheetRetained.visible():open()} inSheet={inSheet} root={p.root} agentCatalog={p.agentCatalog}
          change={changeLead}/>
      </If>
      <If when={activeTab()==='worker'}>
        <View class={inSheet || touch?layoutSpace.cardGap:layoutSpace.inlineGap}>
          <View class={inSheet?`${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`:layoutSpace.inlineGap}
            style={inSheet?mobileMinimalCardSurface():undefined}>
            <View class="justify-center" style={{minHeight:inSheet?mobileTouchSize():touch?44:undefined}}>
              <AppSwitch accessibilityLabel="子代理沿用主代理配置"
                disabled={p.disabled || inheritDisabled()} checked={!p.value.worker}
                onChange={({checked})=>p.change({...p.value,worker:checked?null:p.value.lead})}>
                <Text class="flex-1 text-foreground"
                  style={{...(touch?typeScale.heading:typeScale.caption),fontWeight:500,minWidth:0}}>沿用主代理配置</Text>
              </AppSwitch>
            </View>
            <If when={!p.value.worker}>
              <View class={`rounded-lg bg-secondary/65 ${layoutSpace.rowPad}`}>
                <Text class={`${typeClass.caption} font-medium text-foreground`}>{configSummary(p.value.lead)}</Text>
              </View>
            </If>
          </View>
          <If when={p.value.worker}>
            {worker=><RoleEditor config={worker()} disabled={p.disabled} existing={p.existing} open={open()} retained={inSheet?sheetRetained.visible():open()} inSheet={inSheet} root={p.root} agentCatalog={p.agentCatalog}
              change={config=>p.change({...p.value,worker:config})}/>}
          </If>
        </View>
      </If>
      <If when={activeTab()==='reviewer'}>
        <View class={inSheet || touch?layoutSpace.cardGap:layoutSpace.inlineGap}>
          <View class={inSheet?`${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`:layoutSpace.inlineGap}
            style={inSheet?mobileMinimalCardSurface():undefined}>
            <View class="flex-row items-center gap-2" style={{minHeight:inSheet?mobileTouchSize():touch?44:undefined}}>
              <View class="flex-1 justify-center" style={{minWidth:0}}>
                <AppSwitch accessibilityLabel="审查员沿用主代理配置"
                  disabled={reviewerDisabled()} checked={!p.reviewer}
                  onChange={({checked})=>changeReviewer(checked?null:{...p.value.lead})}>
                  <Text class="flex-1 text-foreground"
                    style={{...(touch?typeScale.heading:typeScale.caption),fontWeight:500,minWidth:0}}>沿用主代理配置</Text>
                </AppSwitch>
              </View>
              <If when={p.reviewerBusy}>
                <View accessibilityLiveRegion="polite" class="flex-row items-center gap-1" style={{flexShrink:0}}>
                  <Spinner size={12} tone="muted"/>
                  <Text class={captionClass}>正在保存</Text>
                </View>
              </If>
            </View>
            <If when={!p.reviewer}>
              <View class={`rounded-lg bg-secondary/65 ${layoutSpace.rowPad}`}>
                <Text class={`${typeClass.caption} font-medium text-foreground`}>{configSummary(p.value.lead)}</Text>
              </View>
            </If>
          </View>
          <If when={p.reviewer}>
            {reviewer=><RoleEditor config={reviewer()} disabled={reviewerDisabled()} existing={false} open={open()} retained={inSheet?sheetRetained.visible():open()} inSheet={inSheet} root={p.root} agentCatalog={p.agentCatalog}
              change={changeReviewer}/>}
          </If>
        </View>
      </If>
    </View>;
  }

  return <If when={usesSheet()} else={
    <AppPopover open={open()} onOpenChange={e=>{if(p.disabled && e.open)return;batch(()=>{if(e.open)tab.set('lead');setOpen(e.open);});}}
      placement={p.topBar?'bottom':'top'} align="start" offset={p.topBar?space.sm:(p.popoverOffset?.()??space.sm)} margin={space.md}
      width={popoverWidth()} padding={0}
      trigger={<Button testID={compactPill()?'composer-agent-summary-pill':undefined}
        disabled={p.disabled} expanded={open()} hasPopup accessibilityLabel="模型与代理设置"
        accessibilityHint={triggerSummary(p.value,!!p.topBar || compactPill())||providerLabels[p.value.lead.provider]}
        tooltip={open()?undefined:tooltip(hint())}
        hitSlop={triggerHitSlop()}
        class={triggerClass()}
        classList={{'bg-muted':open() && !p.topBar,'bg-accent/55':open() && !!p.topBar,'opacity-50':p.disabled}}
        activeStyle={pressScale()}
        style={triggerStyle()}>
        {triggerContent()}
      </Button>}>
      {editorBody()}
    </AppPopover>
  }>
    <>
      <If when={!p.hideTrigger}>
        <Button testID={compactPill()?'composer-agent-summary-pill':undefined}
          disabled={p.disabled} expanded={open()} hasPopup accessibilityLabel="模型与代理设置"
          accessibilityHint={triggerSummary(p.value,!!p.topBar || compactPill())||providerLabels[p.value.lead.provider]}
          hitSlop={triggerHitSlop()} onPress={openPicker}
          class={triggerClass()}
          classList={{'bg-muted':open() && !p.topBar,'bg-accent/55':open() && !!p.topBar,'opacity-50':p.disabled}}
          activeStyle={pressScale()}
          style={triggerStyle()}>
          {triggerContent()}
        </Button>
      </If>
      <AppSheet side="bottom" surface="canvas" open={open()} accessibilityLabel="模型与代理设置"
        detents={APP_SHEET_DETENTS.tall}
        onOpenChange={e=>setOpen(e.open)}
        onClose={sheetRetained.onClose}>
        <AppSheetHeader title="模型与代理设置" closeLabel="关闭模型与代理设置" onClose={()=>setOpen(false)}/>
        <If when={showWorker()}>
          <View class="px-4 pb-2" style={{flexShrink:0}}>
            {roleTabs(true)}
          </View>
        </If>
        <AppScroll style={{flex:1,minHeight:0}}>
          {editorBody(true)}
        </AppScroll>
      </AppSheet>
    </>
  </If>;
}
