import {computed,lifecycle,linkedSignal,platform,Text,View,windowSize} from 'nsh';
import {Button} from 'nsh/base';
import {
  APP_SHEET_DETENTS,AppPopover,AppScroll,AppSheet,AppSheetHeader,AppSwitch,Glyph,Spinner,StatusDot,
  chatType,createRetainedOpen,focusRingClass,hapticSelection,layoutSpace,mobileMinimalCardSurface,mobileTouchSize,
  pressScale,pressTransition,radius,space,tooltip,typeClass,typeScale,type SymbolName
} from '../../shared/ui';
import {effectiveReviewer} from '../../shared/agents';
import {canResumeRequirement,skipFullVerificationOf,skipModuleVerificationOf,type RepoStore} from '../store/repoStore';
import {formatAgentModelShort,quietBarTouchHitSlop} from './SessionAgentFields';

const nativeDialogEnableDescription='直连原生 Agent 对话，不触发任务编排；空闲时可随时与编排模式互切';
const nativeDialogActiveDescription='当前为原生对话；关闭即可切回编排模式，继续规划与多代理任务';
function reviewerDescription(r:RepoStore){
  const custom=r.reviewerConfig();
  if(!custom)return '候选整合后自动审查，提交问题后自动关闭 · 沿用主代理';
  const model=formatAgentModelShort(effectiveReviewer(custom,r.agents().lead));
  return model?`候选整合后自动审查，提交问题后自动关闭 · ${model}`:'候选整合后自动审查，提交问题后自动关闭';
}
const skipModuleDescription='候选整合与简化时跳过模块检查';
const skipFullDescription='合并候选到分支时跳过全量测试';

const DESKTOP_OPTIONS_POPOVER_WIDTH=304;

export type SkipVerificationTarget='module'|'full';
export type ExecutionOptionsTone='muted'|'lead'|'warning';
export type ExecutionOptionsSummary={
  label:string;
  tone:ExecutionOptionsTone;
  active:boolean;
  accessibilityLabel:string;
  hint:string;
};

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

export function createSessionSettingsControls(r:RepoStore){
  const base=createSessionSettingsState(r);
  const canPause=computed(()=>!base.isDelivered() && !r.mobile && !r.sessionReadOnly() && base.execution()==='running');
  const canResume=computed(()=>!base.isDelivered() && !r.mobile && !r.sessionReadOnly() && canResumeRequirement(r.selectedRequirement(),r.enabledSessionTasks()));
  const executionDisabled=()=>r.readOnly() || r.disconnected() || r.discussing() ||
    !!r.selectedRequirement()?.stopping || r.actionBusy('stop') || r.actionBusy('stop-analysis');
  const modeError=()=>r.sessionModeError(!r.sessionReadOnly());
  const readOnlyBusy=()=>r.actionBusy('set-read-only',r.activeRepo(),r.requirement());
  const modeDisabled=()=>r.busy() || r.disconnected() || readOnlyBusy() || !!modeError();
  const readOnlyDescription=()=>modeError() || (r.sessionReadOnly()?nativeDialogActiveDescription:nativeDialogEnableDescription);
  const reviewerEnabled=computed(()=>r.reviewerEnabled());
  const reviewerBusy=computed(()=>r.actionBusy('set-reviewer-enabled',r.activeRepo(),r.requirement()));
  const reviewerDisabled=computed(()=>base.isDelivered() || (!base.hasRequirement() && r.busy()) || r.readOnly() ||
    (base.hasRequirement() && r.disconnected()) || reviewerBusy() || (r.mobile && lifecycle()!=='active'));

  function setReadOnly(next:boolean){
    if(modeDisabled())return;
    void r.setSessionReadOnly(next);
  }
  function setReviewer(next:boolean){
    if(reviewerDisabled())return;
    void r.setReviewerEnabled(next);
  }
  function setSkipModuleVerification(next:boolean){
    if(base.skipDisabled() || !base.hasRequirement() || r.sessionReadOnly())return;
    void r.setSkipVerification({module:next});
  }
  function setSkipFullVerification(next:boolean){
    if(base.skipDisabled() || !base.hasRequirement() || r.sessionReadOnly())return;
    void r.setSkipVerification({full:next});
  }
  function setSkipVerification(next:boolean|{module?:boolean;full?:boolean}){
    if(base.skipDisabled() || !base.hasRequirement() || r.sessionReadOnly())return;
    void r.setSkipVerification(next);
  }

  return {
    ...base,
    canPause,canResume,executionDisabled,modeError,readOnlyBusy,modeDisabled,readOnlyDescription,
    reviewerEnabled,reviewerBusy,reviewerDisabled,
    setReadOnly,setReviewer,setSkipModuleVerification,setSkipFullVerification,setSkipVerification
  };
}

export type SessionSettingsControls=ReturnType<typeof createSessionSettingsControls>;

export function resolveExecutionOptionsSummary(input:{
  hasRequirement:boolean;
  skipModuleVerification:boolean;
  skipFullVerification:boolean;
  reviewerEnabled:boolean;
}):ExecutionOptionsSummary{
  const {hasRequirement,skipModuleVerification,skipFullVerification,reviewerEnabled}=input;
  const details:string[]=[];
  let label='';
  let tone:ExecutionOptionsTone='muted';
  let active=false;

  if(skipModuleVerification && skipFullVerification){
    label='已免验证';
    tone='warning';
    active=true;
    details.push('已开启跳过模块检查与全量测试');
  }else if(skipModuleVerification){
    label='跳过模块';
    tone='warning';
    active=true;
    details.push('已开启跳过模块检查');
  }else if(skipFullVerification){
    label='跳过全量';
    tone='warning';
    active=true;
    details.push('已开启跳过全量测试');
  }else if(reviewerEnabled){
    label='AI 审查';
    tone='lead';
    active=true;
  }

  if(reviewerEnabled)details.push('已启用 AI 代码审查');

  const accessibilityLabel=active?'执行选项，'+label:'执行选项';
  const hint=details.length
    ? '执行选项 · '+details.join(' · ')
    : hasRequirement
      ? '执行选项 · 配置 AI 代码审查与跳过验证'
      : '执行选项 · 配置 AI 代码审查';

  return {label,tone,active,accessibilityLabel,hint};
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

function OptionSettingSwitch(p:{
  label:string;
  description:string;
  checked:boolean;
  busy:boolean;
  disabled:boolean;
  warningTone?:boolean;
  inSheet?:boolean;
  onChange:(checked:boolean)=>void;
}){
  const inSheet=!!p.inSheet;
  return <View
    class={`flex-row items-center gap-2 ${inSheet?layoutSpace.cardPadMobile:layoutSpace.rowPad} ${inSheet?'':'rounded-lg'}`}
    classList={p.warningTone
      ? {
          'bg-warning/10':p.checked,
          'hover:bg-warning/15':p.checked && !inSheet,
          'hover:bg-muted':!p.checked && !inSheet
        }
      : {
          'bg-accent/70':p.checked && !inSheet,
          'hover:bg-accent':p.checked && !inSheet,
          'hover:bg-muted':!p.checked && !inSheet
        }}
    style={{minHeight:mobileTouchSize()??44,...(inSheet?{}:{borderRadius:radius.md}),...pressTransition()}}>
    <View class="flex-1" style={{minWidth:0}}>
      <AppSwitch
        checked={p.checked}
        disabled={p.disabled}
        accessibilityLabel={p.label}
        onChange={e=>p.onChange(e.checked)}>
        <View class="flex-1 gap-1" style={{minWidth:0}}>
          <Text class="text-foreground" style={inSheet?typeScale.heading:chatType.role}>{p.label}</Text>
          <Text class="text-muted-foreground" style={typeScale.caption}>{p.busy?'正在保存，'+p.description:p.description}</Text>
        </View>
      </AppSwitch>
    </View>
    <If when={p.busy}>
      <View style={{flexShrink:0}}><Spinner size={12} tone={p.checked && p.warningTone?'warning':p.checked?'lead':'muted'}/></View>
    </If>
  </View>;
}

/** Quiet-bar trigger and desktop popover / mobile bottom sheet for execution options. */
export function ExecutionOptionsTrigger(p:{
  repo:RepoStore;
  controls?:SessionSettingsControls;
  open?:boolean;
  onOpenChange?:(open:boolean)=>void;
}){
  const r=p.repo;
  const s=p.controls??createSessionSettingsControls(r);
  const touch=!platform.desktop;
  const useSheet=()=>r.mobile || touch;
  const localOpen=linkedSignal(()=>{
    void r.draftKey();
    void s.isDelivered();
    void r.sessionReadOnly();
    return false;
  });
  const open=()=>p.open!==undefined?!!p.open:localOpen();
  const sheetRetained=createRetainedOpen(open);
  const setOpen=(next:boolean)=>{
    if(next)r.blurComposer();
    if(p.open===undefined)localOpen.set(next);
    p.onOpenChange?.(next);
  };

  const summary=computed(()=>resolveExecutionOptionsSummary({
    hasRequirement:s.hasRequirement(),
    skipModuleVerification:s.skipModuleVerification(),
    skipFullVerification:s.skipFullVerification(),
    reviewerEnabled:s.reviewerEnabled()
  }));
  const busy=computed(()=>s.skipBusy() || s.reviewerBusy());
  const visualHeight=()=>touch?28:26;
  const popoverWidth=()=>Math.min(DESKTOP_OPTIONS_POPOVER_WIDTH,Math.max(0,windowSize().width-space.md*2));

  const isWarning=()=>summary().tone==='warning';
  const isLead=()=>summary().tone==='lead';
  const isMuted=()=>summary().tone==='muted';
  const hasLabel=()=>summary().label.length>0;
  const triggerHitSlop=()=>{
    if(!touch)return undefined;
    const base=quietBarTouchHitSlop(visualHeight());
    if(!base || hasLabel())return base;
    const target=mobileTouchSize();
    if(!target)return base;
    return {...base,right:Math.max(base.right,target-visualHeight()-base.left)};
  };

  function triggerButton(onPress?:()=>void){
    return <Button
      testID="composer-options-trigger"
      expanded={open()}
      hasPopup
      accessibilityLabel={summary().accessibilityLabel}
      accessibilityHint={summary().hint}
      tooltip={open()?undefined:tooltip(summary().hint)}
      hitSlop={triggerHitSlop()}
      onPress={onPress}
      class={`group flex-row items-center rounded-lg shrink-0 ${focusRingClass}`}
      classList={{
        'gap-1 px-2':hasLabel(),
        'justify-center':!hasLabel(),
        'bg-warning/10 hover:bg-warning/15 active:bg-warning/20':isWarning() && !open(),
        'bg-warning/15':isWarning() && open(),
        'bg-action-soft/80 hover:bg-action-soft active:bg-action-soft-hover':isLead() && !open(),
        'bg-action-soft':isLead() && open(),
        'bg-transparent hover:bg-muted/70 active:bg-accent/75':isMuted() && !open(),
        'bg-muted/85':isMuted() && open()
      }}
      activeStyle={pressScale()}
      style={{minHeight:visualHeight(),minWidth:hasLabel()?undefined:visualHeight(),borderRadius:radius.md,flexShrink:0,...pressTransition()}}>
      <View accessible={false} class="shrink-0">
        <If when={busy()} else={
          <If when={isWarning()} else={
            <If when={isLead()} else={
              <Glyph name="settings" size={touch?14:13} tone={open()?'default':'muted'} animate={false}/>
            }>
              <StatusDot tone="lead"/>
            </If>
          }>
            <StatusDot tone="warning"/>
          </If>
        }>
          <Spinner size={12} tone={isWarning()?'warning':isLead()?'lead':'muted'}/>
        </If>
      </View>
      <If when={hasLabel()}>
        <Text
          class={typeClass.caption+' font-medium'}
          classList={{
            'text-warning':isWarning(),
            'text-lead-ink':isLead(),
            'text-foreground':isMuted() && open(),
            'text-muted-foreground group-hover:text-foreground':isMuted() && !open()
          }}
          style={{numberOfLines:1}}>
          {summary().label}
        </Text>
      </If>
    </Button>;
  }

  function desktopBody(){
    return <View class={layoutSpace.tightGap}>
      <If when={s.canPause()}>
        <>
          <PopoverActionRow icon="pause" label="暂停执行" disabled={s.executionDisabled() || r.actionBusy('pause')}
            onPress={()=>{setOpen(false);void r.sendCoordinator('pause','');}}/>
          <View accessible={false} class="my-1 border-t border-border/60"/>
        </>
      </If>
      <If when={s.canResume()}>
        <>
          <PopoverActionRow icon="play" label="继续执行" disabled={s.executionDisabled() || r.busy()}
            onPress={()=>{setOpen(false);void r.sendCoordinator('resume','');}}/>
          <View accessible={false} class="my-1 border-t border-border/60"/>
        </>
      </If>
      <OptionSettingSwitch
        label="启用 AI 代码审查"
        description={reviewerDescription(r)}
        checked={s.reviewerEnabled()}
        busy={s.reviewerBusy()}
        disabled={s.reviewerDisabled()}
        onChange={checked=>s.setReviewer(checked)}/>
      <If when={s.hasRequirement()}>
        <>
          <View accessible={false} class="my-1 border-t border-border/60"/>
          <OptionSettingSwitch
            label="跳过模块检查"
            description={skipModuleDescription}
            checked={s.skipModuleVerification()}
            busy={s.skipBusy()}
            disabled={s.skipDisabled()}
            warningTone
            onChange={checked=>s.setSkipModuleVerification(checked)}/>
          <OptionSettingSwitch
            label="跳过全量测试"
            description={skipFullDescription}
            checked={s.skipFullVerification()}
            busy={s.skipBusy()}
            disabled={s.skipDisabled()}
            warningTone
            onChange={checked=>s.setSkipFullVerification(checked)}/>
        </>
      </If>
    </View>;
  }

  function sheetBody(){
    return <View class={`${layoutSpace.sheetPad} pt-1 ${layoutSpace.cardGap}`}>
      <View class="overflow-hidden" style={mobileMinimalCardSurface()}>
        <OptionSettingSwitch
          inSheet
          label="启用 AI 代码审查"
          description={reviewerDescription(r)}
          checked={s.reviewerEnabled()}
          busy={s.reviewerBusy()}
          disabled={s.reviewerDisabled()}
          onChange={checked=>s.setReviewer(checked)}/>
      </View>
      <If when={s.hasRequirement()}>
        <View class="overflow-hidden" style={mobileMinimalCardSurface()}>
          <OptionSettingSwitch
            inSheet
            label="跳过模块检查"
            description={skipModuleDescription}
            checked={s.skipModuleVerification()}
            busy={s.skipBusy()}
            disabled={s.skipDisabled()}
            warningTone
            onChange={checked=>s.setSkipModuleVerification(checked)}/>
          <View accessible={false} class="mx-4 border-t border-border/60"/>
          <OptionSettingSwitch
            inSheet
            label="跳过全量测试"
            description={skipFullDescription}
            checked={s.skipFullVerification()}
            busy={s.skipBusy()}
            disabled={s.skipDisabled()}
            warningTone
            onChange={checked=>s.setSkipFullVerification(checked)}/>
        </View>
      </If>
    </View>;
  }

  return <If when={useSheet()} else={
    <AppPopover
      open={open()}
      onOpenChange={e=>setOpen(e.open)}
      placement="top"
      align="start"
      offset={space.sm}
      margin={space.md}
      width={popoverWidth()}
      trigger={triggerButton()}>
      {desktopBody()}
    </AppPopover>
  }>
    <>
      {triggerButton(()=>{hapticSelection();setOpen(true);})}
      <AppSheet
        side="bottom"
        surface="canvas"
        detents={APP_SHEET_DETENTS.compact}
        open={open()}
        accessibilityLabel="执行选项"
        onOpenChange={e=>setOpen(e.open)}
        onClose={sheetRetained.onClose}>
        <If when={sheetRetained.visible()}>
          <View class="flex-1 flex-col" style={{minHeight:0}}>
            <AppSheetHeader title="执行选项" closeLabel="关闭执行选项" onClose={()=>setOpen(false)}/>
            <AppScroll class="flex-1" style={{minHeight:0}}>
              {sheetBody()}
            </AppScroll>
          </View>
        </If>
      </AppSheet>
    </>
  </If>;
}
