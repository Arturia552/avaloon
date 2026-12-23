import {computed,lifecycle,linkedSignal,platform,Text,View} from 'nsh';
import {Button,MenuItem} from 'nsh/base';
import {
  Action,AppMenuItem,AppMenuSeparator,AppPopover,AppSwitch,Glyph,Spinner,
  chatType,focusRingClass,hapticSelection,layoutSpace,mobileTouchSize,pressScale,pressTransition,radius,space,typeClass,typeScale,type SymbolName
} from '../../shared/ui';
import {effectiveReviewer} from '../../shared/agents';
import {canResumeRequirement,skipFullVerificationOf,skipModuleVerificationOf,type RepoStore} from '../store/repoStore';
import {formatAgentModelShort} from './SessionAgentFields';

const nativeDialogEnableDescription='直连原生 Agent 对话，不触发任务编排；空闲时可随时与编排模式互切';
const nativeDialogActiveDescription='当前为原生对话；关闭即可切回编排模式，继续规划与多代理任务';
const nativeDialogUnavailableDescription='原生对话模式下不可用';
function reviewerDescription(r:RepoStore){
  const custom=r.reviewerConfig();
  if(!custom)return '候选整合后自动审查，提交问题后自动关闭 · 沿用主代理';
  const model=formatAgentModelShort(effectiveReviewer(custom,r.agents().lead));
  return model?`候选整合后自动审查，提交问题后自动关闭 · ${model}`:'候选整合后自动审查，提交问题后自动关闭';
}
const skipModuleDescription='候选整合与简化时跳过模块检查';
const skipFullDescription='合并候选到分支时跳过全量测试';

export type SkipVerificationTarget='module'|'full';

export function createSessionSettingsState(r:RepoStore){
  const req=()=>r.selectedRequirement();
  const hasRequirement=computed(()=>!!r.requirement());
  const execution=computed(()=>req()?.executionState??req()?.state);
  const isDelivered=computed(()=>execution()==='merged' || execution()==='applied');
  const skipModuleVerification=computed(()=>hasRequirement() && !r.sessionReadOnly() && skipModuleVerificationOf(req()));
  const skipFullVerification=computed(()=>hasRequirement() && !r.sessionReadOnly() && skipFullVerificationOf(req()));
  const skipAnyVerification=computed(()=>skipModuleVerification() || skipFullVerification());
  const skipVerification=skipAnyVerification;
  const skipBusy=computed(()=>r.actionBusy('set-skip-verification',r.activeRepo(),r.requirement()));
  const skipDisabled=computed(()=>isDelivered() || r.readOnly() || skipBusy() ||
    (r.mobile && (lifecycle()!=='active' || r.disconnected())));
  return {
    hasRequirement,execution,isDelivered,
    skipModuleVerification,skipFullVerification,skipAnyVerification,skipVerification,
    skipBusy,skipDisabled
  };
}

function SettingToggleItem(p:{
  label:string;
  description:string;
  checked:boolean;
  busy:boolean;
  disabled:boolean;
  warningTone?:boolean;
  onSelect:()=>void;
}){
  const itemMinHeight=()=>mobileTouchSize()??44;
  const titleStyle=platform.desktop?chatType.role:typeScale.heading;
  const descStyle=platform.desktop?typeScale.caption:{fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight};
  return <MenuItem
    checked={p.checked}
    closeOnSelect={false}
    disabled={p.disabled}
    accessibilityLabel={p.label}
    accessibilityDescription={p.busy?'正在保存，'+p.description:p.description}
    onSelect={p.onSelect}
    class={`group flex-row items-start ${platform.desktop?layoutSpace.inlineGap:layoutSpace.cardGap} ${layoutSpace.rowPad} rounded-lg disabled:opacity-55`}
    classList={p.warningTone
      ? {
          'bg-warning/10 hover:bg-warning/15 focus:bg-warning/15 active:bg-warning/20':p.checked,
          'hover:bg-muted focus:bg-muted active:bg-accent':!p.checked
        }
      : {
          'bg-accent/70 hover:bg-accent focus:bg-accent active:bg-accent':p.checked,
          'hover:bg-muted focus:bg-muted active:bg-accent':!p.checked
        }}
    activeStyle={p.disabled?undefined:pressScale()}
    style={{minHeight:itemMinHeight(),borderRadius:radius.md,...pressTransition()}}
    indicatorClass={'mt-0.5 w-[18px] h-[18px] rounded-[5px] items-center justify-center bg-transparent border border-muted-foreground '+(p.warningTone?'checked:border-warning checked:bg-warning':'checked:border-primary checked:bg-primary')}
    indicatorStyle={{flexShrink:0}}
    indicator={
      <If when={p.busy} else={
        <If when={p.checked}>
          <Glyph name="check" size={12} tone="primary"/>
        </If>
      }>
        <Spinner size={12} tone={p.checked?'primary':'muted'}/>
      </If>
    }>
    <View class="flex-1 gap-1" style={{minWidth:0}}>
      <Text class="text-foreground" style={titleStyle}>{p.label}</Text>
      <Text class="text-muted-foreground" style={descStyle}>{p.description}</Text>
    </View>
  </MenuItem>;
}

function PopoverActionRow(p:{
  icon:SymbolName;
  label:string;
  disabled?:boolean;
  onPress:()=>void;
}){
  return <Button
    disabled={p.disabled}
    accessibilityLabel={p.label}
    onPress={()=>{hapticSelection();p.onPress();}}
    class={`flex-row items-center gap-3 px-3 py-1 rounded-lg hover:bg-muted focus:bg-muted active:bg-accent disabled:opacity-45 ${focusRingClass}`}
    activeStyle={p.disabled?undefined:pressScale()}
    style={{minHeight:mobileTouchSize()??38,borderRadius:radius.md,...pressTransition()}}>
    <View accessible={false} class="w-5 items-center justify-center" style={{flexShrink:0}}>
      <Glyph name={p.icon} size={16} tone="default"/>
    </View>
    <Text class="text-foreground" style={{flexShrink:1,fontSize:typeScale.heading.fontSize,lineHeight:typeScale.heading.lineHeight,fontWeight:500}}>
      {p.label}
    </Text>
  </Button>;
}

function PopoverSettingSwitch(p:{
  label:string;
  description:string;
  checked:boolean;
  busy:boolean;
  disabled:boolean;
  warningTone?:boolean;
  onChange:(checked:boolean)=>void;
}){
  return <View
    class={`flex-row items-center gap-2 ${layoutSpace.rowPad} rounded-lg`}
    classList={p.warningTone
      ? {
          'bg-warning/10 hover:bg-warning/15':p.checked,
          'hover:bg-muted':!p.checked
        }
      : {
          'bg-accent/70 hover:bg-accent':p.checked,
          'hover:bg-muted':!p.checked
        }}
    style={{minHeight:mobileTouchSize()??44,borderRadius:radius.md,...pressTransition()}}>
    <View class="flex-1" style={{minWidth:0}}>
      <AppSwitch
        checked={p.checked}
        disabled={p.disabled}
        accessibilityLabel={p.label}
        onChange={e=>p.onChange(e.checked)}>
        <View class="flex-1 gap-1" style={{minWidth:0}}>
          <Text class="text-foreground" style={chatType.role}>{p.label}</Text>
          <Text class="text-muted-foreground" style={typeScale.caption}>{p.busy?'正在保存，'+p.description:p.description}</Text>
        </View>
      </AppSwitch>
    </View>
    <If when={p.busy}>
      <View style={{flexShrink:0}}><Spinner size={12} tone={p.checked?'primary':'muted'}/></View>
    </If>
  </View>;
}

export function createSessionSettingsControls(r:RepoStore){
  const base=createSessionSettingsState(r);
  const canResume=computed(()=>!r.mobile && !r.sessionReadOnly() && canResumeRequirement(r.selectedRequirement(),r.enabledSessionTasks()));
  const executionDisabled=()=>r.readOnly() || r.disconnected() || r.discussing() ||
    !!r.selectedRequirement()?.stopping || r.actionBusy('stop') || r.actionBusy('stop-analysis');
  const modeError=()=>r.sessionModeError(!r.sessionReadOnly());
  const readOnlyBusy=()=>r.actionBusy('set-read-only',r.activeRepo(),r.requirement());
  const modeDisabled=()=>r.busy() || r.disconnected() || !!modeError();
  const readOnlyDescription=()=>modeError() || (r.sessionReadOnly()?nativeDialogActiveDescription:nativeDialogEnableDescription);
  const reviewerEnabled=computed(()=>r.reviewerEnabled());
  const reviewerBusy=computed(()=>r.actionBusy('set-reviewer-enabled',r.activeRepo(),r.requirement()));
  const reviewerDisabled=computed(()=>base.isDelivered() || (!base.hasRequirement() && r.busy()) || r.readOnly() || reviewerBusy());

  function setReadOnly(next:boolean){
    if(modeDisabled())return;
    void r.setSessionReadOnly(next);
  }
  function setReviewer(next:boolean){
    if(reviewerDisabled())return;
    void r.setReviewerEnabled(next);
  }
  function setSkipModuleVerification(next:boolean){
    if(base.skipDisabled())return;
    void r.setSkipVerification({module:next});
  }
  function setSkipFullVerification(next:boolean){
    if(base.skipDisabled())return;
    void r.setSkipVerification({full:next});
  }
  function setSkipVerification(next:boolean|{module?:boolean;full?:boolean}){
    if(base.skipDisabled())return;
    void r.setSkipVerification(next);
  }

  return {
    ...base,
    canResume,executionDisabled,readOnlyBusy,modeDisabled,readOnlyDescription,
    reviewerEnabled,reviewerBusy,reviewerDisabled,
    setReadOnly,setReviewer,setSkipModuleVerification,setSkipFullVerification,setSkipVerification
  };
}

export function SessionSettingsMenuItems(p:{repo:RepoStore;open:()=>boolean;onRestore:(target:SkipVerificationTarget)=>void}){
  const r=p.repo;
  const s=createSessionSettingsControls(r);

  return <>
    <If when={!s.isDelivered() && !r.mobile && !r.sessionReadOnly() && s.execution()==='running'}>
      <>
        <AppMenuItem icon="pause" label="暂停执行" disabled={s.executionDisabled() || r.actionBusy('pause')}
          onSelect={()=>void r.sendCoordinator('pause','')}/>
        <AppMenuSeparator/>
      </>
    </If>
    <If when={!s.isDelivered() && s.canResume()}>
      <>
        <AppMenuItem icon="play" label="继续执行" disabled={s.executionDisabled() || r.busy()}
          onSelect={()=>void r.sendCoordinator('resume','')}/>
        <AppMenuSeparator/>
      </>
    </If>
    <SettingToggleItem
      label="原生对话"
      description={s.readOnlyDescription()}
      checked={r.sessionReadOnly()}
      busy={s.readOnlyBusy()}
      disabled={s.modeDisabled()}
      onSelect={()=>{
        if(s.modeDisabled())return;
        hapticSelection();
        s.setReadOnly(!r.sessionReadOnly());
      }}/>
    <If when={!s.isDelivered()}>
      <>
        <SettingToggleItem
          label="启用 AI 代码审查"
          description={r.sessionReadOnly()?nativeDialogUnavailableDescription:reviewerDescription(r)}
          checked={!r.sessionReadOnly() && s.reviewerEnabled()}
          busy={s.reviewerBusy()}
          disabled={r.sessionReadOnly() || s.reviewerDisabled()}
          onSelect={()=>{
            if(r.sessionReadOnly() || s.reviewerDisabled())return;
            hapticSelection();
            s.setReviewer(!s.reviewerEnabled());
          }}/>

        <If when={s.hasRequirement()}>
          <>
            <AppMenuSeparator/>
            <SettingToggleItem
              label="跳过模块检查"
              description={r.sessionReadOnly()?nativeDialogUnavailableDescription:skipModuleDescription}
              checked={!r.sessionReadOnly() && s.skipModuleVerification()}
              busy={s.skipBusy()}
              disabled={r.sessionReadOnly() || s.skipDisabled()}
              warningTone
              onSelect={()=>{
                if(!p.open() || s.skipDisabled() || !s.hasRequirement() || r.sessionReadOnly())return;
                const next=!s.skipModuleVerification();
                if(r.mobile && !next)return p.onRestore('module');
                hapticSelection();
                s.setSkipModuleVerification(next);
              }}/>
            <SettingToggleItem
              label="跳过全量测试"
              description={r.sessionReadOnly()?nativeDialogUnavailableDescription:skipFullDescription}
              checked={!r.sessionReadOnly() && s.skipFullVerification()}
              busy={s.skipBusy()}
              disabled={r.sessionReadOnly() || s.skipDisabled()}
              warningTone
              onSelect={()=>{
                if(!p.open() || s.skipDisabled() || !s.hasRequirement() || r.sessionReadOnly())return;
                const next=!s.skipFullVerification();
                if(r.mobile && !next)return p.onRestore('full');
                hapticSelection();
                s.setSkipFullVerification(next);
              }}/>
          </>
        </If>
      </>
    </If>
  </>;
}

export function SessionSettingsPopover(p:{repo:RepoStore;compact:()=>boolean;offset:()=>number}){
  const r=p.repo;
  const s=createSessionSettingsControls(r);
  const open=linkedSignal(()=>{
    void s.isDelivered();
    return false;
  });

  const skipSummary=()=>{
    if(s.isDelivered())return '';
    const mod=s.skipModuleVerification(),full=s.skipFullVerification();
    if(mod && full)return '已开启跳过验证';
    if(mod)return '已开启跳过模块检查';
    if(full)return '已开启跳过全量测试';
    return '';
  };
  const triggerLabel=()=>skipSummary()?'会话设置，'+skipSummary():'会话设置';
  const triggerHint=()=>skipSummary()?'会话设置 · '+skipSummary():'会话设置';

  return <AppPopover open={open()} onOpenChange={e=>{
    if(e.open)r.blurComposer();
    open.set(e.open);
  }} placement="top" align="start" offset={p.offset()} margin={space.md} width={296}
    trigger={<Action variant="ghost" centered touch={p.compact()} shape="composer" icon="settings"
      label={triggerLabel()} hint={triggerHint()} expanded={open()}
      dot={!s.isDelivered() && s.skipAnyVerification()?'warning':undefined} dotTestID="session-settings-warning-dot"/>}>
    <View class={layoutSpace.tightGap}>
      <If when={!s.isDelivered() && !r.mobile && !r.sessionReadOnly() && s.execution()==='running'}>
        <>
          <PopoverActionRow icon="pause" label="暂停执行" disabled={s.executionDisabled() || r.actionBusy('pause')}
            onPress={()=>{open.set(false);void r.sendCoordinator('pause','');}}/>
          <View accessible={false} class="my-1 border-t border-border/60"/>
        </>
      </If>
      <If when={!s.isDelivered() && s.canResume()}>
        <>
          <PopoverActionRow icon="play" label="继续执行"
            disabled={s.executionDisabled() || r.busy()}
            onPress={()=>{open.set(false);void r.sendCoordinator('resume','');}}/>
          <View accessible={false} class="my-1 border-t border-border/60"/>
        </>
      </If>
      <PopoverSettingSwitch
        label="原生对话"
        description={s.readOnlyDescription()}
        checked={r.sessionReadOnly()}
        busy={s.readOnlyBusy()}
        disabled={s.modeDisabled()}
        onChange={checked=>s.setReadOnly(checked)}/>
      <If when={!r.sessionReadOnly() && !s.isDelivered()}>
        <PopoverSettingSwitch
          label="启用 AI 代码审查"
          description={reviewerDescription(r)}
          checked={s.reviewerEnabled()}
          busy={s.reviewerBusy()}
          disabled={s.reviewerDisabled()}
          onChange={checked=>s.setReviewer(checked)}/>
      </If>
      <If when={s.hasRequirement() && !r.sessionReadOnly() && !s.isDelivered()}>
        <>
          <View accessible={false} class="my-1 border-t border-border/60"/>
          <PopoverSettingSwitch
            label="跳过模块检查"
            description={skipModuleDescription}
            checked={s.skipModuleVerification()}
            busy={s.skipBusy()}
            disabled={s.skipDisabled()}
            warningTone
            onChange={checked=>s.setSkipModuleVerification(checked)}/>
          <PopoverSettingSwitch
            label="跳过全量测试"
            description={skipFullDescription}
            checked={s.skipFullVerification()}
            busy={s.skipBusy()}
            disabled={s.skipDisabled()}
            warningTone
            onChange={checked=>s.setSkipFullVerification(checked)}/>
        </>
      </If>
    </View>
  </AppPopover>;
}
