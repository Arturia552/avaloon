import {cleanup,computed,effect,platform,Text,untracked,View} from 'nsh';
import {Button,Toggle,ToggleGroup} from 'nsh/base';
import {
  Action,AppScroll,AppSwitch,Glyph,ProviderGlyph,Radio,RadioGroup,Spinner,StatusDot,
  captionClass,color,dialogStyles,focusRingClass,hapticSelection,isMobilePlatform,layoutSpace,
  mobileMinimalCardSurface,mobileTouchSize,pressScale,pressTransition,softShadow,tooltip,typeClass,typeScale
} from '../../shared/ui';
import {
  modelOptions,unavailableOption,
  type AgentConfig,type AgentOption,type AgentOptions,type Provider
} from '../../shared/agents';
import type {RepoStore} from '../store/repoStore';
import {formatAgentModelShort,formatModelShortName,providerLabels} from './SessionAgentFields';

export type ComposerPredictSettingsProps={
  repo:RepoStore;
  open?:boolean;
  inSheet?:boolean;
  remote?:boolean;
  compact?:boolean;
  offline?:boolean;
  machineName?:string;
  refreshSeq?:()=>number;
};

const PROVIDERS:readonly Provider[]=['codex','antigravity'];
const sectionClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;
const titleClass=`${typeClass.label} font-semibold text-muted-foreground`;
const effortNames:Record<string,string>={low:'低',medium:'中',high:'高',xhigh:'很高',max:'最高',ultra:'极限'};
const displayEffort=(effort:string)=>effortNames[effort]??effort;

function formatEffortLabel(effort:string,opts:AgentOptions|null,provider:Provider):string{
  if(provider==='antigravity' && !platform.desktop)return opts?.efforts.find(e=>e.id===effort)?.label || displayEffort(effort);
  if(effort in effortNames)return effortNames[effort];
  return opts?.efforts.find(e=>e.id===effort)?.label || effort;
}

export function ComposerPredictSettings(p:ComposerPredictSettingsProps){
  let closed=false;
  cleanup(()=>{closed=true;});

  const lastCustomByMachine=new Map<string,AgentConfig>();

  const isOpen=()=>p.open!==false;
  const minimalCard=()=>Boolean(p.inSheet || p.remote || isMobilePlatform());
  const touch=()=>Boolean(p.inSheet || p.remote || !platform.desktop);
  const stackedPicker=()=>minimalCard() || !!p.compact;
  const machineKey=()=>p.repo.peerId || 'local';
  const machineLabel=()=>p.machineName?.trim() || '';
  const predict=()=>p.repo.predictConfig;
  const config=()=>predict().config();
  const customModel=()=>config().model;
  const customMode=()=>customModel()!==null;
  const isOffline=()=>Boolean(p.offline) || p.repo.disconnected();
  const saving=()=>predict().saving();
  const loading=()=>predict().loading();
  const controlsDisabled=()=>isOffline() || saving() || !predict().loaded();
  const catalogRoot=computed(()=>p.repo.activeRepo() || p.repo.repos()[0] || '');

  const catalogEntry=computed<ReturnType<RepoStore['agentCatalog']>|null>(()=>{
    const custom=customModel();
    if(!isOpen() || !config().enabled || !custom)return null;
    return p.repo.agentCatalog(catalogRoot(),custom.provider,custom.model);
  });

  effect(()=>{
    const store=p.repo;
    if(!isOpen() || isOffline())return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled || closed)return;
      if(untracked(isOpen) && !untracked(isOffline) && untracked(()=>p.repo)===store){
        void store.predictConfig.load(false);
      }
    });
    return ()=>{cancelled=true;};
  });

  effect(()=>{
    const entry=catalogEntry();
    if(!isOpen() || isOffline() || !entry)return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled || closed)return;
      if(untracked(isOpen) && !untracked(isOffline) && untracked(catalogEntry)===entry){
        untracked(()=>{void entry.load(false);});
      }
    });
    return ()=>{cancelled=true;};
  });

  let lastRefreshSeq=untracked(()=>p.refreshSeq?.()??0);
  effect(()=>{
    const seq=p.refreshSeq?.()??0;
    if(seq===lastRefreshSeq)return;
    lastRefreshSeq=seq;
    if(!isOpen() || isOffline())return;
    const entry=untracked(catalogEntry);
    if(!entry)return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled || closed)return;
      if(untracked(isOpen) && !untracked(isOffline) && untracked(catalogEntry)===entry){
        untracked(()=>{void entry.load(false);});
      }
    });
    return ()=>{cancelled=true;};
  });

  const options=computed<AgentOptions|null>(()=>{
    const custom=customModel();
    const cat=catalogEntry()?.options();
    return custom && cat?modelOptions(cat,custom.model):null;
  });

  let cachedSourceKey='';
  let cachedModels:AgentOption[]=[];
  let cachedDefaultModel:string|null|undefined=undefined;
  const modelListSource=computed(()=>{
    const custom=customModel();
    if(!isOpen() || !config().enabled || !custom){
      cachedSourceKey='';
      cachedModels=[];
      cachedDefaultModel=undefined;
      return {models:[] as AgentOption[],defaultModel:undefined as string|null|undefined};
    }
    const key=`${machineKey()}\0${catalogRoot()}\0${custom.provider}`;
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
    const custom=customModel();
    if(list.length>0 || options() || !custom?.model)return list;
    return [{id:custom.model,label:formatAgentModelShort(custom)}];
  });

  const defaultModelName=computed(()=>{
    const custom=customModel();
    if(!custom)return '';
    const {models:list,defaultModel:id}=modelListSource();
    if(!id || id==='default')return '';
    return list.find(m=>m.id===id)?.label || formatModelShortName(id,custom.provider);
  });

  const defaultEffortLabel=computed(()=>{
    const custom=customModel();
    const opts=options();
    const effort=opts?.defaultEffort;
    if(!custom || !opts || !effort || effort==='default')return '';
    if(effort==='none' && !opts.efforts.some(e=>e.id==='none'))return '';
    return formatEffortLabel(effort,opts,custom.provider);
  });

  const effortItems=computed<AgentOption[]>(()=>{
    const opts=options();
    if(opts)return opts.efforts;
    const custom=customModel();
    if(!custom?.effort)return [];
    return [{id:custom.effort,label:formatEffortLabel(custom.effort,null,custom.provider)}];
  });

  const catalogLoading=()=>Boolean(catalogEntry()?.loading());
  const catalogError=()=>catalogEntry()?.error()??'';
  const modelsLoading=()=>modelListSource().models.length===0 && !options() && !!catalogEntry() && (catalogLoading() || (!isOffline() && isOpen() && !catalogError()));
  const effortsLoading=()=>!options() && !!catalogEntry() && (catalogLoading() || (!isOffline() && isOpen() && !catalogError()));

  const optionWarning=computed(()=>{
    const custom=customModel();
    const opts=options();
    return custom && opts?unavailableOption(custom,opts):'';
  });

  const customSummary=computed(()=>{
    const custom=customModel();
    if(!custom)return '';
    const providerName=providerLabels[custom.provider];
    const {defaultModel:defaultId}=modelListSource();
    const modelName=custom.model
      ? formatAgentModelShort(custom)
      : (defaultId && defaultId!=='default'
        ? `默认模型 (${formatModelShortName(defaultId,custom.provider)})`
        : '默认模型');
    const effortName=custom.effort?formatEffortLabel(custom.effort,options(),custom.provider):'';
    return [providerName,modelName,effortName].filter(Boolean).join(' · ');
  });

  const offlineHintText=()=>{
    const name=machineLabel();
    if(!p.remote && name)return `当前与 ${name} 处于离线状态，重新连接后可修改输入栏预测配置`;
    if(p.remote && name)return `当前与 ${name} 断开连接，联网后可修改输入栏预测配置`;
    return '当前处于离线状态，联网后可修改输入栏预测配置';
  };

  function handleToggleEnabled(checked:boolean){
    if(controlsDisabled() || checked===config().enabled)return;
    void predict().save({enabled:checked});
  }

  function handleSelectMode(mode:'inherit'|'custom'){
    if(controlsDisabled())return;
    const cur=customModel();
    if(mode==='inherit'){
      if(cur===null)return;
      lastCustomByMachine.set(machineKey(),{...cur});
      void predict().save({model:null});
      return;
    }
    if(cur!==null)return;
    const remembered=lastCustomByMachine.get(machineKey());
    const fallbackProvider:Provider=remembered?.provider??untracked(()=>p.repo.agents().lead.provider)??'codex';
    const next:AgentConfig=remembered
      ? {...remembered}
      : {provider:fallbackProvider,model:null,effort:null};
    lastCustomByMachine.set(machineKey(),next);
    void predict().save({model:next});
  }

  function handleSetProvider(provider:Provider){
    const cur=customModel();
    if(controlsDisabled() || !cur || cur.provider===provider)return;
    hapticSelection();
    const next:AgentConfig={provider,model:null,effort:null};
    lastCustomByMachine.set(machineKey(),next);
    void predict().save({model:next});
  }

  function handleSetModel(model:string|null){
    const cur=customModel();
    if(controlsDisabled() || !cur || cur.model===model)return;
    hapticSelection();
    const effort=cur.effort;
    let nextOpts:AgentOptions|null=null;
    if(cur.provider==='codex'){
      const cat=catalogEntry()?.options();
      nextOpts=cat?modelOptions(cat,model):null;
    }else{
      const cached=p.repo.agentCatalog(catalogRoot(),cur.provider,model).options();
      nextOpts=cached?modelOptions(cached,model):null;
    }
    const keepEffort=!effort?true:nextOpts?nextOpts.efforts.some(e=>e.id===effort):false;
    const next:AgentConfig={provider:cur.provider,model,effort:keepEffort?effort:null};
    lastCustomByMachine.set(machineKey(),next);
    void predict().save({model:next});
  }

  function handleSetEffort(effort:string|null){
    const cur=customModel();
    if(controlsDisabled() || !cur || cur.effort===effort)return;
    hapticSelection();
    const next:AgentConfig={...cur,effort};
    lastCustomByMachine.set(machineKey(),next);
    void predict().save({model:next});
  }

  function handleRefresh(){
    if(isOffline())return;
    hapticSelection();
    const entry=catalogEntry();
    if(entry)void entry.load(true);
    void predict().load(true);
  }

  const description=()=>minimalCard()?undefined:dialogStyles.description;
  const rowHeight=()=>touch()?(mobileTouchSize()??44):28;
  const rowTextStyle=()=>touch()?{fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight}:typeScale.caption;
  const subLabelClass=()=>minimalCard()?`${typeClass.label} font-semibold text-foreground`:`${typeClass.caption} font-medium text-muted-foreground`;

  function alertBanner(testID:string,message:()=>string,onRetry?:()=>void){
    return <View testID={testID}
      class={minimalCard()
        ? `${layoutSpace.rowPad} flex-row items-center justify-between ${layoutSpace.inlineGap}`
        : `rounded-lg bg-destructive/10 ${layoutSpace.rowPad} flex-row items-center justify-between ${layoutSpace.inlineGap}`}
      style={minimalCard()
        ? mobileMinimalCardSurface({tone:'danger',radius:14})
        : {borderWidth:1,borderColor:color.tintDangerBorder}}>
      <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
        <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
        <Text accessibilityLiveRegion="polite"
          class={`flex-1 ${minimalCard()?typeClass.label:typeClass.caption} text-destructive`}
          style={{minWidth:0}}>
          {message()}
        </Text>
      </View>
      <If when={!!onRetry && !isOffline()}>
        <View style={{flexShrink:0}}>
          <Action size="sm" variant="ghost" touch={touch()} label="重试"
            busy={loading()} busyLabel="重试中"
            disabled={isOffline() || saving()}
            onPress={()=>onRetry?.()}/>
        </View>
      </If>
    </View>;
  }

  function modeOption(opt:{mode:'inherit'|'custom';label:string;detail:()=>string}){
    const checked=()=>opt.mode==='custom'?customMode():!customMode();
    const radioSurface=()=>minimalCard()
      ? (checked()
        ? 'px-3 py-2.5 rounded-xl border bg-action-soft border-action-soft-foreground/45 '
        : 'px-3 py-2.5 rounded-xl border bg-background/55 border-border/60 active:bg-muted ')
      : (checked()
        ? 'px-3 py-2 rounded-lg border bg-accent/75 border-primary/45 '
        : 'px-3 py-2 rounded-lg border bg-sidebar/40 border-border/70 hover:bg-muted/70 ');
    return <Radio
      checked={checked()}
      disabled={controlsDisabled()}
      accessibilityLabel={opt.label}
      onChange={e=>{if(e.checked){hapticSelection();handleSelectMode(opt.mode);}}}
      activeStyle={controlsDisabled()?undefined:pressScale()}
      class={'flex-row items-start gap-2.5 '+radioSurface()+'disabled:opacity-50 '+focusRingClass}
      style={{minHeight:minimalCard()?(mobileTouchSize()??44):40,...pressTransition()}}>
      <View class="mt-0.5 w-4 h-4 rounded-full items-center justify-center"
        classList={minimalCard()
          ? {'border-action-soft-foreground':checked(),'border-muted-foreground':!checked()}
          : {'border-primary':checked(),'border-muted-foreground':!checked()}}
        style={{borderWidth:1.5,flexShrink:0}}>
        <If when={checked()}>
          <View class={'w-2 h-2 rounded-full '+(minimalCard()?'bg-action-soft-foreground':'bg-primary')}/>
        </If>
      </View>
      <View class="flex-1 gap-0.5" style={{minWidth:0}}>
        <Text
          classList={minimalCard()
            ? {'text-action-soft-foreground':checked(),'text-foreground':!checked()}
            : {'text-foreground':true}}
          style={{...typeScale.label,fontWeight:checked()?600:500,minWidth:0}}>
          {opt.label}
        </Text>
        <Text
          class={minimalCard() && checked()?`${typeClass.caption} text-action-soft-foreground/80`:captionClass}
          style={{minWidth:0}}>
          {opt.detail()}
        </Text>
      </View>
    </Radio>;
  }

  function modelRow(model:()=>string|null,label:()=>string,subLabel?:()=>string){
    const active=()=>{
      const cur=customModel();
      if(!cur)return false;
      return model()===null?!cur.model:cur.model===model();
    };
    const sub=()=>subLabel?.()??'';
    const rowTip=()=>sub()?`${label()} (${sub()})`:label();
    return <Button
      disabled={controlsDisabled()}
      selected={active()}
      accessibilityLabel={label()}
      accessibilityHint={sub()?`默认模型 ${sub()}`:undefined}
      tooltip={tooltip(rowTip())}
      onPress={()=>handleSetModel(model())}
      activeStyle={minimalCard() && !controlsDisabled()?pressScale():undefined}
      class={'flex-row items-center justify-between gap-2 '+(minimalCard()?'px-3 py-1 rounded-lg ':'px-2 py-1 rounded-md ')+'disabled:opacity-50 '+focusRingClass}
      classList={minimalCard()
        ? {'bg-action-soft':active(),'active:bg-muted':!active()}
        : {'bg-accent':active(),'hover:bg-muted':!active()}}
      style={{minHeight:rowHeight(),...pressTransition()}}>
      <View class="flex-1 flex-row items-center gap-1" style={{minWidth:0}}>
        <Text
          style={{...rowTextStyle(),fontWeight:active()?600:400,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}
          classList={{'text-action-soft-foreground':minimalCard() && active(),'text-foreground':!minimalCard() || !active()}}>
          {label()}
        </Text>
        <If when={sub()}>{val=>
          <Text class={minimalCard() && active()?'text-action-soft-foreground/80':'text-muted-foreground'}
            style={{...(minimalCard()?typeScale.caption:typeScale.micro),flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {`(${val()})`}
          </Text>
        }</If>
      </View>
      <If when={active()}>
        <Glyph name="check" size={minimalCard()?16:12} tone={minimalCard()?'action-soft':'default'}/>
      </If>
    </Button>;
  }

  function effortRow(effort:()=>string|null,label:()=>string,annotation?:()=>string){
    const active=()=>{
      const cur=customModel();
      if(!cur)return false;
      return effort()===null?!cur.effort:cur.effort===effort();
    };
    const note=()=>annotation?.()??'';
    return <Button
      disabled={controlsDisabled()}
      selected={active()}
      accessibilityLabel={label()}
      accessibilityHint={note()?`默认强度 ${note()}`:undefined}
      onPress={()=>handleSetEffort(effort())}
      class={'flex-row items-center justify-between gap-2 px-2 py-1 rounded-md disabled:opacity-50 '+focusRingClass}
      classList={{'bg-accent':active(),'hover:bg-muted':!active()}}
      style={{minHeight:rowHeight(),...pressTransition()}}>
      <View class="flex-1 flex-row items-center gap-1" style={{minWidth:0}}>
        <Text
          style={{...rowTextStyle(),fontWeight:active()?600:400,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}
          class="text-foreground">
          {label()}
        </Text>
        <If when={note()}>{val=>
          <Text class="text-muted-foreground"
            style={{...typeScale.micro,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {`(${val()})`}
          </Text>
        }</If>
      </View>
      <If when={active()}>
        <Glyph name="check" size={12} tone="default"/>
      </If>
    </Button>;
  }

  function effortPill(effort:()=>string|null,label:()=>string,annotation?:()=>string){
    const active=()=>{
      const cur=customModel();
      if(!cur)return false;
      return effort()===null?!cur.effort:cur.effort===effort();
    };
    const note=()=>annotation?.()??'';
    const text=()=>note()?`${label()} (${note()})`:label();
    return <Button
      disabled={controlsDisabled()}
      selected={active()}
      accessibilityLabel={text()}
      onPress={()=>handleSetEffort(effort())}
      activeStyle={controlsDisabled()?undefined:pressScale()}
      class={'flex-row items-center gap-1.5 px-3 py-1 rounded-lg border disabled:opacity-50 '+focusRingClass}
      classList={minimalCard()
        ? {
            'bg-action-soft border-action-soft-foreground/50':active(),
            'bg-background/60 border-border active:bg-muted':!active()
          }
        : {
            'bg-accent border-primary/45':active(),
            'bg-sidebar/40 border-border/70 hover:bg-muted':!active()
          }}
      style={{minHeight:touch()?(mobileTouchSize()??40):30,...pressTransition()}}>
      <Text
        classList={minimalCard()
          ? {'text-action-soft-foreground':active(),'text-foreground':!active()}
          : {'text-foreground':true}}
        style={{...(minimalCard()?typeScale.label:typeScale.caption),fontWeight:active()?600:500}}>
        {text()}
      </Text>
      <If when={active()}>
        <Glyph name="check" size={minimalCard()?14:12} tone={minimalCard()?'action-soft':'default'}/>
      </If>
    </Button>;
  }

  function refreshAction(){
    return <Action
      size="sm"
      variant="ghost"
      touch={touch()}
      leadingIcon="refresh"
      label="刷新"
      busyLabel="正在刷新"
      busy={catalogLoading() || loading()}
      disabled={isOffline() || saving()}
      hint={isOffline()?'离线时无法刷新模型列表':'刷新预测配置与可用模型列表'}
      onPress={handleRefresh}/>;
  }

  return <View testID="composer-predict-settings" class="gap-2">
    <View class="flex-row flex-wrap items-center justify-between gap-2 px-1">
      <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
        <Text role="header" accessibilityLevel={3} class={titleClass}>输入栏预测</Text>
        <If when={machineLabel()}>
          {name=><View class="px-2 py-0.5 rounded-md bg-muted/75" style={{flexShrink:0,maxWidth:160}}>
            <Text class={`${typeClass.micro} font-medium text-muted-foreground`}
              style={{numberOfLines:1,textOverflow:'ellipsis'}}>
              {name()}
            </Text>
          </View>}
        </If>
      </View>
      <If when={saving() || loading()} else={
        <If when={isOffline()}>
          <View class="flex-row items-center gap-1.5" style={{flexShrink:0}}>
            <StatusDot tone="muted"/>
            <Text class={captionClass}>离线只读</Text>
          </View>
        </If>
      }>
        <View accessibilityLiveRegion="polite" class="flex-row items-center gap-1.5" style={{flexShrink:0}}>
          <Spinner size={12} tone="muted"/>
          <Text class={captionClass}>{saving()?'正在保存':'读取中'}</Text>
        </View>
      </If>
    </View>

    <View testID="composer-predict-card"
      class={minimalCard()?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:sectionClass}
      style={minimalCard()?mobileMinimalCardSurface():undefined}>
      <View class="flex-row items-center justify-between gap-3">
        <View class="flex-1 gap-1" style={{minWidth:0}}>
          <Text class={`${minimalCard()?typeClass.heading:`${typeClass.label} font-semibold`} text-foreground`}>
            开启输入栏预测
          </Text>
          <Text class={captionClass} style={description()}>
            {minimalCard()
              ? '会话空闲且输入框为空时，自动预测下一句并支持一键采纳'
              : '会话空闲且输入框为空时，自动预测下一句并按 Tab 采纳'}
          </Text>
        </View>
        <View style={{flexShrink:0}}>
          <AppSwitch
            checked={config().enabled}
            disabled={controlsDisabled()}
            accessibilityLabel="输入栏预测"
            onChange={e=>handleToggleEnabled(e.checked)}/>
        </View>
      </View>

      <If when={isOffline()}>
        <View testID="composer-predict-offline-hint"
          class={minimalCard()
            ? `flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad}`
            : `flex-row items-center ${layoutSpace.inlineGap} rounded-lg bg-muted/55 border border-border/60 ${layoutSpace.rowPad}`}
          style={minimalCard()?mobileMinimalCardSurface({tone:'muted',radius:14,shadow:false}):undefined}>
          <View style={{flexShrink:0}}><StatusDot tone="muted"/></View>
          <Text class={captionClass} style={{flex:1,minWidth:0}}>{offlineHintText()}</Text>
        </View>
      </If>

      <If when={isOffline()?'':predict().error()}>
        {message=>alertBanner('composer-predict-error',message,()=>void predict().load(true))}
      </If>

      <If when={config().enabled}>
        <View class="gap-3 pt-3 border-t border-border/60">
          <View class="gap-2">
            <View class="flex-row items-center justify-between gap-2">
              <Text class={subLabelClass()}>预测模型</Text>
              <If when={customMode() && !!customSummary()}>
                <Text class={captionClass}
                  style={{minWidth:0,flexShrink:1,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
                  {customSummary()}
                </Text>
              </If>
            </View>
            <RadioGroup accessibilityLabel="预测模型设置" class="gap-2">
              {modeOption({
                mode:'inherit',
                label:'沿用当前会话主代理（最低推理强度）',
                detail:()=>'自动沿用当前会话的主代理引擎与模型，并以最低推理强度快速生成预测'
              })}
              {modeOption({
                mode:'custom',
                label:'指定预测模型',
                detail:()=>customMode() && customSummary()
                  ? customSummary()
                  : '固定使用指定的代理引擎、模型与推理强度生成预测'
              })}
            </RadioGroup>
          </View>

          <If when={customModel()}>{custom=>
            <View testID="composer-predict-custom-model" class="gap-3 pt-2 border-t border-border/50">
              <View class={minimalCard()?layoutSpace.inlineGap:layoutSpace.tightGap}>
                <Text class={subLabelClass()}>代理引擎</Text>
                <ToggleGroup axis="horizontal" disabled={controlsDisabled()} accessibilityLabel="预测代理引擎"
                  class={minimalCard()?'flex-row gap-2':'flex-row gap-1 p-1 rounded-lg bg-muted/75'}>
                  <Each of={PROVIDERS} key={item=>item}>
                    {item=>{
                      const active=()=>custom().provider===item();
                      return <Toggle
                        pressed={active()}
                        disabled={controlsDisabled()}
                        accessibilityLabel={providerLabels[item()]}
                        tooltip={tooltip(providerLabels[item()])}
                        onChange={e=>{if(e.pressed)handleSetProvider(item());}}
                        class={'flex-1 flex-row gap-2 items-center justify-center px-2 py-1 '+(minimalCard()?'rounded-[10px] border ':'rounded-[7px] ')+'disabled:opacity-50 '+focusRingClass}
                        classList={minimalCard()
                          ? {
                              'bg-action-soft border-action-soft-foreground/50':active(),
                              'bg-background/60 border-border':!active()
                            }
                          : {'bg-card':active(),'hover:bg-card/50':!active()}}
                        style={{minWidth:0,minHeight:rowHeight(),...(!minimalCard() && active()?{boxShadow:softShadow()}:{}),...pressTransition()}}>
                        <ProviderGlyph provider={item()} size={touch()?18:16}
                          tone={active()?(minimalCard()?'action-soft':'default'):'muted'}/>
                        <Text class={active()?(minimalCard()?'text-action-soft-foreground':'text-foreground'):'text-muted-foreground'}
                          style={{...typeScale.label,fontWeight:active()?600:500,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {providerLabels[item()]}
                        </Text>
                      </Toggle>;
                    }}
                  </Each>
                </ToggleGroup>
              </View>

              <If when={isOffline()?'':catalogError()}>
                {message=>alertBanner('composer-predict-catalog-error',message)}
              </If>

              <If when={optionWarning()}>
                {message=>alertBanner('composer-predict-unavailable',message)}
              </If>

              <If when={stackedPicker()} else={
                <View class={layoutSpace.tightGap}>
                  <View class="flex-row items-center justify-between gap-2">
                    <Text class={subLabelClass()}>模型与推理强度</Text>
                    {refreshAction()}
                  </View>
                  <View testID="composer-predict-cascade-panel"
                    class="flex-row rounded-lg border border-border/80 bg-sidebar/55 overflow-hidden"
                    style={{minHeight:124}}>
                    <View testID="composer-predict-models" class="border-r border-border/70" style={{flex:1.3,minWidth:0}}>
                      <View class="px-2 py-1 border-b border-border/60 bg-sidebar/70">
                        <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>模型</Text>
                      </View>
                      <AppScroll style={{maxHeight:180}}>
                        <View class="p-1 gap-1">
                          {modelRow(()=>null,()=>'默认模型',defaultModelName)}
                          <Each of={models()} key={m=>m.id}>
                            {m=>modelRow(()=>m().id,()=>m().label || formatModelShortName(m().id,custom().provider))}
                          </Each>
                          <If when={modelsLoading()}>
                            <View class="flex-row items-center gap-2 px-2 py-2" accessibilityLiveRegion="polite">
                              <Spinner size={12} tone="muted"/>
                              <Text class={captionClass} style={{flexShrink:1}}>正在加载模型列表...</Text>
                            </View>
                          </If>
                          <If when={!modelsLoading() && models().length===0 && !isOffline() && !catalogError()}>
                            <View class="px-2 py-1">
                              <Text class={captionClass}>暂无可选模型，可点击刷新</Text>
                            </View>
                          </If>
                        </View>
                      </AppScroll>
                    </View>
                    <View testID="composer-predict-efforts" style={{flex:1,minWidth:0}}>
                      <View class="px-2 py-1 border-b border-border/60 bg-sidebar/70">
                        <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>推理强度</Text>
                      </View>
                      <AppScroll style={{maxHeight:180}}>
                        <View class="p-1 gap-1">
                          <If when={effortsLoading()} else={<>
                            {effortRow(()=>null,()=>'默认',defaultEffortLabel)}
                            <Each of={effortItems()} key={e=>e.id}>
                              {e=>effortRow(()=>e().id,()=>formatEffortLabel(e().id,options(),custom().provider))}
                            </Each>
                            <If when={!!options() && options()!.efforts.length===0}>
                              <View class="px-2 py-1">
                                <Text class={captionClass}>该模型无额外推理强度</Text>
                              </View>
                            </If>
                          </>}>
                            <View class="flex-row items-center gap-2 px-2 py-3" accessibilityLiveRegion="polite">
                              <Spinner size={12} tone="muted"/>
                              <Text class={captionClass} style={{flexShrink:1}}>正在加载推理强度...</Text>
                            </View>
                          </If>
                        </View>
                      </AppScroll>
                    </View>
                  </View>
                </View>
              }>
                <View class="gap-3">
                  <View class="gap-2">
                    <View class="flex-row items-center justify-between gap-2">
                      <Text class={subLabelClass()}>可用模型</Text>
                      {refreshAction()}
                    </View>
                    <View testID="composer-predict-mobile-models"
                      class="rounded-xl bg-background/55 border border-border/60 overflow-hidden">
                      <AppScroll style={{maxHeight:204}}>
                        <View class="p-1 gap-1">
                          {modelRow(()=>null,()=>'默认模型',defaultModelName)}
                          <Each of={models()} key={m=>m.id}>
                            {m=>modelRow(()=>m().id,()=>m().label || formatModelShortName(m().id,custom().provider))}
                          </Each>
                          <If when={modelsLoading()}>
                            <View class="flex-row items-center justify-center gap-2 px-3 py-3" accessibilityLiveRegion="polite">
                              <Spinner size={14} tone="muted"/>
                              <Text class={captionClass} style={{flexShrink:1}}>正在加载模型列表...</Text>
                            </View>
                          </If>
                          <If when={!modelsLoading() && models().length===0 && !isOffline() && !catalogError()}>
                            <View class="px-3 py-2">
                              <Text class={captionClass}>暂无可选模型，可点击刷新</Text>
                            </View>
                          </If>
                        </View>
                      </AppScroll>
                    </View>
                  </View>

                  <View testID="composer-predict-mobile-efforts" class="gap-2">
                    <Text class={subLabelClass()}>推理强度</Text>
                    <If when={effortsLoading()} else={<>
                      <View class="flex-row flex-wrap gap-2">
                        {effortPill(()=>null,()=>'默认',defaultEffortLabel)}
                        <Each of={effortItems()} key={e=>e.id}>
                          {e=>effortPill(()=>e().id,()=>formatEffortLabel(e().id,options(),custom().provider))}
                        </Each>
                      </View>
                      <If when={!!options() && options()!.efforts.length===0}>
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
            </View>
          }</If>
        </View>
      </If>
    </View>
  </View>;
}
