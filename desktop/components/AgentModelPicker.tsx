import {batch,cleanup,computed,effect,keymap,linkedSignal,platform,reduceMotion,signal,Text,untracked,View,windowSize,type JSX,type ViewRef} from 'nsh';
import {Button,Toggle,ToggleGroup,type CommandItem} from 'nsh/base';
import {
  Action,AppScroll,Command,EmptyState,Glyph,IconButton,ProviderGlyph,Spinner,type CommandRef,
  captionClass,chatType,color,createDelayedReveal,focusRingClass,hapticSelection,layoutSpace,mobileMinimalCardSurface,
  mobileTouchSize,motion,pressScale,pressTransition,softShadow,space,springCurve,textScale,tooltip,typeClass,typeScale
} from '../../shared/ui';
import {
  modelOptions,unavailableOption,
  type AgentCatalog,type AgentConfig,type AgentOption,type AgentOptions,type Provider
} from '../../shared/agents';
import type {RepoStore} from '../store/repoStore';

export const AGENT_PROVIDERS:readonly Provider[]=['codex','antigravity'];
export const providerLabels={codex:'Codex',antigravity:'Antigravity'} satisfies Record<Provider,string>;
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

const sessionEfforts:Record<string,string>={
  None:'无',Minimal:'极低',Low:'低',Medium:'中',High:'高',XHigh:'极高',Max:'最高',Ultra:'超高'
};
export function sessionEffortLabel(effort:string){
  const name=matchEffortName(effort);
  return name?sessionEfforts[name]:effort;
}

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

  const loading=()=>Boolean(entry()?.loading());
  const error=()=>entry()?.error()??'';

  let cachedOptionsKey='';
  let cachedOptionsValue:AgentOptions|null=null;
  const options=computed<AgentOptions|null>(()=>{
    const provider=selectedProvider();
    if(!hasConfig() || !isRetained() || !provider){
      cachedOptionsKey='';
      cachedOptionsValue=null;
      return null;
    }
    const scope=opts.cacheScopeKey?.()??'';
    const model=selectedModel();
    const key=`${scope}\0${opts.root()}\0${provider}\0${model??''}`;
    if(key!==cachedOptionsKey){
      cachedOptionsKey=key;
      cachedOptionsValue=null;
    }
    const current=optionsFor(model);
    if(current){
      cachedOptionsValue=current;
      return current;
    }
    if(loading() && cachedOptionsValue){
      return cachedOptionsValue;
    }
    cachedOptionsValue=null;
    return null;
  });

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
  layout:'cascade'|'drill'|'stacked'|'session';
  sessionContext?:{role:'主代理'|'子代理'|'审查员';onBrowse:()=>void;busy:boolean};
  onModelRef?:(view:ViewRef)=>void;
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
  refreshSize?:'sm'|'md';
  refreshBusy?:boolean;
  refreshDisabled?:boolean;
  refreshHint?:string;
  onRefresh?:()=>void;
  renderAlert?:(testID:string,message:()=>string)=>JSX.Element;
  testIDs?:AgentModelPickerTestIDs;
  onChange:(config:AgentConfig)=>void;
}

export function SessionModelList(p:{
  catalog:AgentModelCatalogState;
  config:AgentConfig|null;
  provider:Provider;
  providerDisabled:boolean;
  disabled:boolean;
  canInherit:boolean;
  query:string|null;
  onQuery:(value:string|null)=>void;
  onBack:()=>void;
  onProvider:(provider:Provider)=>void;
  onSelect:(config:AgentConfig|null)=>void;
}){
  const touch=!platform.desktop;
  const narrow=()=>windowSize().width<=360;
  const searching=computed(()=>p.query!==null);
  const hasQuery=computed(()=>!!p.query?.trim());
  const current=()=>p.config?.provider===p.provider;
  const alert=()=>p.catalog.error() || (current()?p.catalog.warning():'');
  const showModelsLoading=createDelayedReveal(()=>p.catalog.modelsLoading());
  const modelId=(id:string)=>id==='default'?null:id.slice('model:'.length);
  const items=computed(()=>{
    const disabled=p.disabled;
    const list:CommandItem[]=[];
    if(p.canInherit && !hasQuery()){
      list.push({id:'inherit',label:'沿用主代理',checked:!p.config,disabled});
    }
    list.push({id:'default',label:'默认模型',keywords:[p.catalog.defaultModelName()],
      checked:current() && p.config?.model===null,disabled});
    for(const m of p.catalog.models()){
      if(m.id==='default')continue;
      list.push({id:'model:'+m.id,label:m.label || m.id,keywords:[m.id],
        checked:current() && p.config?.model===m.id,disabled});
    }
    return list;
  });
  let command:CommandRef|undefined;
  const focused=signal(false);
  const composing=linkedSignal(()=>{
    void searching();
    return false;
  });
  effect(()=>{
    if(!p.catalog.open() || !focused() || composing())return;
    if(!searching())return keymap.bind('/',()=>p.onQuery(''),{when:'notEditing'});
    // Command normally clears a nonempty query before cancelling.
    return keymap.bind('escape',()=>p.onQuery(null),{when:'always',overFocused:true});
  });
  effect(()=>{
    const search=searching();
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled || !p.catalog.open())return;
      command?.focus();
      const selected=!search && items().find(item=>item.checked && !item.disabled);
      if(selected)command?.highlight(selected.id);
    });
    return ()=>{cancelled=true;};
  });

  function choose(id:string){
    if(p.disabled)return;
    hapticSelection();
    if(id==='inherit'){
      p.onSelect(null);
      return;
    }
    const model=modelId(id);
    const base=current()?p.config:null;
    if(base && base.model===model){
      p.onSelect(base);
      return;
    }
    p.onSelect(p.catalog.resolveModelChange(base??{provider:p.provider,model:null,effort:null},model));
  }

  return <View style={{minHeight:0,flexShrink:1}}
    onFocusIn={()=>focused.set(true)} onFocusOut={()=>focused.set(false)}>
    <View class="flex-row items-center gap-1 mb-2" style={{minWidth:0}}>
      <ToggleGroup axis="horizontal" accessibilityLabel="模型供应商" disabled={p.disabled || p.providerDisabled}
        class="flex-row gap-1" style={{minWidth:0,flexShrink:1}}>
        <Each of={AGENT_PROVIDERS} key={item=>item}>
          {item=>{
            const active=()=>p.provider===item();
            return <If when={active() || !p.providerDisabled}>
              <Toggle pressed={active()} accessibilityLabel={providerLabels[item()]}
                class={'flex-row items-center gap-2 rounded-lg '+focusRingClass}
                classList={{'bg-muted':active(),'hover:bg-muted/65 active:bg-accent':!active()}}
                style={{minHeight:mobileTouchSize()??32,minWidth:0,flexShrink:1,paddingHorizontal:narrow()?space.sm:space.md}}
                onChange={e=>{if(e.pressed){hapticSelection();p.onProvider(item());}}}>
                <ProviderGlyph provider={item()} size={16} tone={active()?'default':'muted'}/>
                <Text class={active()?'text-foreground':'text-muted-foreground'}
                  style={{...typeScale.label,fontWeight:active()?600:500,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {providerLabels[item()]}
                </Text>
              </Toggle>
            </If>;
          }}
        </Each>
      </ToggleGroup>
      <View class="flex-1"/>
      <IconButton icon="search" size="md" touch={touch} label="搜索当前供应商模型"
        expanded={searching()} onPress={()=>p.onQuery(searching()?null:'')}/>
    </View>
    <Command ref={ref=>{command=ref;}} items={items()} accessibilityLabel="模型列表"
      searchable={searching()} query={p.query??''} onQueryChange={e=>p.onQuery(e.query)}
      onCompositionChange={e=>composing.set(e.composing)}
      searchAccessibilityLabel="搜索模型" placeholder="搜索模型"
      onSelect={e=>choose(e.id)} onCancel={()=>searching()?p.onQuery(null):p.onBack()}
      loading={p.catalog.modelsLoading()} style={{minHeight:0,flexShrink:1}}
      searchBarClass="flex-row items-center gap-2 rounded-lg bg-background pl-3 pr-1 mb-2"
      searchPrefix={<Glyph name="search" size={16} tone="muted"/>}
      searchSuffix={<IconButton icon="close" size="md" touch={touch} label="收起搜索" onPress={()=>p.onQuery(null)}/>}
      searchClass="flex-1 bg-transparent text-foreground placeholder:text-muted-foreground"
      searchStyle={{...(touch?typeScale.body:typeScale.label),minWidth:0,minHeight:mobileTouchSize()??34,placeholderColor:color.muted}}
      listStyle={{minHeight:0,flexShrink:1,maxHeight:windowSize().height*0.6}}
      itemClass="justify-center rounded-lg hover:bg-muted focus:bg-muted active:bg-muted checked:bg-accent disabled:opacity-50"
      empty={<If when={!alert()}>
        <EmptyState compact title="未找到匹配的模型"
          description={hasQuery()?'换个关键词，或清空搜索查看全部模型。':undefined}
          actionLabel={hasQuery()?'清空搜索':undefined}
          onAction={hasQuery()?()=>p.onQuery(''):undefined}/>
      </If>}
      renderItem={entry=>{
        const inherit=entry.id==='inherit';
        const isDefault=entry.id==='default';
        const hint=()=>{
          if(inherit)return;
          const inputs=p.provider==='codex'
            ? p.catalog.optionsFor(modelId(entry.id))?.inputModalities?.map(input=>inputNames[input]??input).join('、')
            : entry.checked?p.catalog.inputs():undefined;
          return inputs?'支持输入 '+inputs:undefined;
        };
        return <View class="flex-row items-center gap-2 px-3" style={{minHeight:mobileTouchSize()??36}}
          accessibilityHint={hint()} tooltip={tooltip(hint()?entry.label+'，'+hint():entry.label)}>
          <Text class="text-foreground" style={{...(touch?typeScale.heading:typeScale.label),fontWeight:entry.checked?600:500,
            flexShrink:isDefault?0:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {entry.label}
          </Text>
          <If when={isDefault && p.catalog.defaultModelName()}>
            <Text class={captionClass} style={{flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {p.catalog.defaultModelName()}
            </Text>
          </If>
          <View class="flex-1"/>
          <If when={entry.checked}><Glyph name="check" size={16} tone="action-soft"/></If>
        </View>;
      }}/>
    <If when={showModelsLoading()}>
      <View class="flex-row items-center justify-center gap-2 py-3" accessibilityLiveRegion="polite">
        <Spinner size={14} tone="muted"/>
        <Text class={captionClass}>正在加载模型</Text>
      </View>
    </If>
    <If when={alert()}>
      {msg=><Text accessibilityLiveRegion="polite" class={`px-3 py-2 ${typeClass.caption} text-destructive`}>{msg()}</Text>}
    </If>
    <If when={!p.catalog.modelsLoading() && !alert() && !hasQuery() && !p.catalog.models().length}>
      <EmptyState compact title="暂无可选模型"
        description={p.catalog.offline()?'离线时无法读取模型列表。':'刷新目录以重新读取可用模型。'}
        actionLabel={!p.catalog.offline()?'刷新模型':undefined}
        actionBusy={p.catalog.loading()}
        actionDisabled={p.disabled}
        onAction={()=>p.catalog.refresh(true)}/>
    </If>
    <If when={current() && !hasQuery() && p.catalog.inputs()}>
      {inputs=><Text class={`px-3 pt-2 ${captionClass}`}>{'当前模型支持输入 '+inputs()}</Text>}
    </If>
  </View>;
}

/** Shared provider, model, and reasoning-effort selector. */
export function AgentModelPicker(p:AgentModelPickerProps){
  const isOffline=()=>p.catalog.offline();
  const showModelsLoading=createDelayedReveal(()=>p.catalog.modelsLoading());
  const showEffortsLoading=createDelayedReveal(()=>p.catalog.effortsLoading());
  const refreshLoading=()=>Boolean(p.refreshBusy??p.catalog.loading());
  const showRefreshBusy=createDelayedReveal(()=>refreshLoading() && !p.catalog.modelsLoading() && !p.catalog.effortsLoading());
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

  const defaultModelTitle=()=>{
    const def=p.catalog.defaultModelName();
    return def?`默认模型 (${def})`:'默认模型';
  };
  const activeModelTitle=()=>{
    if(!p.config.model)return defaultModelTitle();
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
    return <If when={p.cardSections} else={<Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>{message()}</Text>}>
      <View class={layoutSpace.cardPadMobile} style={mobileMinimalCardSurface({tone:'danger'})}>
        <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>{message()}</Text>
      </View>
    </If>;
  }

  function refreshAction(){
    return <If when={!!p.onRefresh || !!p.catalog.entry()}>
      <Action
        size={p.refreshSize??'sm'}
        variant="ghost"
        touch={p.touch}
        leadingIcon={p.refreshIcon?'refresh':undefined}
        label="刷新"
        busyLabel="正在刷新"
        busy={showRefreshBusy()}
        disabled={(p.refreshDisabled??(p.onRefresh?(p.disabled || isOffline()):p.disabled)) || refreshLoading()}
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
      <If when={p.showModelsLoadingAndEmpty && showModelsLoading()}>
        <View class={stacked?'flex-row items-center justify-center gap-2 px-3 py-3':'flex-row items-center gap-2 px-2 py-2'} accessibilityLiveRegion="polite">
          <Spinner size={stacked?14:12} tone="muted"/>
          <Text class={captionClass} style={{flexShrink:1}}>正在加载模型</Text>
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
        <View testID={p.testIDs?.mobileModels} class="overflow-hidden"
          style={{...mobileMinimalCardSurface({tone:'muted',radius:14,shadow:false}),minHeight:modelListMinHeight()}}>
          <AppScroll style={{maxHeight:sheetListMaxHeight()}}>
            <View class="p-1 gap-1">
              {drillModelRow(()=>null,()=>'默认模型',p.catalog.defaultModelName)}
              <Each of={p.catalog.models()} key={m=>m.id}>
                {m=>drillModelRow(()=>m().id,()=>modelLabel(m()))}
              </Each>
              <If when={p.showModelsLoadingAndEmpty && showModelsLoading()}>
                <View class="flex-row items-center justify-center gap-2 px-3 py-3" accessibilityLiveRegion="polite">
                  <Spinner size={14} tone="muted"/>
                  <Text class={captionClass} style={{flexShrink:1}}>正在加载模型</Text>
                </View>
              </If>
            </View>
          </AppScroll>
        </View>
      </>}>
        <>
          <View class="flex-row items-center justify-between gap-2">
            <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
              <IconButton icon="back" label="返回模型列表" size="sm" touch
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
          <View testID={p.testIDs?.mobileEfforts} class="overflow-hidden"
            style={{...mobileMinimalCardSurface({tone:'muted',radius:14,shadow:false}),minHeight:modelListMinHeight()}}>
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
      class={'flex-row items-center gap-2 px-3 py-1 rounded-lg border disabled:opacity-50 '+focusRingClass}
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
      <If when={showEffortsLoading()}>
        <View class={drill()?'flex-row items-center justify-center gap-2 px-3 py-4':'flex-row items-center gap-2 px-2 py-3'}
          style={drill()?{minHeight:modelListMinHeight()}:undefined}
          accessibilityLiveRegion="polite">
          <Spinner size={drill()?16:12} tone="muted"/>
          <Text class={drill()?`${typeClass.label} text-muted-foreground`:captionClass} style={{flexShrink:1}}>正在加载推理强度</Text>
        </View>
      </If>
    </If>;
  }

  function SessionSection(){
    const role=()=>p.sessionContext?.role??'主代理';
    const title=()=>{
      if(p.config.model)return activeModelTitle() || p.config.model;
      const name=p.catalog.defaultModelName();
      return name?`默认 · ${name}`:'默认模型';
    };
    const titleHint=()=>{
      const inputs=p.showInputModalities?p.catalog.inputs():undefined;
      return `${providerLabels[p.config.provider]} / ${title()}${inputs?'，支持输入 '+inputs:''}`;
    };
    const efforts=computed(()=>p.catalog.effortItems().filter(e=>e.id!=='default'));

    function EffortTrack(){
      const width=signal(0);
      const count=()=>efforts().length;
      const slot=()=>width()/Math.max(1,count());
      const selected=()=>efforts().findIndex(e=>e.id===(p.config.effort??p.catalog.options()?.defaultEffort));
      const drag=linkedSignal<number|null>(()=>{
        void efforts();
        void p.config;
        void p.catalog.open();
        void p.disabled;
        return null;
      });
      const position=()=>drag()??selected();
      const buttons:ViewRef[]=[];
      function chooseIndex(index:number){
        if(p.disabled || !p.catalog.open() || !efforts()[index])return;
        buttons[index]?.focus();
        selectEffort(efforts()[index].id);
      }
      function moveKey(key:string,index:number){
        const n=count();
        switch(key){
          case 'Home':chooseIndex(0);break;
          case 'End':chooseIndex(n-1);break;
          case 'ArrowLeft':case 'ArrowUp':chooseIndex((index+n-1)%n);break;
          case 'ArrowRight':case 'ArrowDown':chooseIndex((index+1)%n);break;
        }
      }
      return <View class="p-[3px] rounded-[11px] bg-control-track/75"
        style={{width:count()===1?Math.round(80*textScale()):'100%',maxWidth:'100%',opacity:p.disabled?0.5:1}}>
        <View class="flex-row" role="radiogroup" accessibilityLabel={role()+'推理强度'}
          onLayout={e=>{
            const w=e.bounds.size.width;
            if(w>0 && Math.abs(w-untracked(width))>0.5)width.set(w);
          }}>
          <View class="absolute top-0 bottom-0 left-0 rounded-lg bg-control-thumb" accessible={false}
            style={{
              pointerEvents:'none',width:slot(),opacity:position()<0?0:1,
              transform:[{translateX:Math.max(0,position())*slot()}],
              ...(!reduceMotion() && drag()===null?{
                transitionProperty:'transform',transitionTimingFunction:springCurve,transitionDuration:motion.base
              }:{}),
              boxShadow:[
                {x:0,y:1,blur:drag()===null?3:6,color:color.shadowSoft},
                {x:0,y:0,blur:1,color:color.surfaceHairline},
                {x:0,y:1,blur:0,color:color.surfaceHighlight,inset:true}
              ]
            }}/>
          <Each of={efforts()} key="index">
            {(item,index)=>{
              const active=()=>Math.round(position())===index();
              const label=()=>matchEffortName(item().id)?sessionEffortLabel(item().id):item().label || item().id;
              let startX=0;
              const offset=(x:number)=>Math.max(0,Math.min(count()-1,index()+(x-startX)/slot()));
              return <View class="flex-1" style={{minWidth:0}}
                captureKeys={['left','right','up','down','home','end']}
                onKeyDown={e=>moveKey(e.key,index())}
                onMoveShouldSetResponderCapture={(e,g)=>{
                  if(p.disabled || count()<2 || !slot() || g.numberActiveTouches>1)return false;
                  if(Math.abs(g.dx)<4 || Math.abs(g.dx)<=Math.abs(g.dy))return false;
                  startX=e.pageX-g.dx;
                  return true;
                }}
                onResponderGrant={e=>{drag.set(offset(e.pageX));return true;}}
                onResponderMove={e=>{if(drag()!==null)drag.set(e.touches.length>1?null:offset(e.pageX));}}
                onResponderTerminate={()=>drag.set(null)}
                onTouchCancel={()=>drag.set(null)}
                onResponderRelease={e=>{
                  if(drag()===null)return;
                  const next=Math.round(offset(e.pageX));
                  batch(()=>{drag.set(null);chooseIndex(next);});
                }}>
                <If when={index()>0 && drag()===null && !active() && selected()!==index()-1}>
                  <View class="absolute left-0 bg-muted-foreground/25" style={{width:1,top:'26%',bottom:'26%',pointerEvents:'none'}}/>
                </If>
                <Button ref={view=>{buttons[index()]=view;}} disabled={p.disabled} role="radio"
                  accessibilityLabel={label()} accessibilityState={{checked:selected()===index()}}
                  hitSlop={p.touch?{top:3,bottom:3,left:0,right:0}:undefined}
                  onPress={()=>chooseIndex(index())}
                  class={'items-center justify-center rounded-lg '+focusRingClass}
                  style={{minHeight:p.touch?(mobileTouchSize()??44)-6:28}}>
                  <Text class={active()?'text-foreground':'text-muted-foreground'}
                    style={{...typeScale.label,fontWeight:active()?600:500,maxWidth:'100%',numberOfLines:1,textOverflow:'ellipsis'}}>
                    {label()}
                  </Text>
                </Button>
              </View>;
            }}
          </Each>
        </View>
      </View>;
    }

    return <View class={p.touch?'':'gap-2'}>
      <View class="flex-row items-center justify-between gap-2">
        <Button ref={p.onModelRef} disabled={p.disabled}
          accessibilityLabel={`${role()}，${providerLabels[p.config.provider]}，${title()}，切换模型`}
          tooltip={tooltip(titleHint())}
          onPress={p.sessionContext?.onBrowse}
          class={'flex-row items-center gap-2 rounded-lg px-2 py-1 hover:bg-muted active:bg-muted disabled:opacity-50 '+focusRingClass}
          style={{marginLeft:-8,minWidth:0,flexShrink:1,minHeight:p.touch?rowHeight():32,...pressTransition()}}>
          <ProviderGlyph provider={p.config.provider} size={18} tone="default"/>
          <Text class="text-foreground"
            style={{...typeScale.title,
              minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
            {title()}
          </Text>
          <Glyph name="chevronDown" size={14} tone="muted"/>
        </Button>
        <If when={p.sessionContext?.busy} else={
          <Text class={`${captionClass} shrink-0`}>{role()==='主代理'?'主代理':'独立配置'}</Text>
        }>
          <View class="flex-row items-center gap-1 shrink-0" accessibilityLiveRegion="polite">
            <Spinner size={12} tone="muted"/>
            <Text class={captionClass}>正在保存</Text>
          </View>
        </If>
      </View>
      <If when={showEffortsLoading()}>
        <View class="flex-row items-center gap-2" accessibilityLiveRegion="polite">
          <Spinner size={12} tone="muted"/>
          <Text class={captionClass}>正在加载推理强度</Text>
        </View>
      </If>
      <If when={efforts().length>0}>
        <View class={p.touch?'':'gap-1'}>
          <View class="flex-row items-center justify-between gap-2" style={{minHeight:rowHeight()}}>
            <Text class={`${typeClass.label} text-muted-foreground`}>推理强度</Text>
            <If when={p.config.effort!==null} else={<Text class={captionClass}>默认</Text>}>
              <Button disabled={p.disabled} accessibilityLabel="恢复默认推理强度" onPress={()=>selectEffort(null)}
                activeStyle={p.disabled?undefined:pressScale()}
                class={'flex-row items-center gap-1 px-2 rounded-lg hover:bg-muted active:bg-accent disabled:opacity-50 '+focusRingClass}
                style={{marginRight:-8,minHeight:rowHeight(),...pressTransition()}}>
                <Glyph name="reuse" size={14} tone="muted"/>
                <Text class="text-muted-foreground" style={{...(p.touch?typeScale.label:typeScale.caption),fontWeight:500}}>恢复默认</Text>
              </Button>
            </If>
          </View>
          <EffortTrack/>
        </View>
      </If>
    </View>;
  }

  const rootClass=()=>p.class??(p.cardSections?layoutSpace.cardGap:p.touch?layoutSpace.sectionGapMobile:layoutSpace.inlineGap);
  const providerSectionClass=()=>p.cardSections
    ? `${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`
    : (p.softSurface || (p.touch && p.compactTouchProviderHeader))?layoutSpace.inlineGap:layoutSpace.tightGap;
  const providerIconSize=()=>p.providerIconSize??(p.touch?18:16);

  function ProviderSection(){
    return <View class={providerSectionClass()} style={p.cardSections?mobileMinimalCardSurface():undefined}>
      <If when={showProviderText()} else={
        <View class="flex-row items-center justify-between">
          <Text class={sectionLabelClass()} style={sectionLabelStyle()}>代理引擎</Text>
          <Text class={p.touch?`${typeClass.label} text-foreground`:captionClass}>{providerLabels[p.config.provider]}</Text>
        </View>
      }>
        <Text class={sectionLabelClass()} style={sectionLabelStyle()}>代理引擎</Text>
      </If>
      <ToggleGroup axis="horizontal" disabled={providerToggleDisabled()} accessibilityLabel={p.providerAccessibilityLabel??'代理引擎'}
        class={p.softSurface?'flex-row gap-2':'flex-row gap-1 p-[3px] rounded-[11px] bg-muted/75'}>
        <Each of={AGENT_PROVIDERS} key={item=>item}>
          {item=>{
            const active=()=>p.config.provider===item();
            return <Toggle
              pressed={active()}
              disabled={providerToggleDisabled()}
              accessibilityLabel={providerLabels[item()]}
              tooltip={!showProviderText()?tooltip(providerLabels[item()]):undefined}
              onChange={e=>{if(e.pressed)selectProvider(item());}}
              class={'flex-1 flex-row gap-2 items-center justify-center px-2 py-1 '+(p.softSurface?'rounded-[10px] border ':'rounded-lg ')+(p.dimWhenDisabled?'disabled:opacity-50 ':'')+focusRingClass}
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
    </View>;
  }

  return <View testID={p.testID} class={rootClass()}>
    <If when={p.layout!=='session'}>
      <ProviderSection/>
    </If>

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

    <If when={p.layout==='session'}>
      <SessionSection/>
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
            class={p.softSurface?'overflow-hidden':'rounded-xl bg-background/55 border border-border/60 overflow-hidden'}
            style={p.softSurface?mobileMinimalCardSurface({tone:'muted',radius:14,shadow:false}):undefined}>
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
            <View class="flex-row items-center gap-2 py-1" style={{minHeight:p.touch?(mobileTouchSize()??40):30}}>
              <If when={showEffortsLoading()}>
                <View class="flex-row items-center gap-2" accessibilityLiveRegion="polite">
                  <Spinner size={14} tone="muted"/>
                  <Text class={captionClass} style={{flexShrink:1}}>正在加载推理强度</Text>
                </View>
              </If>
            </View>
          </If>
        </View>
      </View>
    </If>
  </View>;
}
