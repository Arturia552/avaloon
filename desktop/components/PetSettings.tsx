import {cleanup,computed,effect,keymap,platform,signal,Text,untracked,View} from 'nsh';
import {
  Action,
  AppNumberInput,
  AppSwitch,
  Radio,
  RadioGroup,
  Spinner,
  StatusDot,
  captionClass,
  codeFont,
  color,
  dialogStyles,
  focusRingClass,
  hapticSelection,
  isMobilePlatform,
  layoutSpace,
  mobileMinimalCardSurface,
  mobileTouchSize,
  pressScale,
  pressTransition,
  pushToast,
  typeClass,
  typeScale
} from '../../shared/ui';
import type {AgentConfig,Provider} from '../../shared/agents';
import {petFocusModeLabel,type PetFocusMode} from '../../shared/pet';
import type {PetStore} from '../store/petStore';
import type {RepoStore} from '../store/repoStore';
import {
  AgentModelPicker,
  createAgentModelCatalog,
  formatAgentModelShort,
  formatEffortLabel,
  formatModelShortName,
  providerLabels
} from './AgentModelPicker';

export type PetSettingsProps={
  pet:PetStore;
  repo:RepoStore;
  open?:boolean;
  inSheet?:boolean;
  remote?:boolean;
  compact?:boolean;
  offline?:boolean;
  machineName?:string;
  refreshSeq?:()=>number;
};

const FOCUS_OPTIONS:readonly {mode:PetFocusMode;detail:string}[]=[
  {mode:'active',detail:'自由巡游并攀爬控件地形，检测到打字或看 Diff 时自动避让正文区'},
  {mode:'edge',detail:'仅贴窗口边缘或任务栏守望，关闭主动气泡，保留极光分身与告警探头'},
  {mode:'hidden',detail:'彻底隐藏猫灵与分身群，录屏演示零打扰'}
];

const sectionClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;
const titleClass=`${typeClass.label} font-semibold text-muted-foreground`;

function QuotaNumberField(p:{
  label:string;
  accessibilityLabel:string;
  min:number;
  max:number;
  step:number;
  value:()=>number;
  offline:()=>boolean;
  vertical:()=>boolean;
  onCommit:(next:number)=>void;
}){
  const editing=signal(false);
  const draft=signal<number|null>(untracked(p.value));

  effect(()=>{
    const synced=p.value();
    if(!untracked(editing))draft.set(synced);
  });

  function clamp(n:number):number{
    return Math.max(p.min,Math.min(p.max,Math.round(n)));
  }

  function commit(raw:number|null){
    const current=untracked(p.value);
    if(raw===null || !Number.isFinite(raw)){
      draft.set(current);
      return;
    }
    const clamped=clamp(raw);
    draft.set(clamped);
    if(clamped!==current){
      p.onCommit(clamped);
    }
  }

  return <View class={p.vertical()?'gap-1':'flex-1 gap-1'}>
    <Text class={captionClass}>{p.label}</Text>
    <AppNumberInput
      accessibilityLabel={p.accessibilityLabel}
      min={p.min}
      max={p.max}
      step={p.step}
      disabled={p.offline()}
      value={draft()}
      onFocus={()=>{
        editing.set(true);
        draft.set(untracked(p.value));
      }}
      onChange={e=>{
        draft.set(e.value);
        if(!untracked(editing) && e.value!==null && Number.isFinite(e.value)){
          commit(e.value);
        }
      }}
      onSubmit={e=>{
        commit(e.value);
      }}
      onBlur={()=>{
        editing.set(false);
        commit(untracked(draft));
      }}/>
  </View>;
}

/** Settings card for the Avaloon symbiotic pet mirroring ComposerPredictSettings styling and quota guardrails. */
export function PetSettings(p:PetSettingsProps){
  let closed=false;
  cleanup(()=>{closed=true;});

  const lastCustomByMachine=new Map<string,AgentConfig>();
  const previewingSound=signal(false);

  async function handlePreviewSound(){
    if(untracked(previewingSound))return;
    hapticSelection();
    previewingSound.set(true);
    try{
      const ok=await p.pet.previewSound('gift');
      if(!ok && !closed){
        pushToast('当前设备暂不支持播放提示音','default');
      }
    }finally{
      if(!closed)previewingSound.set(false);
    }
  }

  const isOpen=()=>p.open!==false;
  const minimalCard=()=>Boolean(p.inSheet || p.remote || isMobilePlatform());
  const touch=()=>Boolean(p.inSheet || p.remote || !platform.desktop);
  const stackedPicker=()=>minimalCard() || !!p.compact;
  const machineKey=()=>p.repo.peerId || 'local';
  const machineLabel=()=>p.machineName?.trim() || '';
  const config=()=>p.pet.config();
  const customModel=()=>config().model;
  const customMode=()=>customModel()!==null;
  const isOffline=()=>Boolean(p.offline) || p.pet.offline();
  const saving=()=>p.pet.saving();
  const loading=()=>p.pet.loading();
  const controlsDisabled=()=>isOffline() || saving();
  const catalogRoot=computed(()=>p.repo.activeRepo() || p.repo.repos()[0] || '');

  effect(()=>{
    const store=p.pet;
    if(!isOpen() || isOffline())return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled || closed)return;
      if(untracked(isOpen) && !untracked(isOffline) && untracked(()=>p.pet)===store){
        void store.load(false);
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

  function handleSelectModelMode(mode:'inherit'|'custom'){
    if(controlsDisabled())return;
    const cur=customModel();
    if(mode==='inherit'){
      if(cur===null)return;
      lastCustomByMachine.set(machineKey(),{...cur});
      void p.pet.configure({model:null});
      return;
    }
    if(cur!==null)return;
    const remembered=lastCustomByMachine.get(machineKey());
    const fallbackProvider:Provider=remembered?.provider??untracked(()=>p.repo.agents().lead.provider)??'codex';
    const next:AgentConfig=remembered?{...remembered}:{provider:fallbackProvider,model:null,effort:null};
    lastCustomByMachine.set(machineKey(),next);
    void p.pet.configure({model:next});
  }

  function handleChangeCustomModel(next:AgentConfig){
    if(controlsDisabled())return;
    lastCustomByMachine.set(machineKey(),next);
    void p.pet.configure({model:next});
  }

  function handleRefresh(){
    if(isOffline())return;
    hapticSelection();
    catalog.refresh(true);
    void p.pet.load(true);
  }

  const description=()=>minimalCard()?undefined:dialogStyles.description;
  const subLabelClass=()=>minimalCard()
    ? `${typeClass.label} font-semibold text-foreground`
    : `${typeClass.caption} font-medium text-muted-foreground`;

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

  function radioCard(opt:{checked:()=>boolean;label:string;detail:()=>string;onSelect:()=>void}){
    const radioSurface=()=>minimalCard()
      ? (opt.checked()
        ? 'px-3 py-2.5 rounded-xl border bg-action-soft border-action-soft-foreground/45 '
        : 'px-3 py-2.5 rounded-xl border bg-background/55 border-border/60 active:bg-muted ')
      : (opt.checked()
        ? 'px-3 py-2 rounded-lg border bg-accent/75 border-primary/45 '
        : 'px-3 py-2 rounded-lg border bg-sidebar/40 border-border/70 hover:bg-muted/70 ');
    return <Radio
      checked={opt.checked()}
      disabled={controlsDisabled()}
      accessibilityLabel={opt.label}
      onChange={e=>{if(e.checked){hapticSelection();opt.onSelect();}}}
      activeStyle={controlsDisabled()?undefined:pressScale()}
      class={'flex-row items-start gap-2.5 '+radioSurface()+'disabled:opacity-50 '+focusRingClass}
      style={{minHeight:minimalCard()?(mobileTouchSize()??44):40,...pressTransition()}}>
      <View class="mt-0.5 w-4 h-4 rounded-full items-center justify-center shrink-0"
        classList={minimalCard()
          ? {'border-action-soft-foreground':opt.checked(),'border-muted-foreground':!opt.checked()}
          : {'border-primary':opt.checked(),'border-muted-foreground':!opt.checked()}}
        style={{borderWidth:1.5}}>
        <If when={opt.checked()}>
          <View class={'w-2 h-2 rounded-full '+(minimalCard()?'bg-action-soft-foreground':'bg-primary')}/>
        </If>
      </View>
      <View class="flex-1 gap-0.5" style={{minWidth:0}}>
        <Text
          classList={minimalCard()
            ? {'text-action-soft-foreground':opt.checked(),'text-foreground':!opt.checked()}
            : {'text-foreground':true}}
          style={{...typeScale.label,fontWeight:opt.checked()?600:500,minWidth:0}}>
          {opt.label}
        </Text>
        <Text
          class={minimalCard() && opt.checked()?`${typeClass.caption} text-action-soft-foreground/80`:captionClass}
          style={{minWidth:0}}>
          {opt.detail()}
        </Text>
      </View>
    </Radio>;
  }

  return <View testID="pet-settings" class="gap-2">
    <View class="flex-row flex-wrap items-center justify-between gap-2 px-1">
      <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
        <Text role="header" accessibilityLevel={3} class={titleClass}>共生猫灵</Text>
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
            <Text class={captionClass}>离线本地静歇</Text>
          </View>
        </If>
      }>
        <View accessibilityLiveRegion="polite" class="flex-row items-center gap-1.5 shrink-0">
          <Spinner size={12} tone="muted"/>
          <Text class={captionClass}>{saving()?'正在保存':'读取中'}</Text>
        </View>
      </If>
    </View>

    <View testID="pet-settings-card"
      class={minimalCard()?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:sectionClass}
      style={minimalCard()?mobileMinimalCardSurface():undefined}>
      <View class="flex-row items-center justify-between gap-3">
        <View class="flex-1 gap-1" style={{minWidth:0}}>
          <Text class={`${minimalCard()?typeClass.heading:`${typeClass.label} font-semibold`} text-foreground`}>
            开启 Avaloon 共生猫灵
          </Text>
          <Text class={captionClass} style={description()}>
            60fps 原生矢量猫灵与极光分身群，严格只读感知仓库与任务，绝不自动改代码或发送消息
          </Text>
        </View>
        <View class="shrink-0">
          <AppSwitch
            checked={config().enabled}
            disabled={controlsDisabled()}
            accessibilityLabel="开启共生猫灵"
            onChange={e=>{if(e.checked!==config().enabled)void p.pet.configure({enabled:e.checked});}}/>
        </View>
      </View>

      <If when={isOffline()?'':p.pet.error()}>
        {message=>alertBanner('pet-settings-error',message,()=>void p.pet.load(true))}
      </If>

      <If when={config().enabled}>
        <View class="gap-3 pt-3 border-t border-border/60">
          <View class="gap-2">
            <Text class={subLabelClass()}>专注姿态</Text>
            <RadioGroup accessibilityLabel="猫灵专注姿态" class="gap-2">
              <Each of={FOCUS_OPTIONS} key={o=>o.mode}>{opt=>
                radioCard({
                  checked:()=>config().focusMode===opt().mode,
                  label:petFocusModeLabel(opt().mode),
                  detail:()=>opt().detail,
                  onSelect:()=>{p.pet.setFocusMode(opt().mode);}
                })
              }</Each>
            </RadioGroup>
          </View>

          <View class="gap-2.5 pt-2 border-t border-border/50">
            <If when={platform.desktop}>
              <View class="flex-row items-center justify-between gap-3">
                <View class="flex-1 gap-0.5" style={{minWidth:0}}>
                  <Text class={`${typeClass.label} font-medium text-foreground`}>收进托盘时自动破壁悬浮</Text>
                  <Text class={captionClass}>关闭主窗口转入托盘后，猫灵跃出至 Windows 桌面守望并探头提醒</Text>
                </View>
                <AppSwitch
                  checked={config().autoEscapeOnTray}
                  disabled={controlsDisabled()}
                  accessibilityLabel="托盘自动破壁悬浮"
                  onChange={e=>{void p.pet.configure({autoEscapeOnTray:e.checked});}}/>
              </View>
              <View class="flex-row items-center justify-between gap-3">
                <View class="flex-1 gap-0.5" style={{minWidth:0}}>
                  <Text class={`${typeClass.label} font-medium text-foreground`}>录屏与共享屏幕自动隐身</Text>
                  <Text class={captionClass}>仅保存在本机，Windows 破壁叠加窗在录屏与会议共享时自动隐身</Text>
                </View>
                <AppSwitch
                  checked={p.pet.hideInCapture()}
                  accessibilityLabel="录屏与共享屏幕自动隐身"
                  onChange={e=>{hapticSelection();p.pet.setHideInCapture(e.checked);}}/>
              </View>
            </If>
            <View testID="pet-eyecare-setting" class="flex-row items-center justify-between gap-3">
              <View class="flex-1 gap-0.5" style={{minWidth:0}}>
                <Text class={`${typeClass.label} font-medium text-foreground`}>专注护眼轻提醒</Text>
                <Text class={captionClass}>仅保存在本机，活跃姿态连续专注满 50 分钟时由猫灵伸懒腰轻声提醒，空闲 5 分钟自动重置，不弹窗不抢焦点</Text>
              </View>
              <AppSwitch
                checked={p.pet.eyeCareEnabled()}
                accessibilityLabel="专注护眼轻提醒"
                onChange={e=>{hapticSelection();p.pet.setEyeCareEnabled(e.checked);}}/>
            </View>
            <View class="flex-row items-center justify-between gap-3">
              <View class="flex-1 gap-0.5" style={{minWidth:0}}>
                <Text class={`${typeClass.label} font-medium text-foreground`}>轻柔音效反馈</Text>
                <Text class={captionClass}>默认关闭，开启后在抚摸、投喂与交付欢庆时播放轻柔呼噜或极光音</Text>
              </View>
              <View class="flex-row items-center gap-2 shrink-0">
                <Action size="sm" variant="secondary" compact touch={touch()}
                  leadingIcon="play"
                  busy={previewingSound()} busyLabel="试听中"
                  label="试听"
                  onPress={()=>void handlePreviewSound()}/>
                <AppSwitch
                  checked={config().soundEnabled}
                  disabled={controlsDisabled()}
                  accessibilityLabel="轻柔音效反馈"
                  onChange={e=>{void p.pet.configure({soundEnabled:e.checked});}}/>
              </View>
            </View>
          </View>

          <View class="gap-2 pt-2 border-t border-border/50">
            <View class="flex-row items-center justify-between gap-2">
              <Text class={subLabelClass()}>AI 意识层模型</Text>
              <If when={customMode() && !!customSummary()}>
                <Text class={captionClass}
                  style={{minWidth:0,flexShrink:1,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
                  {customSummary()}
                </Text>
              </If>
            </View>
            <RadioGroup accessibilityLabel="猫灵 AI 模型" class="gap-2">
              {radioCard({
                checked:()=>!customMode(),
                label:'沿用本机默认轻量模型',
                detail:()=>'自动复用本机已登录代理并以低推理强度运行，隔离复盘主耗时',
                onSelect:()=>handleSelectModelMode('inherit')
              })}
              {radioCard({
                checked:customMode,
                label:'指定猫灵专属模型',
                detail:()=>customMode() && customSummary()
                  ? customSummary()
                  : '单独为猫灵指定 Codex / Antigravity 模型与推理强度',
                onSelect:()=>handleSelectModelMode('custom')
              })}
            </RadioGroup>

            <If when={customModel()}>{custom=>
              <AgentModelPicker
                testID="pet-custom-model"
                class="gap-3 pt-2 border-t border-border/50"
                config={custom()}
                catalog={catalog}
                disabled={controlsDisabled()}
                layout={stackedPicker()?'stacked':'cascade'}
                softSurface={minimalCard()}
                touch={touch()}
                compactRowText
                dimWhenDisabled
                providerAccessibilityLabel="猫灵代理引擎"
                showModelsLoadingAndEmpty
                fallbackModelShortName
                cascadeMinHeight={124}
                cascadeModelFlex={1.3}
                cascadeMaxHeight={180}
                refreshIcon
                refreshBusy={catalog.loading() || loading()}
                refreshDisabled={isOffline() || saving()}
                refreshHint={isOffline()?'离线时无法刷新模型列表':'刷新猫灵配置与可用模型列表'}
                onRefresh={handleRefresh}
                renderAlert={(id,message)=>alertBanner(id,message)}
                onChange={handleChangeCustomModel}/>
            }</If>
          </View>

          <View class="gap-2 pt-2 border-t border-border/50">
            <View class="flex-row items-center justify-between gap-2">
              <Text class={subLabelClass()}>后台冷却与额度护栏</Text>
              <Text class={captionClass}>
                {`本小时 ${p.pet.profile().quota.hourlyUsed}/${config().hourlyLimit} · 今日 ${p.pet.profile().quota.dailyUsed}/${config().dailyLimit}`}
              </Text>
            </View>
            <Text class={captionClass}>
              达到上限或低配额时自动静默降级为纯本地 60fps 物理本能与极光分身，零额外 Token 消耗。
            </Text>
            <View class={minimalCard()?'gap-2':'flex-row items-center gap-3'}>
              <QuotaNumberField
                label="后台冷却 (秒)"
                accessibilityLabel="后台冷却秒数"
                min={10} max={3600} step={10}
                value={()=>config().cooldownSec}
                offline={isOffline}
                vertical={minimalCard}
                onCommit={v=>{void p.pet.configure({cooldownSec:v});}}/>
              <QuotaNumberField
                label="每小时上限"
                accessibilityLabel="每小时自动思考上限"
                min={0} max={120} step={2}
                value={()=>config().hourlyLimit}
                offline={isOffline}
                vertical={minimalCard}
                onCommit={v=>{void p.pet.configure({hourlyLimit:v});}}/>
              <QuotaNumberField
                label="每日上限"
                accessibilityLabel="每日自动思考上限"
                min={0} max={600} step={5}
                value={()=>config().dailyLimit}
                offline={isOffline}
                vertical={minimalCard}
                onCommit={v=>{void p.pet.configure({dailyLimit:v});}}/>
            </View>
          </View>

          <If when={platform.desktop}>
            <View testID="pet-shortcuts-card" class="gap-2 pt-2 border-t border-border/50">
              <Text class={subLabelClass()}>快捷键</Text>
              <View class="rounded-lg bg-sidebar/50 border border-border/60 px-3 py-2 gap-1.5">
                <View class="flex-row items-center justify-between gap-2">
                  <Text class={captionClass}>一键隐匿 / 恢复猫灵（全局）</Text>
                  <View class="px-1.5 py-0.5 rounded bg-muted">
                    <Text class={`${typeClass.micro} text-foreground`} style={codeFont}>{keymap.label('alt+shift+p')}</Text>
                  </View>
                </View>
                <View class="flex-row items-center justify-between gap-2">
                  <Text class={captionClass}>打开 / 收起耳语速聊面板</Text>
                  <View class="px-1.5 py-0.5 rounded bg-muted">
                    <Text class={`${typeClass.micro} text-foreground`} style={codeFont}>{keymap.label('alt+shift+w')}</Text>
                  </View>
                </View>
                <View class="flex-row items-center justify-between gap-2">
                  <Text class={captionClass}>显式读取剪贴板并投喂猫灵</Text>
                  <View class="px-1.5 py-0.5 rounded bg-muted">
                    <Text class={`${typeClass.micro} text-foreground`} style={codeFont}>{keymap.label('alt+shift+f')}</Text>
                  </View>
                </View>
              </View>
            </View>
          </If>
        </View>
      </If>
    </View>
  </View>;
}
