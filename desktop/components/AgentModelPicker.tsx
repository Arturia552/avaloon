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
export const effortNames:Record<string,string>={low:'低',medium:'中',high:'高',xhigh:'很高',max:'最高',ultra:'极限'};
export const displayEffort=(effort:string)=>effortNames[effort]??effort;

const inputNames:Record<string,string>={text:'文本',image:'图片',audio:'音频'};

export function formatEffortLabel(effort:string,opts:AgentOptions|null,provider:Provider):string{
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

export interface AgentModelCatalogState{
  entry:()=>AgentCatalogEntry|null;
  optionsFor:(model:string|null)=>AgentOptions|null;
  options:()=>AgentOptions|null;
  modelListSource:()=>{models:AgentOption[];defaultModel:string|null|undefined};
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
  refresh:(force?:boolean)=>void;
}

export function createAgentModelCatalog(opts:CreateAgentModelCatalogOptions):AgentModelCatalogState{
  let disposed=false;
  cleanup(()=>{disposed=true;});

  const isRetained=()=>opts.retained?opts.retained():opts.open();
  const isOffline=()=>Boolean(opts.offline?.());

  let lastLive:AgentCatalogEntry|null=null;
  const entry=computed<AgentCatalogEntry|null>(()=>{
    const cfg=opts.config();
    if(!cfg){
      if(!isRetained())lastLive=null;
      return null;
    }
    if(!opts.open()){
      if(!isRetained())lastLive=null;
      return lastLive;
    }
    lastLive=opts.agentCatalog()(opts.root(),cfg.provider,cfg.model);
    return lastLive;
  });

  effect(()=>{
    if(!opts.open() || isOffline())return;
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

  if(opts.refreshSeq){
    const getRefreshSeq=opts.refreshSeq;
    let lastRefreshSeq=untracked(()=>getRefreshSeq());
    effect(()=>{
      const seq=getRefreshSeq();
      if(seq===lastRefreshSeq)return;
      lastRefreshSeq=seq;
      if(!opts.open() || isOffline())return;
      const cur=untracked(entry);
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
  }

  function optionsFor(model:string|null):AgentOptions|null{
    const cat=entry()?.options();
    return cat?modelOptions(cat,model):null;
  }

  const options=computed<AgentOptions|null>(()=>{
    const cfg=opts.config();
    return cfg?optionsFor(cfg.model):null;
  });

  let cachedSourceKey='';
  let cachedModels:AgentOption[]=[];
  let cachedDefaultModel:string|null|undefined=undefined;
  const modelListSource=computed(()=>{
    const cfg=opts.config();
    if(!isRetained() || !cfg){
      cachedSourceKey='';
      cachedModels=[];
      cachedDefaultModel=undefined;
      return {models:[] as AgentOption[],defaultModel:undefined as string|null|undefined};
    }
    const scope=opts.cacheScopeKey?.()??'';
    const key=`${scope}\0${opts.root()}\0${cfg.provider}`;
    if(key!==cachedSourceKey){
      cachedSourceKey=key;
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

  const models=computed<AgentOption[]>(()=>{
    const list=modelListSource().models;
    const cfg=opts.config();
    if(opts.includeFallbackSelectedModel && list.length===0 && !options() && cfg?.model){
      return [{id:cfg.model,label:formatAgentModelShort(cfg)}];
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
    const cfg=opts.config();
    if(!cfg)return '';
    const {models:list,defaultModel:id}=modelListSource();
    if(!id || id==='default')return '';
    const found=list.find(m=>m.id===id)?.label;
    if(found)return found;
    return opts.fallbackShortDefaultName?formatModelShortName(id,cfg.provider):id;
  });

  const defaultEffortLabel=computed(()=>{
    const cfg=opts.config();
    if(!cfg)return '';
    return resolveDefaultEffortLabel(options(),cfg.provider);
  });

  const inputs=()=>options()?.inputModalities?.map(input=>inputNames[input]??input).join('、');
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

  function refresh(force=true){
    if(isOffline())return;
    const cur=untracked(entry);
    if(cur)void cur.load(force);
  }

  return {
    entry,optionsFor,options,modelListSource,models,effortItems,
    defaultModelName,defaultEffortLabel,inputs,loading,error,modelsLoading,effortsLoading,warning,refresh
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
  agentCatalog:RepoStore['agentCatalog'];
  root:string;
  open:boolean;
  retained?:boolean;
  disabled:boolean;
  providerDisabled?:boolean;
  offline?:boolean;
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
  const isRetained=()=>p.retained??p.open;

  let prevOpen=untracked(()=>p.open);
  let prevProvider=untracked(()=>p.config.provider);
  const drillResetSeq=computed<number>((prev:number|undefined)=>{
    const current=prev??0;
    const isOpen=p.open;
    const retained=isRetained();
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
    batch(()=>{
      if(p.layout==='drill')drillLevel.set('models');
      p.onChange({provider,model:null,effort:null});
    });
  }

  function selectModel(model:string|null,drill=false){
    if(p.disabled)return;
    const changed=model!==p.config.model;
    if(!changed && !drill)return;
    hapticSelection();
    batch(()=>{
      if(changed){
        p.onChange(resolveModelChangeConfig(p.config,model,p.agentCatalog,p.root,p.catalog.entry()?.options()));
      }
      if(drill && canDrillIntoEfforts(model)){
        drillLevel.set('efforts');
      }
    });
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
    const onRefresh=p.onRefresh;
    if(onRefresh){
      return <Action
        size="sm"
        variant="ghost"
        touch={p.touch}
        leadingIcon={p.refreshIcon?'refresh':undefined}
        label="刷新"
        busyLabel="正在刷新"
        busy={p.refreshBusy??p.catalog.loading()}
        disabled={p.refreshDisabled??(p.disabled || !!p.offline)}
        hint={p.refreshHint}
        onPress={onRefresh}/>;
    }
    return <If when={p.catalog.entry()}>
      {entry=><Action
        size="sm"
        variant="ghost"
        touch={p.touch}
        leadingIcon={p.refreshIcon?'refresh':undefined}
        label="刷新"
        busyLabel="正在刷新"
        busy={p.refreshBusy??entry().loading()}
        disabled={p.refreshDisabled??p.disabled}
        hint={p.refreshHint}
        onPress={()=>void entry().load(true)}/>}
    </If>;
  }

  function modelRow(model:()=>string|null,label:()=>string,subLabel?:()=>string){
    const active=()=>model()===null?!p.config.model:p.config.model===model();
    const soft=()=>p.layout==='stacked' && p.softSurface;
    const sub=()=>subLabel?.()??'';
    const rowTip=()=>sub()?`${label()} (${sub()})`:label();
    return <Button
      disabled={p.disabled}
      selected={active()}
      accessibilityLabel={label()}
      accessibilityHint={sub()?`默认模型 ${sub()}`:undefined}
      tooltip={tooltip(rowTip())}
      onPress={()=>selectModel(model())}
      activeStyle={soft() && !p.disabled?pressScale():undefined}
      class={'flex-row items-center justify-between gap-2 '+(soft()?'px-3 py-1 rounded-lg ':'px-2 py-1 rounded-md ')+(p.dimWhenDisabled?'disabled:opacity-50 ':'')+focusRingClass}
      classList={soft()
        ? {'bg-action-soft':active(),'active:bg-muted':!active()}
        : {'bg-accent':active(),'hover:bg-muted':!active()}}
      style={{minHeight:rowHeight(),...pressTransition()}}>
      <View class="flex-1 flex-row items-center gap-1" style={{minWidth:0}}>
        <Text
          style={{...rowTextStyle(),fontWeight:active()?600:400,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}
          classList={{'text-action-soft-foreground':soft() && active(),'text-foreground':!soft() || !active()}}>
          {label()}
        </Text>
        <If when={sub()}>{val=>
          <Text class={soft() && active()?'text-action-soft-foreground/80':'text-muted-foreground'}
            style={{...(soft()?typeScale.caption:typeScale.micro),flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {`(${val()})`}
          </Text>
        }</If>
      </View>
      <If when={active()}>
        <If when={p.showDesktopModelChevron && !soft()} else={
          <Glyph name="check" size={soft()?16:12} tone={soft()?'action-soft':'default'}/>
        }>
          <View accessible={false} class="flex-row items-center gap-1 shrink-0">
            <Glyph name="check" size={p.touch?15:12} tone="default"/>
            <Glyph name="chevronRight" size={p.touch?14:12} tone="muted"/>
          </View>
        </If>
      </If>
    </Button>;
  }

  function drillModelRow(model:()=>string|null,label:()=>string,subLabel?:()=>string){
    const active=()=>model()===null?!p.config.model:p.config.model===model();
    const drillable=()=>canDrillIntoEfforts(model());
    const sub=()=>subLabel?.()??'';
    return <Button
      disabled={p.disabled}
      selected={active()}
      accessibilityLabel={label()}
      accessibilityHint={active()?`当前推理强度 ${effortSummary()}`:undefined}
      onPress={()=>selectModel(model(),true)}
      class={'flex-row items-center justify-between gap-2 px-3 py-1 rounded-lg '+focusRingClass}
      classList={{'bg-action-soft':active(),'active:bg-muted':!active()}}
      activeStyle={p.disabled?undefined:pressScale()}
      style={{minHeight:rowHeight(),...pressTransition()}}>
      <View class="flex-1 flex-row items-center gap-1" style={{minWidth:0}}>
        <Text
          style={{...rowTextStyle(),fontWeight:active()?600:400,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}
          classList={{'text-action-soft-foreground':active(),'text-foreground':!active()}}>
          {label()}
        </Text>
        <If when={sub()}>{val=>
          <Text class={active()?'text-action-soft-foreground/80':'text-muted-foreground'}
            style={{...typeScale.caption,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {`(${val()})`}
          </Text>
        }</If>
      </View>
      <View class="flex-row items-center gap-2 shrink-0">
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
    </Button>;
  }

  function effortRow(effort:()=>string|null,label:()=>string,annotation?:()=>string){
    const active=()=>effort()===null?!p.config.effort:p.config.effort===effort();
    const soft=()=>p.layout==='drill';
    const note=()=>annotation?.()??'';
    return <Button
      disabled={p.disabled}
      selected={active()}
      accessibilityLabel={label()}
      accessibilityHint={note()?`默认强度 ${note()}`:undefined}
      onPress={()=>selectEffort(effort())}
      class={'flex-row items-center justify-between gap-2 '+(soft()?'px-3 py-1 rounded-lg ':'px-2 py-1 rounded-md ')+(p.dimWhenDisabled?'disabled:opacity-50 ':'')+focusRingClass}
      classList={soft()
        ? {'bg-action-soft':active(),'active:bg-muted':!active()}
        : {'bg-accent':active(),'hover:bg-muted':!active()}}
      activeStyle={soft() && !p.disabled?pressScale():undefined}
      style={{minHeight:rowHeight(),...pressTransition()}}>
      <View class="flex-1 flex-row items-center gap-1" style={{minWidth:0}}>
        <Text
          style={{...rowTextStyle(),fontWeight:active()?600:400,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}
          classList={{'text-action-soft-foreground':soft() && active(),'text-foreground':!soft() || !active()}}>
          {label()}
        </Text>
        <If when={note()}>{val=>
          <Text class={soft() && active()?'text-action-soft-foreground/80':'text-muted-foreground'}
            style={{...(soft()?typeScale.caption:typeScale.micro),flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {`(${val()})`}
          </Text>
        }</If>
      </View>
      <If when={active()}>
        <Glyph name="check" size={soft()?18:p.touch?15:12} tone={soft()?'action-soft':'default'}/>
      </If>
    </Button>;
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

    <If when={p.offline?'':p.catalog.error()}>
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
                {modelRow(()=>null,()=>'默认模型',p.catalog.defaultModelName)}
                <Each of={p.catalog.models()} key={m=>m.id}>
                  {m=>modelRow(()=>m().id,()=>modelLabel(m()))}
                </Each>
                <If when={p.showModelsLoadingAndEmpty && p.catalog.modelsLoading()}>
                  <View class="flex-row items-center gap-2 px-2 py-2" accessibilityLiveRegion="polite">
                    <Spinner size={12} tone="muted"/>
                    <Text class={captionClass} style={{flexShrink:1}}>正在加载模型列表...</Text>
                  </View>
                </If>
                <If when={p.showModelsLoadingAndEmpty && !p.catalog.modelsLoading() && p.catalog.models().length===0 && !p.offline && !p.catalog.error()}>
                  <View class="px-2 py-1">
                    <Text class={captionClass}>暂无可选模型，可点击刷新</Text>
                  </View>
                </If>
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
      <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`} style={mobileMinimalCardSurface()}>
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
                    {p.showInputModalities && p.catalog.inputs()?`推理强度 · 支持输入 ${p.catalog.inputs()}`:'推理强度'}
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
      </View>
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
                {modelRow(()=>null,()=>'默认模型',p.catalog.defaultModelName)}
                <Each of={p.catalog.models()} key={m=>m.id}>
                  {m=>modelRow(()=>m().id,()=>modelLabel(m()))}
                </Each>
                <If when={p.showModelsLoadingAndEmpty && p.catalog.modelsLoading()}>
                  <View class="flex-row items-center justify-center gap-2 px-3 py-3" accessibilityLiveRegion="polite">
                    <Spinner size={14} tone="muted"/>
                    <Text class={captionClass} style={{flexShrink:1}}>正在加载模型列表...</Text>
                  </View>
                </If>
                <If when={p.showModelsLoadingAndEmpty && !p.catalog.modelsLoading() && p.catalog.models().length===0 && !p.offline && !p.catalog.error()}>
                  <View class="px-3 py-2">
                    <Text class={captionClass}>暂无可选模型，可点击刷新</Text>
                  </View>
                </If>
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
