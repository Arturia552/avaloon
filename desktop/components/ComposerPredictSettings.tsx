import {cleanup,computed,effect,platform,Text,untracked,View} from 'nsh';
import {
  Action,AppSwitch,Radio,RadioGroup,Spinner,StatusDot,
  captionClass,color,dialogStyles,focusRingClass,hapticSelection,isMobilePlatform,layoutSpace,
  mobileMinimalCardSurface,mobileTouchSize,pressScale,pressTransition,typeClass,typeScale
} from '../../shared/ui';
import type {AgentConfig,Provider} from '../../shared/agents';
import type {RepoStore} from '../store/repoStore';
import {
  AgentModelPicker,createAgentModelCatalog,formatAgentModelShort,formatEffortLabel,formatModelShortName,providerLabels
} from './AgentModelPicker';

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

const sectionClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;
const titleClass=`${typeClass.label} font-semibold text-muted-foreground`;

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

  const catalog=createAgentModelCatalog({
    agentCatalog:()=>p.repo.agentCatalog,
    root:catalogRoot,
    config:()=>config().enabled?customModel():null,
    open:isOpen,
    offline:isOffline,
    cacheScopeKey:machineKey,
    refreshSeq:p.refreshSeq,
    fallbackShortDefaultName:true,
    includeFallbackSelectedModel:true,
    includeFallbackSelectedEffort:true
  });

  const customSummary=computed(()=>{
    const custom=customModel();
    if(!custom)return '';
    const providerName=providerLabels[custom.provider];
    const {defaultModel:defaultId}=catalog.modelListSource();
    const modelName=custom.model
      ? formatAgentModelShort(custom)
      : (defaultId && defaultId!=='default'
        ? `默认模型 (${formatModelShortName(defaultId,custom.provider)})`
        : '默认模型');
    const effortName=custom.effort?formatEffortLabel(custom.effort,catalog.options(),custom.provider):'';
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

  function handleChangeCustomModel(next:AgentConfig){
    if(controlsDisabled())return;
    lastCustomByMachine.set(machineKey(),next);
    void predict().save({model:next});
  }

  function handleRefresh(){
    if(isOffline())return;
    hapticSelection();
    catalog.refresh(true);
    void predict().load(true);
  }

  const description=()=>minimalCard()?undefined:dialogStyles.description;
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
        <View class="shrink-0"><StatusDot tone="danger"/></View>
        <Text accessibilityLiveRegion="polite"
          class={`flex-1 ${minimalCard()?typeClass.label:typeClass.caption} text-destructive`}
          style={{minWidth:0}}>
          {message()}
        </Text>
      </View>
      <If when={!!onRetry && !isOffline()}>
        <View class="shrink-0">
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
      <View class="mt-0.5 w-4 h-4 rounded-full items-center justify-center shrink-0"
        classList={minimalCard()
          ? {'border-action-soft-foreground':checked(),'border-muted-foreground':!checked()}
          : {'border-primary':checked(),'border-muted-foreground':!checked()}}
        style={{borderWidth:1.5}}>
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

  return <View testID="composer-predict-settings" class="gap-2">
    <View class="flex-row flex-wrap items-center justify-between gap-2 px-1">
      <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
        <Text role="header" accessibilityLevel={3} class={titleClass}>输入栏预测</Text>
        <If when={machineLabel()}>
          {name=><View class="px-2 py-0.5 rounded-md bg-muted/75 shrink-0" style={{maxWidth:160}}>
            <Text class={`${typeClass.micro} font-medium text-muted-foreground`}
              style={{numberOfLines:1,textOverflow:'ellipsis'}}>
              {name()}
            </Text>
          </View>}
        </If>
      </View>
      <If when={saving() || loading()} else={
        <If when={isOffline()}>
          <View class="flex-row items-center gap-1.5 shrink-0">
            <StatusDot tone="muted"/>
            <Text class={captionClass}>离线只读</Text>
          </View>
        </If>
      }>
        <View accessibilityLiveRegion="polite" class="flex-row items-center gap-1.5 shrink-0">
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
        <View class="shrink-0">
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
          <View class="shrink-0"><StatusDot tone="muted"/></View>
          <Text class={`flex-1 ${captionClass}`} style={{minWidth:0}}>{offlineHintText()}</Text>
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
            <AgentModelPicker
              testID="composer-predict-custom-model"
              class="gap-3 pt-2 border-t border-border/50"
              config={custom()}
              catalog={catalog}
              agentCatalog={p.repo.agentCatalog}
              root={catalogRoot()}
              open={isOpen()}
              disabled={controlsDisabled()}
              offline={isOffline()}
              layout={stackedPicker()?'stacked':'cascade'}
              softSurface={minimalCard()}
              touch={touch()}
              compactRowText
              dimWhenDisabled
              providerAccessibilityLabel="预测代理引擎"
              providerIconSize={touch()?18:16}
              showModelsLoadingAndEmpty
              fallbackModelShortName
              cascadeMinHeight={124}
              cascadeModelFlex={1.3}
              cascadeMaxHeight={180}
              stackedModelMaxHeight={204}
              refreshIcon
              refreshBusy={catalog.loading() || loading()}
              refreshDisabled={isOffline() || saving()}
              refreshHint={isOffline()?'离线时无法刷新模型列表':'刷新预测配置与可用模型列表'}
              onRefresh={handleRefresh}
              renderAlert={(id,message)=>alertBanner(id,message)}
              testIDs={{
                cascadePanel:'composer-predict-cascade-panel',
                cascadeModels:'composer-predict-models',
                cascadeEfforts:'composer-predict-efforts',
                mobileModels:'composer-predict-mobile-models',
                mobileEfforts:'composer-predict-mobile-efforts',
                catalogError:'composer-predict-catalog-error',
                unavailable:'composer-predict-unavailable'
              }}
              onChange={handleChangeCustomModel}/>
          }</If>
        </View>
      </If>
    </View>
  </View>;
}
