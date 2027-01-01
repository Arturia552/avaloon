import {cleanup,computed,effect,linkedSignal,platform,reduceMotion,Text,untracked,View} from 'nsh';
import {
  Action,AppSwitch,Collapsible,RadioGroup,RadioOption,Spinner,StatusDot,
  captionClass,color,createDelayedReveal,dialogStyles,hapticSelection,headingClass,layoutSpace,
  mobileMinimalCardSurface,spring,typeClass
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
  hideMachineBadge?:boolean;
  refreshSeq?:()=>number;
};

const sectionClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;

export function ComposerPredictSettings(p:ComposerPredictSettingsProps){
  let closed=false;
  cleanup(()=>{closed=true;});

  const lastCustomByMachine=new Map<string,AgentConfig>();

  const isOpen=()=>p.open!==false;
  const mobile=!platform.desktop;
  const actionSize=mobile?'md':'sm';
  const stackedPicker=()=>mobile || !!p.inSheet || !!p.compact;
  const machineKey=()=>p.repo.peerId || 'local';
  const machineLabel=()=>p.machineName?.trim() || p.repo.peerId || (p.remote?'已配对 PC':'本机');
  const predict=()=>p.repo.predictConfig;
  const config=()=>predict().config();
  const customModel=()=>config().model;
  const customMode=()=>customModel()!==null;
  const isOffline=()=>Boolean(p.offline) || p.repo.disconnected();
  const saving=()=>predict().saving();
  const loading=()=>predict().loading();
  const reloadDisabled=()=>!isOpen() || isOffline() || saving() || loading();
  const controlsDisabled=()=>reloadDisabled() || !predict().loaded();
  const expanded=linkedSignal(()=>{
    void p.repo;
    return false;
  });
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

  const refreshDisabled=()=>controlsDisabled() || !config().enabled || !customMode() || catalog.loading();
  const showSaving=createDelayedReveal(saving);
  const showLoading=createDelayedReveal(()=>!saving() && (loading() || (!expanded() && catalog.loading())));

  const modelSummary=computed(()=>{
    const custom=customModel();
    if(!custom)return '主代理模型 · 最低推理强度';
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

  function handleToggleEnabled(checked:boolean){
    if(controlsDisabled() || checked===config().enabled)return;
    void predict().save({enabled:checked});
  }

  function handleSelectMode(mode:'inherit'|'custom'){
    if(controlsDisabled() || !config().enabled)return;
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
    void predict().save({model:next});
  }

  function handleChangeCustomModel(next:AgentConfig){
    if(controlsDisabled() || !config().enabled || !customMode())return;
    void predict().save({model:next});
  }

  function handleRefresh(){
    if(refreshDisabled())return;
    hapticSelection();
    catalog.refresh(true);
  }

  function reloadConfig(){
    if(reloadDisabled())return;
    void predict().load(true);
  }

  function alertBanner(testID:string,message:()=>string,recovery?:'config'|'models'){
    return <View testID={testID}
      class={`${layoutSpace.rowPad} ${layoutSpace.inlineGap} ${mobile?'':'rounded-lg bg-destructive/10'}`}
      style={mobile
        ? mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16})
        : {borderWidth:1,borderColor:color.tintDangerBorder}}>
      <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
        <View class="shrink-0"><StatusDot tone="danger"/></View>
        <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>
          {message()}
        </Text>
      </View>
      <If when={recovery && (recovery==='config' || !expanded())}>
        <View class="flex-row justify-end">
          <Action size={actionSize} variant="ghost" leadingIcon="refresh" touch={mobile}
            label={recovery==='config'?'重新加载':'刷新模型'}
            disabled={recovery==='config'?reloadDisabled():refreshDisabled()}
            onPress={recovery==='config'?reloadConfig:handleRefresh}/>
        </View>
      </If>
    </View>;
  }

  return <View testID="composer-predict-settings" class={layoutSpace.inlineGap}>
    <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap} px-1`}>
      <Text role="header" accessibilityLevel={3} class={headingClass}>输入栏预测</Text>
      <If when={!p.hideMachineBadge}>
        <View class="px-2 py-1 rounded-md bg-muted/75" style={{minWidth:0,flexShrink:1}}>
          <Text class={captionClass}>{machineLabel()}</Text>
        </View>
      </If>
      <If when={showSaving() || showLoading()}>
        <View accessibilityLiveRegion="polite" class={`flex-row items-center ${layoutSpace.inlineGap} shrink-0`}>
          <Spinner size={12} tone="muted"/>
          <Text class={captionClass}>{saving()?'正在保存':loading()?'正在读取设置':'正在读取模型'}</Text>
        </View>
      </If>
    </View>

    <View testID="composer-predict-card"
      class={mobile?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:sectionClass}
      style={mobile?mobileMinimalCardSurface():undefined}>
      <View class="flex-row items-center justify-between gap-3">
        <View class="flex-1 gap-1" style={{minWidth:0}}>
          <Text class={`${typeClass.label} text-foreground`}>自动预测下一句</Text>
          <If when={p.hideMachineBadge && !mobile}>
            <Text class={captionClass}>目标机器 {machineLabel()}</Text>
          </If>
          <Text class={captionClass} style={mobile?undefined:dialogStyles.description}>
            {mobile?'会话空闲且输入框为空时，轻点建议填入':'会话空闲且输入框为空时，按 Tab 填入建议'}
          </Text>
        </View>
        <View class="shrink-0">
          <AppSwitch
            checked={predict().loaded() && config().enabled}
            disabled={controlsDisabled()}
            accessibilityLabel={`${machineLabel()} 输入栏预测`}
            onChange={e=>handleToggleEnabled(e.checked)}/>
        </View>
      </View>

      <If when={isOffline()}>
        <View testID="composer-predict-offline-hint"
          class={`flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} ${mobile?'':'rounded-lg bg-sidebar/55 border border-border/70'}`}
          style={mobile?mobileMinimalCardSurface({level:'inset'}):undefined}>
          <View class="shrink-0"><StatusDot tone="muted"/></View>
          <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-foreground`} style={{minWidth:0}}>
            {predict().loaded()?'已离线，重新连接后可修改预测设置':'已离线，重新连接后才能读取预测设置'}
          </Text>
        </View>
      </If>

      <If when={predict().error()}>
        {message=>alertBanner('composer-predict-error',()=>predict().errorKind()==='save'
          ? `保存失败，界面已恢复上次确认的设置。\n${message()}`
          : `读取预测设置失败。\n${message()}`,'config')}
      </If>

      <If when={predict().loaded()}>
        <View class="pt-3 border-t border-border/60">
          <View class="flex-row items-center gap-2">
            <View class="flex-1 gap-1" style={{minWidth:0}}>
              <Text class={`${typeClass.label} text-foreground`}>预测模型</Text>
              <If when={!expanded() || !config().enabled}><Text class={captionClass}>{modelSummary()}</Text></If>
            </View>
            <If when={config().enabled}>
              <Action variant="ghost" size="sm" touch={mobile} expanded={expanded()}
                trailingIcon={expanded()?'chevronUp':'chevronDown'}
                label={expanded()?'收起':'配置模型'}
                accessibilityLabel={expanded()?'收起预测模型配置':'展开预测模型配置'}
                onPress={()=>expanded.set(!expanded())}/>
            </If>
          </View>
          <If when={config().enabled}>
            <If when={catalog.error()}>
              {message=><View class="pt-3">
                {alertBanner('composer-predict-catalog-error',()=>`读取模型列表失败。\n${message()}`,'models')}
              </View>}
            </If>
            <If when={catalog.warning()}>
              {message=><View class="pt-3">{alertBanner('composer-predict-unavailable',message)}</View>}
            </If>
            <Collapsible open={expanded()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
              <View class={mobile?"pt-1 gap-2":"pt-3 gap-3"}>
                <RadioGroup axis="vertical" accessibilityLabel="预测模型设置" class={mobile?layoutSpace.tightGap:layoutSpace.inlineGap}>
                  <RadioOption compact={mobile} checked={!customMode()} disabled={controlsDisabled()} label="沿用主代理模型（最低推理强度）"
                    onSelect={()=>handleSelectMode('inherit')}/>
                  <RadioOption compact={mobile} checked={customMode()} disabled={controlsDisabled()} label="指定预测模型"
                    onSelect={()=>handleSelectMode('custom')}/>
                </RadioGroup>

                <If when={customModel()}>{custom=>
                  <AgentModelPicker
                    testID="composer-predict-custom-model"
                    class="gap-3 pt-2 border-t border-border/50"
                    config={custom()}
                    catalog={catalog}
                    disabled={controlsDisabled()}
                    layout={stackedPicker()?'stacked':'cascade'}
                    softSurface={mobile}
                    touch={mobile}
                    compactRowText
                    dimWhenDisabled
                    providerAccessibilityLabel="预测代理引擎"
                    showModelsLoadingAndEmpty
                    fallbackModelShortName
                    cascadeMinHeight={124}
                    cascadeModelFlex={1.3}
                    cascadeMaxHeight={180}
                    refreshIcon
                    refreshSize={actionSize}
                    refreshDisabled={refreshDisabled()}
                    refreshHint={isOffline()?'离线时无法刷新模型列表':'刷新可用模型列表'}
                    onRefresh={handleRefresh}
                    renderAlert={()=>null}
                    testIDs={{
                      cascadePanel:'composer-predict-cascade-panel',
                      cascadeModels:'composer-predict-models',
                      cascadeEfforts:'composer-predict-efforts',
                      mobileModels:'composer-predict-mobile-models',
                      mobileEfforts:'composer-predict-mobile-efforts'
                    }}
                    onChange={handleChangeCustomModel}/>
                }</If>
              </View>
            }/>
          </If>
        </View>
      </If>
    </View>
  </View>;
}
