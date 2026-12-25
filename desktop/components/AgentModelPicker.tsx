import {batch,cleanup,computed,effect,linkedSignal,platform,Text,untracked,View,windowSize,type JSX} from 'nsh';
import {Button,Toggle,ToggleGroup} from 'nsh/base';
import {
  Action,AppScroll,Glyph,IconButton,ProviderGlyph,Spinner,
  captionClass,chatType,focusRingClass,hapticSelection,layoutSpace,mobileMinimalCardSurface,
  mobileTouchSize,pressScale,pressTransition,softShadow,tooltip,typeClass,typeScale
} from '../../shared/ui';
import {
  modelOptions,unavailableOption,
  type AgentCatalog,type AgentConfig,type AgentOption,type AgentOptions,type Provider
} from '../../shared/agents';
import type {RepoStore} from '../store/repoStore';

export const AGENT_PROVIDERS:readonly Provider[]=['codex','antigravity'];
export const providerLabels={codex:'Codex CLI',antigravity:'Antigravity'} satisfies Record<Provider,string>;
export const effortNames:Record<string,string>={
  none:'None',
  minimal:'Minimal',
  low:'Low',
  medium:'Medium',
  high:'High',
  xhigh:'XHigh',
  max:'Max',
  ultra:'Ultra'
};
function matchEffortName(effort:string):string|undefined{
  if(Object.prototype.hasOwnProperty.call(effortNames,effort))return effortNames[effort];
  const normalized=effort.trim().toLowerCase();
  if(normalized && Object.prototype.hasOwnProperty.call(effortNames,normalized))return effortNames[normalized];
  return undefined;
}
export const displayEffort=(effort:string)=>matchEffortName(effort)??effort;

const inputNames:Record<string,string>={text:'文本',image:'图片',audio:'音频'};

export function formatEffortLabel(effort:string,opts:AgentOptions|null,_provider:Provider):string{
  return matchEffortName(effort)??(opts?.efforts.find(e=>e.id===effort)?.label || effort);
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

export function resolveDefaultEffortLabel(opts:AgentOptions|null,provider:Provider):string{
  const effort=opts?.defaultEffort;
  if(!opts || !effort || effort==='default')return '';
  if(effort==='none' && !opts.efforts.some(e=>e.id==='none'))return '';
  return formatEffortLabel(effort,opts,provider);
}

export function resolveModelChangeConfig(
  current:AgentConfig,
  model:string|null,
  agentCatalog:RepoStore['agentCatalog'],
  root:string,
  currentCatalog?:AgentCatalog|null
):AgentConfig{
  const effort=current.effort;
  let nextOpts:AgentOptions|null=null;
  if(current.provider==='codex'){
    const cat=currentCatalog??agentCatalog(root,current.provider,current.model).options();
    nextOpts=cat?modelOptions(cat,model):null;
  }else{
    const cached=agentCatalog(root,current.provider,model).options();
    nextOpts=cached?modelOptions(cached,model):null;
  }
  const keepEffort=!effort?true:nextOpts?nextOpts.efforts.some(e=>e.id===effort):false;
  return {...current,model,effort:keepEffort?effort:null};
}

export type AgentCatalogEntry=ReturnType<RepoStore['agentCatalog']>;

export interface CreateAgentModelCatalogOptions{
  agentCatalog:()=>RepoStore['agentCatalog'];
  root:()=>string;
  config:()=>AgentConfig|null;
  open:()=>boolean;
  retained?:()=>boolean;
  offline?:()=>boolean;
  cacheScopeKey?:()=>string;
  refreshSeq?:()=>number;
  fallbackShortDefaultName?:boolean;
  includeFallbackSelectedModel?:boolean;
  includeFallbackSelectedEffort?:boolean;
  pinInitialModel?:()=>string|null;
}

type ModelListSource={models:AgentOption[];defaultModel:string|null|undefined};

export interface AgentModelCatalogState{
  open:()=>boolean;
  retained:()=>boolean;
  offline:()=>boolean;
  entry:()=>AgentCatalogEntry|null;
  optionsFor:(model:string|null)=>AgentOptions|null;
  options:()=>AgentOptions|null;
  modelListSource:()=>ModelListSource;
  models:()=>AgentOption[];
  effortItems:()=>AgentOption[];
  defaultModelName:()=>string;
  defaultEffortLabel:()=>string;
  inputs:()=>string|undefined;
  loading:()=>boolean;
  error:()=>string;
  modelsLoading:()=>boolean;
  effortsLoading:()=>boolean;
  warning:()=>string;
  resolveModelChange:(current:AgentConfig,model:string|null)=>AgentConfig;
  refresh:(force?:boolean)=>void;
}

const EMPTY_MODEL_LIST_SOURCE:ModelListSource={
  models:[],
  defaultModel:undefined
};

export function createAgentModelCatalog(opts:CreateAgentModelCatalogOptions):AgentModelCatalogState{
  let disposed=false;
  cleanup(()=>{disposed=true;});

  const isRetained=()=>opts.retained?opts.retained():opts.open();
  const isOffline=()=>Boolean(opts.offline?.());
  const hasConfig=computed(()=>opts.config()!==null);
  const selectedProvider=computed<Provider|null>(()=>opts.config()?.provider??null);
  const selectedModel=computed<string|null>(()=>opts.config()?.model??null);

  let lastLive:AgentCatalogEntry|null=null;
  const entry=computed<AgentCatalogEntry|null>(()=>{
    const provider=selectedProvider();
    const model=selectedModel();
    if(!hasConfig() || !provider){
      if(!isRetained())lastLive=null;
      return null;
    }
    if(!opts.open()){
      if(!isRetained())lastLive=null;
      return lastLive;
    }
    lastLive=opts.agentCatalog()(opts.root(),provider,model);
    return lastLive;
  });

  effect(()=>{
    if(!opts.open() || isOffline())return;
    opts.refreshSeq?.();
    const cur=entry();
    if(!cur)return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled || disposed)return;
      if(untracked(opts.open) && !untracked(isOffline) && untracked(entry)===cur){
        untracked(()=>{void cur.load(false);});
      }
    });
    return ()=>{cancelled=true;};
  });

  function optionsFor(model:string|null):AgentOptions|null{
    const cat=entry()?.options();
    return cat?modelOptions(cat,model):null;
  }

  const options=computed<AgentOptions|null>(()=>hasConfig()?optionsFor(selectedModel()):null);

  let cachedSourceKey='';
  let cachedModels:AgentOption[]=[];
  let cachedDefaultModel:string|null|undefined=undefined;
  const modelListSource=computed<ModelListSource>((previous:ModelListSource|undefined)=>{
    const provider=selectedProvider();
    if(!isRetained() || !provider){
      cachedSourceKey='';
      cachedModels=[];
      cachedDefaultModel=undefined;
      return EMPTY_MODEL_LIST_SOURCE;
    }
    const scope=opts.cacheScopeKey?.()??'';
    const key=`${scope}\0${opts.root()}\0${provider}`;
    if(key!==cachedSourceKey){
      cachedSourceKey=key;
      cachedModels=[];
      cachedDefaultModel=undefined;
    }
    const current=options();
    const nextModels=current?(cachedModels=current.models):cachedModels;
    const nextDefaultModel=current?(cachedDefaultModel=current.defaultModel):cachedDefaultModel;
    if(previous && previous.models===nextModels && previous.defaultModel===nextDefaultModel)return previous;
    return {models:nextModels,defaultModel:nextDefaultModel};
  });

  const models=computed<AgentOption[]>(()=>{
    const list=modelListSource().models;
    if(opts.includeFallbackSelectedModel && list.length===0 && !options()){
      const cfg=opts.config();
      if(cfg?.model)return [{id:cfg.model,label:formatAgentModelShort(cfg)}];
    }
    const pinned=opts.pinInitialModel?.();
    if(!pinned || list[0]?.id===pinned)return list;
    const first=list.find(m=>m.id===pinned);
    return first?[first,...list.filter(m=>m.id!==pinned)]:list;
  });

  const effortItems=computed<AgentOption[]>(()=>{
    const current=options();
    if(current)return current.efforts;
    const cfg=opts.config();
    if(opts.includeFallbackSelectedEffort && cfg?.effort){
      return [{id:cfg.effort,label:formatEffortLabel(cfg.effort,null,cfg.provider)}];
    }
    return [];
  });

  const defaultModelName=computed(()=>{
    const provider=selectedProvider();
    if(!provider)return '';
    const {models:list,defaultModel:id}=modelListSource();
    if(!id || id==='default')return '';
    const found=list.find(m=>m.id===id)?.label;
    if(found)return found;
    return opts.fallbackShortDefaultName?formatModelShortName(id,provider):id;
  });

  const defaultEffortLabel=computed(()=>{
    const provider=selectedProvider();
    if(!provider)return '';
    return resolveDefaultEffortLabel(options(),provider);
  });

  const inputs=computed(()=>options()?.inputModalities?.map(input=>inputNames[input]??input).join('、'));
  const loading=()=>Boolean(entry()?.loading());
  const error=()=>entry()?.error()??'';
  const modelsLoading=()=>modelListSource().models.length===0 && !options() && !!entry()
    && (loading() || (!isOffline() && opts.open() && !error()));
  const effortsLoading=()=>!options() && !!entry()
    && (loading() || (!isOffline() && opts.open() && !error()));
  const warning=computed(()=>{
    const cfg=opts.config();
    const current=options();
    return cfg && current?unavailableOption(cfg,current):'';
  });

  function resolveModelChange(current:AgentConfig,model:string|null):AgentConfig{
    return resolveModelChangeConfig(current,model,opts.agentCatalog(),opts.root(),entry()?.options());
  }

  function refresh(force=true){
    if(isOffline())return;
    const cur=untracked(entry);
    if(cur)void cur.load(force);
  }

  return {
    open:opts.open,retained:isRetained,offline:isOffline,
    entry,optionsFor,options,modelListSource,models,effortItems,
    defaultModelName,defaultEffortLabel,inputs,loading,error,modelsLoading,effortsLoading,warning,
    resolveModelChange,refresh
  };
}

export type AgentModelPickerTestIDs={
  cascadePanel?:string;
  cascadeModels?:string;
  cascadeEfforts?:string;
  mobileModels?:string;
  mobileEfforts?:string;
  modelChevronPrefix?:string;
  catalogError?:string;
  unavailable?:string;
};

export interface AgentModelPickerProps{
  testID?:string;
  class?:string;
  config:AgentConfig;
  catalog:AgentModelCatalogState;
  disabled:boolean;
  providerDisabled?:boolean;
  layout:'cascade'|'drill'|'stacked';
  softSurface:boolean;
  cardSections?:boolean;
  touch:boolean;
  compactRowText?:boolean;
  compactTouchProviderHeader?:boolean;
  dimWhenDisabled?:boolean;
  providerAccessibilityLabel?:string;
  providerIconSize?:number;
  showDesktopModelChevron?:boolean;
  showInputModalities?:boolean;
  showModelsLoadingAndEmpty?:boolean;
  fallbackModelShortName?:boolean;
  cascadeMinHeight?:number;
  cascadeModelFlex?:number;
  cascadeMaxHeight?:number;
  stackedModelMaxHeight?:number;
  refreshIcon?:boolean;
  refreshBusy?:boolean;
  refreshDisabled?:boolean;
  refreshHint?:string;
  onRefresh?:()=>void;
  renderAlert?:(testID:string,message:()=>string)=>JSX.Element;
  testIDs?:AgentModelPickerTestIDs;
  onChange:(config:AgentConfig)=>void;
}

/** Shared provider, model, and reasoning-effort selector supporting desktop cascade, mobile drill-down, and stacked layouts. */
export function AgentModelPicker(p:AgentModelPickerProps){
  const isOffline=()=>p.catalog.offline();
  const rowHeight=()=>p.touch?(mobileTouchSize()??44):28;
  const modelListMinHeight=()=>rowHeight()*2.5;
  const rowTextStyle=()=>p.touch
    ? (p.compactRowText
      ? {fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight}
      : {fontSize:typeScale.heading.fontSize,lineHeight:typeScale.heading.lineHeight})
    : typeScale.caption;
  const sectionLabelClass=()=>p.cardSections
    ? 'text-foreground'
    : p.softSurface
      ? `${typeClass.label} font-semibold text-foreground`
      : p.touch && p.compactTouchProviderHeader
        ? `${typeClass.label} text-muted-foreground`
        : `${typeClass.caption} font-medium text-muted-foreground`;
  const sectionLabelStyle=()=>p.cardSections?chatType.role:undefined;
  const sheetListMaxHeight=()=>Math.min(rowHeight()*6,Math.max(modelListMinHeight(),windowSize().height*0.38));
  const showProviderText=()=>!p.compactTouchProviderHeader || platform.desktop;
  const providerToggleDisabled=()=>p.disabled || !!p.providerDisabled;

  const activeModelTitle=()=>{
    if(!p.config.model){
      const def=p.catalog.defaultModelName();
      return def?`默认模型 (${def})`:'默认模型';
    }
    return p.catalog.modelListSource().models.find(m=>m.id===p.config.model)?.label??p.config.model;
  };
  const effortSummary=()=>{
    const opts=p.catalog.options();
    if(p.config.effort)return formatEffortLabel(p.config.effort,opts,p.config.provider);
    const def=p.catalog.defaultEffortLabel();
    return def?`默认 · ${def}`:'默认';
  };
  const modelLabel=(m:AgentOption)=>p.fallbackModelShortName
    ? (m.label || formatModelShortName(m.id,p.config.provider))
    : m.label;

  function canDrillIntoEfforts(model:string|null):boolean{
    if(p.config.provider!=='codex')return true;
    const rowOpts=p.catalog.optionsFor(model);
    return !!rowOpts && rowOpts.efforts.length>0;
  }

  function selectProvider(provider:Provider){
    if(providerToggleDisabled() || provider===p.config.provider)return;
    hapticSelection();
    p.onChange({provider,model:null,effort:null});
  }

  function selectModel(model:string|null){
    if(p.disabled || model===p.config.model)return;
    hapticSelection();
    p.onChange(p.catalog.resolveModelChange(p.config,model));
  }

  function selectEffort(effort:string|null){
    if(p.disabled)return;
    if(effort===p.config.effort){
      if(p.layout==='drill')hapticSelection();
      return;
    }
    hapticSelection();
    p.onChange({...p.config,effort});
  }

  function defaultAlert(message:()=>string){
    return <If when={p.cardSections} else={<Text class={`${typeClass.caption} text-destructive`}>{message()}</Text>}>
      <View class={layoutSpace.cardPadMobile} style={mobileMinimalCardSurface({tone:'danger'})}>
        <Text class={`${typeClass.label} text-destructive`}>{message()}</Text>
      </View>
    </If>;
  }

  function refreshAction(){
    return <If when={!!p.onRefresh || !!p.catalog.entry()}>
      <Action
        size="sm"
        variant="ghost"
        touch={p.touch}
        leadingIcon={p.refreshIcon?'refresh':undefined}
        label="刷新"
        busyLabel="正在刷新"
        busy={p.refreshBusy??p.catalog.loading()}
        disabled={p.refreshDisabled??(p.onRefresh?(p.disabled || isOffline()):p.disabled)}
        hint={p.refreshHint}
        onPress={()=>{
          if(p.onRefresh)p.onRefresh();
          else p.catalog.refresh(true);
        }}/>
    </If>;
  }

  function optionRow(cfg:{
    active:()=>boolean;
    soft:()=>boolean;
    label:()=>string;
    subLabel?:()=>string;
    hint?:()=>string|undefined;
    tip?:()=>string|undefined;
    dimDisabled?:boolean;
    onPress:()=>void;
    trailing:JSX.Element;
  }){
    const sub=()=>cfg.subLabel?.()??'';
    return <Button
      disabled={p.disabled}
      selected={cfg.active()}
      accessibilityLabel={cfg.label()}
      accessibilityHint={cfg.hint?.()}
      tooltip={cfg.tip?tooltip(cfg.tip()):undefined}
      onPress={cfg.onPress}
      activeStyle={cfg.soft() && !p.disabled?pressScale():undefined}
      class={'flex-row items-center justify-between gap-2 '+(cfg.soft()?'px-3 py-1 rounded-lg ':'px-2 py-1 rounded-md ')+(cfg.dimDisabled && p.dimWhenDisabled?'disabled:opacity-50 ':'')+focusRingClass}
      classList={cfg.soft()
        ? {'bg-action-soft':cfg.active(),'active:bg-muted':!cfg.active()}
        : {'bg-accent':cfg.active(),'hover:bg-muted':!cfg.active()}}
      style={{minHeight:rowHeight(),...pressTransition()}}>
      <View class="flex-1 flex-row items-center gap-1" style={{minWidth:0}}>
        <Text
          style={{...rowTextStyle(),fontWeight:cfg.active()?600:400,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}
          classList={{'text-action-soft-foreground':cfg.soft() && cfg.active(),'text-foreground':!cfg.soft() || !cfg.active()}}>
          {cfg.label()}
        </Text>
        <If when={sub()}>{val=>
          <Text class={cfg.soft() && cfg.active()?'text-action-soft-foreground/80':'text-muted-foreground'}
            style={{...(cfg.soft()?typeScale.caption:typeScale.micro),flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {`(${val()})`}
          </Text>
        }</If>
      </View>
      {cfg.trailing}
    </Button>;
  }

  function modelRow(model:()=>string|null,label:()=>string,subLabel?:()=>string){
    const active=()=>model()===null?!p.config.model:p.config.model===model();
    const soft=()=>p.layout==='stacked' && p.softSurface;
    const sub=()=>subLabel?.()??'';
    return optionRow({
      active,
      soft,
      label,
      subLabel,
      dimDisabled:true,
      hint:()=>sub()?`默认模型 ${sub()}`:undefined,
      tip:()=>sub()?`${label()} (${sub()})`:label(),
      onPress:()=>selectModel(model()),
      trailing:<If when={active()}>
        <If when={p.showDesktopModelChevron && !soft()} else={
          <Glyph name="check" size={soft()?16:12} tone={soft()?'action-soft':'default'}/>
        }>
          <View accessible={false} class="flex-row items-center gap-1 shrink-0">
            <Glyph name="check" size={p.touch?15:12} tone="default"/>
            <Glyph name="chevronRight" size={p.touch?14:12} tone="muted"/>
          </View>
        </If>
      </If>
    });
  }

  function effortRow(effort:()=>string|null,label:()=>string,annotation?:()=>string){
    const active=()=>effort()===null?!p.config.effort:p.config.effort===effort();
    const soft=()=>p.layout==='drill';
    const note=()=>annotation?.()??'';
    return optionRow({
      active,
      soft,
      label,
      subLabel:annotation,
      dimDisabled:true,
      hint:()=>note()?`默认强度 ${note()}`:undefined,
      onPress:()=>selectEffort(effort()),
      trailing:<If when={active()}>
        <Glyph name="check" size={soft()?18:p.touch?15:12} tone={soft()?'action-soft':'default'}/>
      </If>
    });
  }

  function modelListContent(stacked:boolean){
    return <>
      {modelRow(()=>null,()=>'默认模型',p.catalog.defaultModelName)}
      <Each of={p.catalog.models()} key={m=>m.id}>
        {m=>modelRow(()=>m().id,()=>modelLabel(m()))}
      </Each>
      <If when={p.showModelsLoadingAndEmpty && p.catalog.modelsLoading()}>
        <View class={stacked?'flex-row items-center justify-center gap-2 px-3 py-3':'flex-row items-center gap-2 px-2 py-2'} accessibilityLiveRegion="polite">
          <Spinner size={stacked?14:12} tone="muted"/>
          <Text class={captionClass} style={{flexShrink:1}}>正在加载模型列表...</Text>
        </View>
      </If>
      <If when={p.showModelsLoadingAndEmpty && !p.catalog.modelsLoading() && p.catalog.models().length===0 && !isOffline() && !p.catalog.error()}>
        <View class={stacked?'px-3 py-2':'px-2 py-1'}>
          <Text class={captionClass}>暂无可选模型，可点击刷新</Text>
        </View>
      </If>
    </>;
  }

  function DrillSection(){
    let prevOpen=untracked(p.catalog.open);
    let prevProvider=untracked(()=>p.config.provider);
    const drillResetSeq=computed<number>((prev:number|undefined)=>{
      const current=prev??0;
      const isOpen=p.catalog.open();
      const retained=p.catalog.retained();
      const provider=p.config.provider;
      const reset=!retained || (isOpen && !prevOpen) || provider!==prevProvider;
      prevOpen=isOpen;
      prevProvider=provider;
      return reset?current+1:current;
    });
    const drillLevel=linkedSignal<'models'|'efforts'>(()=>{
      void drillResetSeq();
      return 'models';
    });

    function selectDrillModel(model:string|null){
      if(p.disabled)return;
      const changed=model!==p.config.model;
      hapticSelection();
      batch(()=>{
        if(changed)p.onChange(p.catalog.resolveModelChange(p.config,model));
        if(canDrillIntoEfforts(model))drillLevel.set('efforts');
      });
    }

    function drillModelRow(model:()=>string|null,label:()=>string,subLabel?:()=>string){
      const active=()=>model()===null?!p.config.model:p.config.model===model();
      const drillable=()=>canDrillIntoEfforts(model());
      return optionRow({
        active,
        soft:()=>true,
        label,
        subLabel,
        hint:()=>active()?`当前推理强度 ${effortSummary()}`:undefined,
        onPress:()=>selectDrillModel(model()),
        trailing:<View class="flex-row items-center gap-2 shrink-0">
          <If when={active()}>
            <>
              <Text class="text-action-soft-foreground/80" style={{...typeScale.caption,fontWeight:500}}>
                {effortSummary()}
              </Text>
              <Glyph name="check" size={18} tone="action-soft"/>
            </>
          </If>
          <If when={drillable()}>
            <View accessible={false} testID={(p.testIDs?.modelChevronPrefix??'agent-model-chevron-')+(model()??'default')} class="shrink-0">
              <Glyph name="chevronRight" size={16} tone={active()?'action-soft':'muted'}/>
            </View>
          </If>
        </View>
      });
    }

    return <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`} style={mobileMinimalCardSurface()}>
      <If when={drillLevel()==='efforts'} else={<>
        <View class="flex-row items-center justify-between gap-2">
          <Text class={sectionLabelClass()} style={sectionLabelStyle()}>模型与推理强度</Text>
          {refreshAction()}
        </View>
        <If when={p.showInputModalities?p.catalog.inputs():undefined}>
          {value=><Text class={captionClass}>{`支持输入 ${value()}`}</Text>}
        </If>
        <View testID={p.testIDs?.mobileModels} class="rounded-xl bg-background/55 border border-border/60 overflow-hidden"
          style={{minHeight:modelListMinHeight()}}>
          <AppScroll style={{maxHeight:sheetListMaxHeight()}}>
            <View class="p-1 gap-1">
              {drillModelRow(()=>null,()=>'默认模型',p.catalog.defaultModelName)}
              <Each of={p.catalog.models()} key={m=>m.id}>
                {m=>drillModelRow(()=>m().id,()=>modelLabel(m()))}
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
                  {(()=>{
                    const modalities=p.showInputModalities?p.catalog.inputs():undefined;
                    return modalities?`推理强度 · 支持输入 ${modalities}`:'推理强度';
                  })()}
                </Text>
              </View>
            </View>
            {refreshAction()}
          </View>
          <View testID={p.testIDs?.mobileEfforts} class="rounded-xl bg-background/55 border border-border/60 overflow-hidden"
            style={{minHeight:modelListMinHeight()}}>
            <AppScroll style={{maxHeight:sheetListMaxHeight()}}>
              <View class="p-1 gap-1">
                {effortListContent()}
              </View>
            </AppScroll>
          </View>
        </>
      </If>
    </View>;
  }

  function effortPill(effort:()=>string|null,label:()=>string,annotation?:()=>string){
    const active=()=>effort()===null?!p.config.effort:p.config.effort===effort();
    const note=()=>annotation?.()??'';
    const text=()=>note()?`${label()} (${note()})`:label();
    return <Button
      disabled={p.disabled}
      selected={active()}
      accessibilityLabel={text()}
      onPress={()=>selectEffort(effort())}
      activeStyle={p.disabled?undefined:pressScale()}
      class={'flex-row items-center gap-1.5 px-3 py-1 rounded-lg border disabled:opacity-50 '+focusRingClass}
      classList={p.softSurface
        ? {
            'bg-action-soft border-action-soft-foreground/50':active(),
            'bg-background/60 border-border active:bg-muted':!active()
          }
        : {
            'bg-accent border-primary/45':active(),
            'bg-sidebar/40 border-border/70 hover:bg-muted':!active()
          }}
      style={{minHeight:p.touch?(mobileTouchSize()??40):30,...pressTransition()}}>
      <Text
        classList={p.softSurface
          ? {'text-action-soft-foreground':active(),'text-foreground':!active()}
          : {'text-foreground':true}}
        style={{...(p.softSurface?typeScale.label:typeScale.caption),fontWeight:active()?600:500}}>
        {text()}
      </Text>
      <If when={active()}>
        <Glyph name="check" size={p.softSurface?14:12} tone={p.softSurface?'action-soft':'default'}/>
      </If>
    </Button>;
  }

  function effortListContent(){
    const drill=()=>p.layout==='drill';
    return <If when={p.catalog.effortsLoading()} else={<>
      {effortRow(()=>null,()=>'默认',p.catalog.defaultEffortLabel)}
      <Each of={p.catalog.effortItems()} key={e=>e.id}>
        {e=>effortRow(()=>e().id,()=>formatEffortLabel(e().id,p.catalog.options(),p.config.provider))}
      </Each>
      <If when={p.catalog.options()?.efforts.length===0}>
        <View class={drill()?'px-3 py-2':'px-2 py-1'}>
          <Text class={captionClass}>该模型无额外推理强度</Text>
        </View>
      </If>
    </>}>
      <View class={drill()?'flex-row items-center justify-center gap-2 px-3 py-4':'flex-row items-center gap-2 px-2 py-3'}
        style={drill()?{minHeight:modelListMinHeight()}:undefined}
        accessibilityLiveRegion="polite">
        <Spinner size={drill()?16:12} tone="muted"/>
        <Text class={drill()?`${typeClass.label} text-muted-foreground`:captionClass} style={{flexShrink:1}}>正在加载推理强度...</Text>
      </View>
    </If>;
  }

  const rootClass=()=>p.class??(p.cardSections?layoutSpace.cardGap:p.touch?layoutSpace.sectionGapMobile:layoutSpace.inlineGap);
  const providerSectionClass=()=>p.cardSections
    ? `${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`
    : (p.softSurface || (p.touch && p.compactTouchProviderHeader))?layoutSpace.inlineGap:layoutSpace.tightGap;
  const providerIconSize=()=>p.providerIconSize??(p.touch?18:16);

  return <View testID={p.testID} class={rootClass()}>
    <View class={providerSectionClass()} style={p.cardSections?mobileMinimalCardSurface():undefined}>
      <If when={showProviderText()} else={
        <View class="flex-row items-center justify-between">
          <Text class={sectionLabelClass()} style={sectionLabelStyle()}>代理引擎</Text>
          <Text class={p.touch?`${typeClass.label} text-foreground`:captionClass}>{providerLabels[p.config.provider]}</Text>
        </View>
      }>
        <Text class={sectionLabelClass()} style={sectionLabelStyle()}>代理引擎</Text>
      </If>
      <ToggleGroup axis="horizontal" disabled={providerToggleDisabled()} accessibilityLabel={p.providerAccessibilityLabel??'代理引擎'}
        class={p.softSurface?'flex-row gap-2':'flex-row gap-1 p-1 rounded-lg bg-muted/75'}>
        <Each of={AGENT_PROVIDERS} key={item=>item}>
          {item=>{
            const active=()=>p.config.provider===item();
            return <Toggle
              pressed={active()}
              disabled={providerToggleDisabled()}
              accessibilityLabel={providerLabels[item()]}
              tooltip={tooltip(providerLabels[item()])}
              onChange={e=>{if(e.pressed)selectProvider(item());}}
              class={'flex-1 flex-row gap-2 items-center justify-center px-2 py-1 '+(p.softSurface?'rounded-[10px] border ':'rounded-[7px] ')+(p.dimWhenDisabled?'disabled:opacity-50 ':'')+focusRingClass}
              classList={p.softSurface
                ? {
                    'bg-action-soft border-action-soft-foreground/50':active(),
                    'bg-background/60 border-border':!active(),
                    'disabled:opacity-50':!active() && !p.dimWhenDisabled
                  }
                : {'bg-card':active(),'hover:bg-card/50':!active()}}
              style={{minWidth:0,minHeight:rowHeight(),...(!p.softSurface && active()?{boxShadow:softShadow()}:{}),...pressTransition()}}>
              <ProviderGlyph provider={item()} size={providerIconSize()} tone={active()?(p.softSurface?'action-soft':'default'):'muted'}/>
              <If when={showProviderText()}>
                <Text class={active()?(p.softSurface?'text-action-soft-foreground':'text-foreground'):'text-muted-foreground'}
                  style={{...typeScale.label,fontWeight:active()?600:500,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {providerLabels[item()]}
                </Text>
              </If>
            </Toggle>;
          }}
        </Each>
      </ToggleGroup>
    </View>

    <If when={isOffline()?'':p.catalog.error()}>
      {message=>p.renderAlert
        ? p.renderAlert(p.testIDs?.catalogError??'',message)
        : defaultAlert(message)}
    </If>
    <If when={p.catalog.warning()}>
      {message=>p.renderAlert
        ? p.renderAlert(p.testIDs?.unavailable??'',message)
        : defaultAlert(message)}
    </If>

    <If when={p.layout==='cascade'}>
      <View class={p.touch && p.compactTouchProviderHeader?layoutSpace.inlineGap:layoutSpace.tightGap}>
        <View class="flex-row items-center justify-between gap-2">
          <Text class={sectionLabelClass()} style={sectionLabelStyle()}>模型与推理强度</Text>
          {refreshAction()}
        </View>
        <View testID={p.testIDs?.cascadePanel} class="flex-row rounded-lg border border-border/80 bg-sidebar/55 overflow-hidden"
          style={{minHeight:p.cascadeMinHeight??132}}>
          <View testID={p.testIDs?.cascadeModels} class="border-r border-border/70" style={{flex:p.cascadeModelFlex??1.25,minWidth:0}}>
            <View class="px-2 py-1 border-b border-border/60 bg-sidebar/70">
              <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>模型</Text>
            </View>
            <AppScroll style={{maxHeight:p.cascadeMaxHeight??196}}>
              <View class="p-1 gap-1">
                {modelListContent(false)}
              </View>
            </AppScroll>
          </View>
          <View testID={p.testIDs?.cascadeEfforts} style={{flex:1,minWidth:0}}>
            <View class="px-2 py-1 border-b border-border/60 bg-sidebar/70">
              <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>推理强度</Text>
            </View>
            <AppScroll style={{maxHeight:p.cascadeMaxHeight??196}}>
              <View class="p-1 gap-1">
                {effortListContent()}
              </View>
            </AppScroll>
          </View>
        </View>
        <If when={p.showInputModalities?p.catalog.inputs():undefined}>
          {value=><Text class={captionClass}>{`支持输入 ${value()}`}</Text>}
        </If>
      </View>
    </If>

    <If when={p.layout==='drill'}>
      <DrillSection/>
    </If>

    <If when={p.layout==='stacked'}>
      <View class="gap-3">
        <View class="gap-2">
          <View class="flex-row items-center justify-between gap-2">
            <Text class={sectionLabelClass()} style={sectionLabelStyle()}>可用模型</Text>
            {refreshAction()}
          </View>
          <View testID={p.testIDs?.mobileModels}
            class="rounded-xl bg-background/55 border border-border/60 overflow-hidden">
            <AppScroll style={{maxHeight:p.stackedModelMaxHeight??204}}>
              <View class="p-1 gap-1">
                {modelListContent(true)}
              </View>
            </AppScroll>
          </View>
        </View>

        <View testID={p.testIDs?.mobileEfforts} class="gap-2">
          <Text class={sectionLabelClass()} style={sectionLabelStyle()}>推理强度</Text>
          <If when={p.catalog.effortsLoading()} else={<>
            <View class="flex-row flex-wrap gap-2">
              {effortPill(()=>null,()=>'默认',p.catalog.defaultEffortLabel)}
              <Each of={p.catalog.effortItems()} key={e=>e.id}>
                {e=>effortPill(()=>e().id,()=>formatEffortLabel(e().id,p.catalog.options(),p.config.provider))}
              </Each>
            </View>
            <If when={p.catalog.options()?.efforts.length===0}>
              <Text class={captionClass}>该模型无额外推理强度</Text>
            </If>
          </>}>
            <View class="flex-row items-center gap-2 py-1" accessibilityLiveRegion="polite">
              <Spinner size={14} tone="muted"/>
              <Text class={captionClass} style={{flexShrink:1}}>正在加载推理强度...</Text>
            </View>
          </If>
        </View>
      </View>
    </If>
  </View>;
}
