import {computed,effect,lifecycle,linkedSignal,platform,Text,View,windowSize,type ComponentHostProps,type JSX,type PressEvent} from 'nsh';
import {Button} from 'nsh/base';
import {
  APP_SHEET_DETENTS,AppPopover,AppScroll,AppSheet,AppSheetHeader,AppSwitch,Glyph,RadioGroup,RadioOption,Spinner,StatusDot,
  chatType,color,controlMetrics,createRetainedOpen,focusRingClass,hapticSelection,layoutSpace,mobileControlMetrics,mobileMinimalCardSurface,
  pressScale,pressTransition,radius,space,tooltip,typeClass,typeScale,type SymbolName
} from '../../shared/ui';
import {effectiveReviewer} from '../../shared/agents';
import {
  canResumeRequirement,conflictDeliveryPolicyOf,skipFullVerificationOf,skipModuleVerificationOf,
  type ConflictDeliveryPolicy,type RepoStore
} from '../store/repoStore';
import {formatAgentModelShort} from './SessionAgentFields';

function reviewerDescription(r:RepoStore){
  const custom=r.reviewerConfig();
  if(!custom)return '候选整合后自动审查，提交问题后自动关闭 · 沿用主代理';
  const model=formatAgentModelShort(effectiveReviewer(custom,r.agents().lead));
  return model?`候选整合后自动审查，提交问题后自动关闭 · ${model}`:'候选整合后自动审查，提交问题后自动关闭';
}
const skipModuleDescription='候选整合与简化时跳过模块检查';
const skipFullDescription='合并候选到分支时跳过全量测试';

const DESKTOP_OPTIONS_POPOVER_WIDTH=312;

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
  const skipModuleVerification=computed(()=>hasRequirement() && skipModuleVerificationOf(req()));
  const skipFullVerification=computed(()=>hasRequirement() && skipFullVerificationOf(req()));
  const skipAnyVerification=computed(()=>skipModuleVerification() || skipFullVerification());
  const skipVerification=skipAnyVerification;
  const skipAllBusy=computed(()=>r.actionBusy('set-skip-verification',r.activeRepo(),r.requirement()));
  const skipModuleBusy=computed(()=>skipAllBusy() || r.actionBusy('set-skip-verification',r.activeRepo(),r.requirement(),'module'));
  const skipFullBusy=computed(()=>skipAllBusy() || r.actionBusy('set-skip-verification',r.activeRepo(),r.requirement(),'full'));
  const skipBusy=computed(()=>skipModuleBusy() || skipFullBusy());
  const skipBaseDisabled=computed(()=>isDelivered() || r.readOnly() ||
    (r.mobile && (lifecycle()!=='active' || r.disconnected())));
  const skipModuleDisabled=computed(()=>skipBaseDisabled() || skipModuleBusy());
  const skipFullDisabled=computed(()=>skipBaseDisabled() || skipFullBusy());
  const skipDisabled=computed(()=>skipBaseDisabled() || skipBusy());
  return {
    hasRequirement,execution,isDelivered,
    skipModuleVerification,skipFullVerification,skipAnyVerification,skipVerification,
    skipModuleBusy,skipFullBusy,skipBusy,
    skipModuleDisabled,skipFullDisabled,skipDisabled
  };
}

export function createSessionSettingsControls(r:RepoStore){
  const base=createSessionSettingsState(r);
  const canPause=computed(()=>!base.isDelivered() && !r.mobile && base.execution()==='running');
  const canResume=computed(()=>!base.isDelivered() && !r.mobile && canResumeRequirement(r.selectedRequirement(),r.enabledSessionTasks()));
  const executionDisabled=()=>r.readOnly() || r.disconnected() || r.discussing() ||
    !!r.selectedRequirement()?.stopping || r.actionBusy('stop') || r.actionBusy('stop-analysis');
  const reviewerEnabled=computed(()=>r.reviewerEnabled());
  const reviewerBusy=computed(()=>r.actionBusy('set-reviewer-enabled',r.activeRepo(),r.requirement()));
  const reviewerDisabled=computed(()=>base.isDelivered() || (!base.hasRequirement() && r.busy()) || r.readOnly() ||
    (base.hasRequirement() && r.disconnected()) || reviewerBusy() || (r.mobile && lifecycle()!=='active'));
  const conflictDeliveryPolicy=computed(()=>conflictDeliveryPolicyOf(r.selectedRequirement()));
  const executionOptionsSummary=computed(()=>resolveExecutionOptionsSummary({
    hasRequirement:base.hasRequirement(),
    skipModuleVerification:base.skipModuleVerification(),
    skipFullVerification:base.skipFullVerification(),
    reviewerEnabled:reviewerEnabled(),
    conflictDeliveryPolicy:conflictDeliveryPolicy()
  }));
  const policyBusy=computed(()=>r.actionBusy('set-conflict-delivery-policy'));
  const policyDisabled=computed(()=>!r.selectedRequirement() || base.isDelivered() || base.execution()==='delivering' ||
    base.execution()==='deleting' || r.readOnly() || r.disconnected() || policyBusy() || (r.mobile && lifecycle()!=='active'));
  const policyFailed=linkedSignal(()=>{
    void r.draftKey();
    void conflictDeliveryPolicy();
    return false;
  });

  async function setConflictDeliveryPolicy(next:ConflictDeliveryPolicy){
    if(policyDisabled() || next===conflictDeliveryPolicy())return;
    const key=r.draftKey();
    policyFailed.set(false);
    const saved=await r.setConflictDeliveryPolicy(next);
    if(!saved && key===r.draftKey() && next!==conflictDeliveryPolicy())policyFailed.set(true);
  }
  function setReviewer(next:boolean){
    if(reviewerDisabled())return;
    void r.setReviewerEnabled(next);
  }
  function setSkipModuleVerification(next:boolean){
    if(base.skipModuleDisabled() || !base.hasRequirement())return;
    void r.setSkipVerification({module:next});
  }
  function setSkipFullVerification(next:boolean){
    if(base.skipFullDisabled() || !base.hasRequirement())return;
    void r.setSkipVerification({full:next});
  }
  function setSkipVerification(next:boolean|{module?:boolean;full?:boolean}){
    if(!base.hasRequirement())return;
    if(typeof next==='object'){
      const onlyModule=typeof next.module==='boolean' && next.full===undefined;
      const onlyFull=typeof next.full==='boolean' && next.module===undefined;
      if(onlyModule){
        if(base.skipModuleDisabled())return;
        void r.setSkipVerification({module:next.module});
        return;
      }
      if(onlyFull){
        if(base.skipFullDisabled())return;
        void r.setSkipVerification({full:next.full});
        return;
      }
    }
    if(base.skipDisabled())return;
    void r.setSkipVerification(next);
  }

  return {
    ...base,
    canPause,canResume,executionDisabled,executionOptionsSummary,
    reviewerEnabled,reviewerBusy,reviewerDisabled,
    conflictDeliveryPolicy,policyBusy,policyDisabled,policyFailed,setConflictDeliveryPolicy,
    setReviewer,setSkipModuleVerification,setSkipFullVerification,setSkipVerification
  };
}

export type SessionSettingsControls=ReturnType<typeof createSessionSettingsControls>;

export function resolveExecutionOptionsSummary(input:{
  hasRequirement:boolean;
  skipModuleVerification:boolean;
  skipFullVerification:boolean;
  reviewerEnabled:boolean;
  conflictDeliveryPolicy?:ConflictDeliveryPolicy;
}):ExecutionOptionsSummary{
  const {hasRequirement,skipModuleVerification,skipFullVerification,reviewerEnabled}=input;
  const autoDelivery=hasRequirement && input.conflictDeliveryPolicy==='auto';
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
  }else if(reviewerEnabled || autoDelivery){
    label=reviewerEnabled?'AI 审查':'冲突后自动交付';
    tone='lead';
    active=true;
  }

  if(reviewerEnabled)details.push('已启用 AI 代码审查');
  if(autoDelivery)details.push('冲突解决后自动交付');

  const accessibilityLabel=active?'执行选项，'+label:'执行选项';
  const hint=details.length
    ? '执行选项 · '+details.join(' · ')
    : hasRequirement
      ? '执行选项 · 配置 AI 代码审查、冲突交付与验证控制'
      : '执行选项 · 配置 AI 代码审查';

  return {label,tone,active,accessibilityLabel,hint};
}

function PopoverActionRow(p:{
  icon:SymbolName;
  label:string;
  busy?:boolean;
  disabled?:boolean;
  onPress:()=>void;
}){
  const isDisabled=()=>!!p.disabled || !!p.busy;
  return <Button
    disabled={isDisabled()}
    busy={p.busy}
    accessibilityLabel={p.label}
    onPress={()=>{if(!isDisabled()){hapticSelection();p.onPress();}}}
    class={`flex-row items-center gap-3 px-3 py-1 rounded-lg hover:bg-muted focus:bg-muted active:bg-accent disabled:opacity-45 ${focusRingClass}`}
    style={{minHeight:38,borderRadius:radius.md,...pressTransition()}}>
    <View accessible={false} class="w-5 items-center justify-center" style={{flexShrink:0}}>
      <If when={p.busy} else={<Glyph name={p.icon} size={16} tone="default"/>}>
        <Spinner size={14} tone="muted"/>
      </If>
    </View>
    <Text class="text-foreground" style={{flexShrink:1,fontSize:typeScale.heading.fontSize,lineHeight:typeScale.heading.lineHeight,fontWeight:500}}>
      {p.label}
    </Text>
  </Button>;
}

function OptionSettingSwitch(p:{
  testID?:string;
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
  const activeWarning=()=>!!p.warningTone && p.checked;
  const activeLead=()=>!p.warningTone && p.checked;
  const switchLabel=()=>platform.os==='android'?p.label.replace(/跳过/g,'免'):p.label;
  const rowContent=()=><>
    <View class="flex-1 gap-1" style={{minWidth:0}}>
      <View class="flex-row items-center gap-2" style={{minWidth:0}}>
        <Text
          class="text-foreground"
          style={{...(inSheet?typeScale.heading:chatType.role),minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
          {p.label}
        </Text>
        <If when={p.busy} else={
          <If when={p.checked}>
            <View class="shrink-0 flex-row items-center gap-1">
              <StatusDot tone={p.warningTone?'warning':'lead'}/>
              <Text
                class={`${typeClass.micro} font-medium`}
                classList={{
                  'text-warning':!!p.warningTone,
                  'text-lead-ink':!p.warningTone
                }}>
                {p.warningTone?'已跳过':'已开启'}
              </Text>
            </View>
          </If>
        }>
          <View accessibilityLiveRegion="polite" class="shrink-0 flex-row items-center gap-1">
            <Spinner size={12} tone={p.warningTone?'warning':'lead'}/>
            <Text class={`${typeClass.micro} text-muted-foreground`}>保存中</Text>
          </View>
        </If>
      </View>
      <Text class="text-muted-foreground" style={typeScale.caption}>{p.description}</Text>
    </View>
    <View class="shrink-0">
      <AppSwitch
        checked={p.checked}
        disabled={p.disabled}
        accessibilityLabel={switchLabel()}
        onChange={e=>p.onChange(e.checked)}/>
    </View>
  </>;

  if(inSheet){
    const sheetCardStyle=()=>{
      const surface=mobileMinimalCardSurface({level:'row'});
      return {
        ...surface,
        borderWidth:1,
        borderColor:activeWarning()
          ? color.tintWarningBorder
          : (surface.borderColor??'transparent'),
        ...pressTransition()
      };
    };
    return <View
      testID={p.testID}
      class="overflow-hidden"
      style={sheetCardStyle()}>
      <View
        class={`flex-row items-center justify-between gap-3 ${layoutSpace.rowPad}`}
        classList={{'bg-warning/10':activeWarning()}}>
        {rowContent()}
      </View>
    </View>;
  }

  return <View
    testID={p.testID}
    class={`flex-row items-center justify-between gap-3 ${layoutSpace.rowPad}`}
    classList={{
      'bg-warning/10':activeWarning(),
      'bg-accent/55':activeLead(),
      'bg-sidebar/45':!activeWarning() && !activeLead()
    }}
    style={{
      borderRadius:radius.md,
      borderWidth:1,
      borderColor:activeWarning()
        ? color.tintWarningBorder
        : activeLead()
          ? color.tintAccentBorder
          : color.line,
      ...pressTransition()
    }}>
    {rowContent()}
  </View>;
}

/** Guards mobile/Android sheet activation so synthetic clicks without pointer down cannot open the sheet. */
export function createMobileOptionsTriggerPress(session:()=>string|null,activate:()=>void){
  let pressed:string|null=null;
  effect(()=>{
    session();
    return ()=>{pressed=null;};
  });
  return {
    onPressDown(){
      pressed=session();
    },
    onPress(e:PressEvent){
      // Android can dispatch onPress in a later turn than onPressUp. Synthetic clicks have no tap count.
      if(e.clickCount===0)return;
      const key=pressed;
      pressed=null;
      if(key!==null && key===session())activate();
    }
  };
}

/** Quiet-bar trigger and desktop popover / mobile bottom sheet for execution options. */
export function ExecutionOptionsTrigger(p:{
  repo:RepoStore;
  embedded?:boolean;
  controls?:SessionSettingsControls;
  open?:boolean;
  onOpenChange?:(open:boolean)=>void;
}){
  const r=p.repo;
  const s=p.controls??createSessionSettingsControls(r);
  const touch=!platform.desktop;
  const android=()=>platform.os==='android';
  const useSheet=()=>r.mobile || touch;
  const localOpen=linkedSignal(()=>{
    void r.draftKey();
    void s.isDelivered();
    return false;
  });
  const open=()=>p.open!==undefined?!!p.open:localOpen();
  const sheetRetained=createRetainedOpen(open);
  const setOpen=(next:boolean)=>{
    if(next)r.blurComposer();
    if(p.open===undefined)localOpen.set(next);
    p.onOpenChange?.(next);
  };
  const summary=s.executionOptionsSummary;
  const busy=computed(()=>s.skipBusy() || s.reviewerBusy() || s.policyBusy());
  const embeddedHeight=mobileControlMetrics.md.minHeight;
  const visualHeight=()=>p.embedded?embeddedHeight:touch?mobileControlMetrics.sm.minHeight:controlMetrics.sm.minHeight;
  const popoverWidth=()=>Math.min(DESKTOP_OPTIONS_POPOVER_WIDTH,Math.max(0,windowSize().width-space.md*2));

  const bothSkipped=computed(()=>s.skipModuleVerification() && s.skipFullVerification());
  const triggerLabel=computed(()=>{
    if(android()){
      if(bothSkipped())return '免模块 · 全量';
      if(s.skipModuleVerification())return '免模块';
      if(s.skipFullVerification())return '免全量';
    }
    return bothSkipped()?'跳过模块 · 全量':summary().label;
  });
  const triggerA11yLabel=computed(()=>{
    if(android()){
      if(bothSkipped())return '执行选项，免模块与全量验证';
      if(s.skipModuleVerification())return '执行选项，免模块检查';
      if(s.skipFullVerification())return '执行选项，免全量测试';
    }
    return bothSkipped()?'执行选项，跳过模块与全量':summary().accessibilityLabel;
  });
  const triggerHint=computed(()=>{
    const hint=summary().hint;
    return android()?hint.replace(/跳过/g,'免'):hint;
  });
  const isWarning=()=>summary().tone==='warning';
  const isLead=()=>summary().tone==='lead';
  const isMuted=()=>summary().tone==='muted';
  const hasLabel=()=>triggerLabel().length>0;

  function Trigger(props:ComponentHostProps & {children:JSX.Element}){
    if(!useSheet())return <Button {...props} expanded={open()} hasPopup>{props.children}</Button>;
    const press=createMobileOptionsTriggerPress(
      ()=>{
        void r.newRequirementSeq();
        return !open() && !s.isDelivered()?r.draftKey():null;
      },
      ()=>{hapticSelection();setOpen(true);}
    );
    return <View {...props} role="button" accessible focusable
      accessibilityState={{expanded:open(),hasPopup:true}}
      onPressDown={press.onPressDown}
      onPress={press.onPress}>
      {props.children}
    </View>;
  }

  function triggerButton(){
    const hideDescendants=android();
    return <Trigger
      testID="composer-options-trigger"
      accessibilityLabel={triggerA11yLabel()}
      accessibilityHint={triggerHint()}
      tooltip={!open() && !hasLabel()?tooltip(triggerHint()):undefined}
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
      style={{
        minWidth:!hasLabel()?visualHeight():undefined,
        minHeight:visualHeight(),
        ...(p.embedded?{maxWidth:'100%' as const}:{}),
        borderRadius:p.embedded && !hasLabel()?visualHeight()/2:radius.md,flexShrink:0,...pressTransition()
      }}>
      <View
        accessible={false}
        importantForAccessibility={hideDescendants?'no-hide-descendants':undefined}
        accessibilityElementsHidden={hideDescendants||undefined}
        class="shrink-0 items-center" style={{minWidth:space.md}}>
        <If when={busy()} else={
          <If when={isWarning()} else={
            <If when={isLead()} else={
              <Glyph name="settings" size={p.embedded?17:touch?14:13} tone={open()?'default':'muted'} animate={false}/>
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
          accessible={hideDescendants?false:undefined}
          importantForAccessibility={hideDescendants?'no-hide-descendants':undefined}
          accessibilityElementsHidden={hideDescendants||undefined}
          class={typeClass.caption+' font-medium'}
          classList={{
            'text-warning':isWarning(),
            'text-lead-ink':isLead(),
            'text-foreground':isMuted() && open(),
            'text-muted-foreground group-hover:text-foreground':isMuted() && !open()
          }}
          style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
          {triggerLabel()}
        </Text>
      </If>
    </Trigger>;
  }

  function conflictDeliveryOptions(inSheet:boolean){
    return <View testID="execution-option-conflict-delivery" class={`${layoutSpace.rowPad} ${layoutSpace.tightGap}`}
      style={inSheet?mobileMinimalCardSurface({level:'row'}):{borderRadius:radius.md,borderWidth:1,borderColor:color.line}}>
      <View class="flex-row items-center gap-2">
        <Text class="flex-1 text-foreground" style={inSheet?typeScale.heading:chatType.role}>冲突解决后</Text>
        <If when={s.policyBusy()}>
          <View accessibilityLiveRegion="polite" class="shrink-0 flex-row items-center gap-1">
            <Spinner size={12} tone="lead"/>
            <Text class={`${typeClass.micro} text-muted-foreground`}>保存中</Text>
          </View>
        </If>
      </View>
      <Text class="text-muted-foreground" style={typeScale.caption}>
        仅在你发起交付时生效。冲突解决并通过复核后，可等待你确认，或在所需验证通过后自动合并到目标分支。
      </Text>
      <RadioGroup axis="horizontal" accessibilityLabel="冲突解决后的交付方式" class="flex-row flex-wrap items-center gap-3">
        <RadioOption compact={!inSheet} label="人工确认" checked={s.conflictDeliveryPolicy()==='manual'}
          disabled={s.policyDisabled()} onSelect={()=>void s.setConflictDeliveryPolicy('manual')}/>
        <RadioOption compact={!inSheet} label="自动交付" checked={s.conflictDeliveryPolicy()==='auto'}
          disabled={s.policyDisabled()} onSelect={()=>void s.setConflictDeliveryPolicy('auto')}/>
      </RadioGroup>
      <If when={s.policyFailed()}>
        <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>未能确认保存结果，请核对后重试。</Text>
      </If>
    </View>;
  }

  function desktopBody(){
    return <View class={layoutSpace.inlineGap}>
      <If when={s.canPause()}>
        <>
          <PopoverActionRow icon="pause" label="暂停执行" busy={r.actionBusy('pause')} disabled={s.executionDisabled()}
            onPress={()=>{setOpen(false);void r.sendCoordinator('pause','');}}/>
          <View accessible={false} class="border-t border-border/60"/>
        </>
      </If>
      <If when={s.canResume()}>
        <>
          <PopoverActionRow icon="play" label="继续执行" disabled={s.executionDisabled() || r.busy()}
            onPress={()=>{setOpen(false);void r.sendCoordinator('resume','');}}/>
          <View accessible={false} class="border-t border-border/60"/>
        </>
      </If>
      <OptionSettingSwitch
        testID="execution-option-reviewer"
        label="启用 AI 代码审查"
        description={reviewerDescription(r)}
        checked={s.reviewerEnabled()}
        busy={s.reviewerBusy()}
        disabled={s.reviewerDisabled()}
        onChange={checked=>s.setReviewer(checked)}/>
      <If when={s.hasRequirement()}>
        <View class={layoutSpace.inlineGap}>
          {conflictDeliveryOptions(false)}
          <Text role="header" accessibilityLevel={3} class={`${typeClass.micro} font-medium text-muted-foreground px-1 pt-1`}>验证控制</Text>
          <OptionSettingSwitch
            testID="execution-option-skip-module"
            label="跳过模块检查"
            description={skipModuleDescription}
            checked={s.skipModuleVerification()}
            busy={s.skipModuleBusy()}
            disabled={s.skipModuleDisabled()}
            warningTone
            onChange={checked=>s.setSkipModuleVerification(checked)}/>
          <OptionSettingSwitch
            testID="execution-option-skip-full"
            label="跳过全量测试"
            description={skipFullDescription}
            checked={s.skipFullVerification()}
            busy={s.skipFullBusy()}
            disabled={s.skipFullDisabled()}
            warningTone
            onChange={checked=>s.setSkipFullVerification(checked)}/>
        </View>
      </If>
    </View>;
  }

  function sheetBody(){
    return <View class={`${layoutSpace.sheetPad} pt-1 ${layoutSpace.cardGap}`}>
      <OptionSettingSwitch
        testID="execution-option-reviewer"
        inSheet
        label="启用 AI 代码审查"
        description={reviewerDescription(r)}
        checked={s.reviewerEnabled()}
        busy={s.reviewerBusy()}
        disabled={s.reviewerDisabled()}
        onChange={checked=>s.setReviewer(checked)}/>
      <If when={s.hasRequirement()}>
        <View class={layoutSpace.cardGap}>
          {conflictDeliveryOptions(true)}
          <Text role="header" accessibilityLevel={3} class={`${typeClass.caption} font-medium text-muted-foreground px-1 pt-1`}>验证控制</Text>
          <OptionSettingSwitch
            testID="execution-option-skip-module"
            inSheet
            label="跳过模块检查"
            description={skipModuleDescription}
            checked={s.skipModuleVerification()}
            busy={s.skipModuleBusy()}
            disabled={s.skipModuleDisabled()}
            warningTone
            onChange={checked=>s.setSkipModuleVerification(checked)}/>
          <OptionSettingSwitch
            testID="execution-option-skip-full"
            inSheet
            label="跳过全量测试"
            description={skipFullDescription}
            checked={s.skipFullVerification()}
            busy={s.skipFullBusy()}
            disabled={s.skipFullDisabled()}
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
      <AppScroll style={{minHeight:0,flexShrink:1,maxHeight:windowSize().height*0.7}}>
        {desktopBody()}
      </AppScroll>
    </AppPopover>
  }>
    <>
      {triggerButton()}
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
