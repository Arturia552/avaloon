import {batch,computed,linkedSignal,platform,signal,Text,untracked,View,windowSize} from 'nsh';
import {Button} from 'nsh/base';
import {APP_SHEET_DETENTS,AppPopover,AppScroll,AppSheet,AppSheetHeader,AppSwitch,AppTab,AppTabs,Glyph,ProviderGlyph,Spinner,captionClass,createRetainedOpen,focusRingClass,hapticSelection,layoutSpace,mobileMinimalCardSurface,mobileTouchSize,pressScale,pressTransition,radius,space,tooltip,typeClass,typeScale} from '../../shared/ui';
import type {AgentConfig,AgentSelection} from '../../shared/agents';
import type {RepoStore} from '../store/repoStore';
import {AgentModelPicker,createAgentModelCatalog,displayEffort,formatAgentModelShort,formatModelShortName,providerLabels} from './AgentModelPicker';

export {formatAgentModelShort,formatModelShortName,providerLabels};

const DESKTOP_POPOVER_MAX_WIDTH=432;

function configSummary(config:AgentConfig){
  return [providerLabels[config.provider],config.model??'默认模型',config.effort?displayEffort(config.effort):'默认推理强度'].join(' · ');
}

function triggerSummary(selection:AgentSelection,includeFallback=false){
  const {lead}=selection;
  const parts:string[]=[];
  if(includeFallback){
    const shortName=formatAgentModelShort(lead);
    if(shortName)parts.push(shortName);
  }else if(lead.model){
    parts.push(platform.desktop?formatAgentModelShort(lead):lead.model);
  }
  if(lead.effort)parts.push(displayEffort(lead.effort));
  return parts.join(' ');
}

export function formatQuietBarAgentSummary(selection:AgentSelection){
  return triggerSummary(selection,true);
}

export function quietBarTouchHitSlop(visualHeight:number,target:number|undefined=mobileTouchSize()){
  if(!target)return undefined;
  const y=Math.max(0,Math.ceil((target-visualHeight)/2));
  return {top:y,bottom:y,left:2,right:2};
}

type OptionSource={agentCatalog:RepoStore['agentCatalog'];root:string;existing?:boolean};

function RoleEditor(p:OptionSource & {open:boolean;retained?:boolean;config:AgentConfig;disabled:boolean;inSheet?:boolean;change:(config:AgentConfig)=>void}){
  const inSheet=!!p.inSheet;
  const retained=()=>p.retained??p.open;
  const touch=!platform.desktop;
  const initialModel=computed<string|null>(()=>{
    if(!inSheet || !retained())return null;
    return untracked(()=>p.config.model);
  });
  const catalog=createAgentModelCatalog({
    agentCatalog:()=>p.agentCatalog,
    root:()=>p.root,
    config:()=>p.config,
    open:()=>p.open,
    retained,
    pinInitialModel:initialModel
  });
  return <AgentModelPicker
    config={p.config}
    catalog={catalog}
    disabled={p.disabled}
    providerDisabled={p.existing}
    layout={inSheet?'drill':'cascade'}
    softSurface={inSheet}
    cardSections={inSheet}
    touch={touch}
    compactTouchProviderHeader={!inSheet}
    providerIconSize={touch?20:16}
    showDesktopModelChevron
    showInputModalities
    refreshIcon={inSheet}
    testIDs={{
      cascadePanel:'agent-cascade-panel',
      cascadeModels:'agent-cascade-models',
      cascadeEfforts:'agent-cascade-efforts',
      mobileModels:'agent-mobile-models',
      mobileEfforts:'agent-mobile-efforts',
      modelChevronPrefix:'agent-model-chevron-'
    }}
    onChange={p.change}/>;
}

/** Popover/sheet picker for lead/worker agent provider, model, and reasoning effort. */
export function SessionAgentFields(p:OptionSource & {
  value:AgentSelection;
  reviewer?:AgentConfig|null;
  onReviewerChange?:(config:AgentConfig|null)=>void;
  reviewerBusy?:boolean;
  reviewerDisabled?:boolean;
  sessionReadOnly:boolean;
  disabled:boolean;
  compact?:boolean;
  quietBar?:boolean;
  topBar?:boolean;
  topBarStacked?:boolean;
  topBarBottomInteractive?:boolean;
  open?:boolean;
  onOpenChange?:(open:boolean)=>void;
  hideTrigger?:boolean;
  popoverOffset?:()=>number;
  change:(value:AgentSelection)=>void;
}){
  const localOpen=signal(false);
  const open=()=>p.open!==undefined?!!p.open:localOpen();
  const sheetRetained=createRetainedOpen(open);
  const setOpen=(next:boolean)=>{
    if(p.open===undefined)localOpen.set(next);
    p.onOpenChange?.(next);
  };
  const touch=!platform.desktop;
  const quietBar=()=>!!p.quietBar;
  const usesSheet=()=>!!p.hideTrigger || (touch && (!!p.compact || !!p.topBar || quietBar()));
  let prevOpenState=untracked(open);
  const tabResetSeq=computed<number>((prev:number|undefined)=>{
    const current=prev??0;
    const isOpen=open();
    const reopened=isOpen && !prevOpenState;
    prevOpenState=isOpen;
    return reopened?current+1:current;
  });
  const tab=linkedSignal<'lead'|'worker'|'reviewer'>(()=>{
    void (usesSheet()?sheetRetained.visible():open());
    void tabResetSeq();
    return 'lead';
  });
  const popoverWidth=()=>Math.min(DESKTOP_POPOVER_MAX_WIDTH,Math.max(0,windowSize().width-space.md*2));
  const stackedTopBar=()=>!!p.topBar && !!p.topBarStacked;
  const compactPill=()=>!!p.existing && !p.topBar && !quietBar();
  const quietBarHeight=()=>touch?28:26;
  const triggerClass=()=>stackedTopBar()
    ? ('flex-row items-center gap-1 pl-0 pr-1 bg-transparent hover:bg-muted/60 active:bg-accent/65 '+focusRingClass)
    : p.topBar
      ? ('flex-row items-center gap-2 px-2 bg-transparent hover:bg-muted/60 active:bg-accent/65 '+focusRingClass)
      : quietBar()
        ? ('group flex-row items-center gap-1 px-2 rounded-lg '+focusRingClass)
        : compactPill()
          ? ('flex-row items-center justify-center gap-1 px-2.5 rounded-full bg-secondary/75 border border-border/60 hover:bg-muted active:bg-accent '+focusRingClass)
          : ('flex-row items-center justify-center gap-1 px-2 hover:bg-muted active:bg-accent '+focusRingClass);
  const triggerStyle=()=>({
    minHeight:stackedTopBar()?20:p.topBar?(mobileTouchSize()??44):quietBar()?quietBarHeight():compactPill()?(p.compact?28:26):p.compact?36:32,
    minWidth:stackedTopBar()?0:p.topBar?(mobileTouchSize()??44):0,
    alignSelf:p.topBar?'flex-start' as const:undefined,
    maxWidth:'100%' as const,
    borderRadius:stackedTopBar()?radius.sm:quietBar()?radius.md:compactPill()?999:radius.composerInner,
    flexShrink:1,
    ...pressTransition()
  });
  const triggerHitSlop=()=>{
    if(touch && stackedTopBar()){
      const target=mobileTouchSize()??44;
      const visual=21;
      const extra=Math.max(0,target-visual);
      const top=Math.max(10,Math.ceil(extra/2));
      const bottom=p.topBarBottomInteractive?2:Math.max(10,extra-top);
      return {top,bottom,left:4,right:8};
    }
    if(touch && quietBar()){
      return quietBarTouchHitSlop(quietBarHeight());
    }
    if(compactPill() && (touch || p.compact)){
      const target=mobileTouchSize()??36;
      const visual=p.compact?28:26;
      const pad=Math.min(6,Math.max(4,Math.ceil((target-visual)/2)));
      return {top:pad,bottom:pad,left:2,right:2};
    }
    return undefined;
  };

  const showWorker=()=>!p.sessionReadOnly;
  const showReviewer=()=>!p.sessionReadOnly && !!p.onReviewerChange;
  const activeTab=()=>{
    const current=tab();
    if(current==='worker')return showWorker()?'worker':'lead';
    if(current==='reviewer')return showReviewer()?'reviewer':'lead';
    return 'lead';
  };
  const reviewerDisabled=()=>p.disabled || !!p.reviewerDisabled || !!p.reviewerBusy;
  const hint=()=>{
    if(p.sessionReadOnly)return '主代理：'+configSummary(p.value.lead);
    const lines=[
      '主代理：'+configSummary(p.value.lead),
      '子代理：'+(p.value.worker?configSummary(p.value.worker):'沿用主代理配置')
    ];
    if(showReviewer()){
      lines.push('审查员：'+(p.reviewer?configSummary(p.reviewer):'沿用主代理配置'));
    }
    return lines.join('\n');
  };
  const inheritDisabled=()=>!!p.value.worker && !!p.existing && p.value.worker.provider!==p.value.lead.provider;

  function changeLead(lead:AgentConfig){
    p.change({lead,worker:p.value.worker});
  }

  function changeReviewer(config:AgentConfig|null){
    if(reviewerDisabled())return;
    p.onReviewerChange?.(config);
  }

  function openPicker(){
    if(p.disabled)return;
    if(touch && quietBar())hapticSelection();
    batch(()=>{
      tab.set('lead');
      setOpen(true);
    });
  }

  function triggerContent(){
    const summary=()=>triggerSummary(p.value,!!p.topBar || compactPill() || quietBar());
    return <>
      <If when={!quietBar()}>
        <View accessibilityLabel={providerLabels[p.value.lead.provider]} class="shrink-0">
          <ProviderGlyph provider={p.value.lead.provider}
            size={compactPill()?13:stackedTopBar()?16:p.topBar?18:15}
            tone={p.disabled?'muted':'default'}/>
        </View>
      </If>
      <If when={!!summary()}>
        <Text class={p.topBar
          ? `${typeClass.heading} text-foreground`
          : quietBar()
            ? `${typeClass.caption} font-medium ${open()?'text-foreground':'text-muted-foreground group-hover:text-foreground'}`
            : compactPill()
              ? `${typeClass.micro} font-medium text-foreground`
              : `${typeClass.caption} font-medium text-foreground`}
          style={{numberOfLines:1,textOverflow:'ellipsis',flexShrink:1,minWidth:0}}>
          {summary()}
        </Text>
      </If>
      <If when={showWorker() && !!p.value.worker && !compactPill() && !quietBar()}>
        <View class={(stackedTopBar()?'px-1 rounded bg-secondary':'px-2 rounded bg-secondary')+' shrink-0'}>
          <Text class={(stackedTopBar()?typeClass.micro:typeClass.caption)+' font-medium text-muted-foreground'}
            style={{numberOfLines:1,textOverflow:'ellipsis'}}>
            子代理独立
          </Text>
        </View>
      </If>
      <If when={!quietBar()}>
        <View class="shrink-0">
          <Glyph name={open()?'chevronUp':'chevronDown'} size={compactPill()?11:stackedTopBar()?12:13} tone="muted" animate={false}/>
        </View>
      </If>
    </>;
  }

  function roleTabs(inSheet=false){
    return <AppTabs variant="segmented" equal={inSheet} orientation="horizontal" accessibilityLabel="代理角色切换" class="self-stretch w-full">
      <AppTab class="flex-1 items-center" label="主代理" selected={activeTab()==='lead'} onPress={()=>tab.set('lead')}/>
      <AppTab class="flex-1 items-center" label={'子代理 '+(p.value.worker?'独立':'沿用')} selected={activeTab()==='worker'} onPress={()=>tab.set('worker')}/>
      <If when={showReviewer()}>
        <AppTab class="flex-1 items-center" label={'审查 '+(p.reviewer?'独立':'沿用')} selected={activeTab()==='reviewer'} onPress={()=>tab.set('reviewer')}/>
      </If>
    </AppTabs>;
  }

  function editorBody(inSheet=false){
    return <View class={inSheet?`${layoutSpace.sheetPad} pt-1 ${layoutSpace.cardGap}`:touch?`${layoutSpace.cardPadMobile} ${layoutSpace.sectionGapMobile}`:`${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap} bg-popover`}>
      <If when={!inSheet && showWorker()}>{roleTabs()}</If>

      <If when={activeTab()==='lead'}>
        <RoleEditor config={p.value.lead} disabled={p.disabled} existing={p.existing} open={open()} retained={inSheet?sheetRetained.visible():open()} inSheet={inSheet} root={p.root} agentCatalog={p.agentCatalog}
          change={changeLead}/>
      </If>
      <If when={activeTab()==='worker'}>
        <View class={inSheet || touch?layoutSpace.cardGap:layoutSpace.inlineGap}>
          <View class={inSheet?`${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`:layoutSpace.inlineGap}
            style={inSheet?mobileMinimalCardSurface():undefined}>
            <View class="justify-center" style={{minHeight:inSheet?mobileTouchSize():touch?44:undefined}}>
              <AppSwitch accessibilityLabel="子代理沿用主代理配置"
                disabled={p.disabled || inheritDisabled()} checked={!p.value.worker}
                onChange={({checked})=>p.change({...p.value,worker:checked?null:p.value.lead})}>
                <Text class="flex-1 text-foreground"
                  style={{...(touch?typeScale.heading:typeScale.caption),fontWeight:500,minWidth:0}}>沿用主代理配置</Text>
              </AppSwitch>
            </View>
            <If when={!p.value.worker}>
              <View class={`rounded-lg bg-secondary/65 ${layoutSpace.rowPad}`}>
                <Text class={`${typeClass.caption} font-medium text-foreground`}>{configSummary(p.value.lead)}</Text>
              </View>
            </If>
          </View>
          <If when={p.value.worker}>
            {worker=><RoleEditor config={worker()} disabled={p.disabled} existing={p.existing} open={open()} retained={inSheet?sheetRetained.visible():open()} inSheet={inSheet} root={p.root} agentCatalog={p.agentCatalog}
              change={config=>p.change({...p.value,worker:config})}/>}
          </If>
        </View>
      </If>
      <If when={activeTab()==='reviewer'}>
        <View class={inSheet || touch?layoutSpace.cardGap:layoutSpace.inlineGap}>
          <View class={inSheet?`${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`:layoutSpace.inlineGap}
            style={inSheet?mobileMinimalCardSurface():undefined}>
            <View class="flex-row items-center gap-2" style={{minHeight:inSheet?mobileTouchSize():touch?44:undefined}}>
              <View class="flex-1 justify-center" style={{minWidth:0}}>
                <AppSwitch accessibilityLabel="审查员沿用主代理配置"
                  disabled={reviewerDisabled()} checked={!p.reviewer}
                  onChange={({checked})=>changeReviewer(checked?null:{...p.value.lead})}>
                  <Text class="flex-1 text-foreground"
                    style={{...(touch?typeScale.heading:typeScale.caption),fontWeight:500,minWidth:0}}>沿用主代理配置</Text>
                </AppSwitch>
              </View>
              <If when={p.reviewerBusy}>
                <View accessibilityLiveRegion="polite" class="flex-row items-center gap-1 shrink-0">
                  <Spinner size={12} tone="muted"/>
                  <Text class={captionClass}>正在保存</Text>
                </View>
              </If>
            </View>
            <If when={!p.reviewer}>
              <View class={`rounded-lg bg-secondary/65 ${layoutSpace.rowPad}`}>
                <Text class={`${typeClass.caption} font-medium text-foreground`}>{configSummary(p.value.lead)}</Text>
              </View>
            </If>
          </View>
          <If when={p.reviewer}>
            {reviewer=><RoleEditor config={reviewer()} disabled={reviewerDisabled()} existing={false} open={open()} retained={inSheet?sheetRetained.visible():open()} inSheet={inSheet} root={p.root} agentCatalog={p.agentCatalog}
              change={changeReviewer}/>}
          </If>
        </View>
      </If>
    </View>;
  }

  const triggerTestID=()=>quietBar()?'composer-agent-trigger':compactPill()?'composer-agent-summary-pill':undefined;
  const triggerHintText=()=>triggerSummary(p.value,!!p.topBar || compactPill() || quietBar())||providerLabels[p.value.lead.provider];

  return <If when={usesSheet()} else={
    <AppPopover open={open()} onOpenChange={e=>{if(p.disabled && e.open)return;batch(()=>{if(e.open)tab.set('lead');setOpen(e.open);});}}
      placement={p.topBar?'bottom':'top'} align="start" offset={p.topBar?space.sm:(p.popoverOffset?.()??space.sm)} margin={space.md}
      width={popoverWidth()} padding={0}
      trigger={<Button testID={triggerTestID()}
        disabled={p.disabled} expanded={open()} hasPopup accessibilityLabel="模型与代理设置"
        accessibilityHint={triggerHintText()}
        tooltip={open()?undefined:tooltip(hint())}
        hitSlop={triggerHitSlop()}
        class={triggerClass()}
        classList={{
          'bg-transparent hover:bg-muted/70 active:bg-accent/75':!open() && quietBar(),
          'bg-muted/85':open() && quietBar(),
          'bg-muted':open() && !p.topBar && !quietBar(),
          'bg-accent/55':open() && !!p.topBar,
          'opacity-50':p.disabled
        }}
        activeStyle={pressScale()}
        style={triggerStyle()}>
        {triggerContent()}
      </Button>}>
      {editorBody()}
    </AppPopover>
  }>
    <>
      <If when={!p.hideTrigger}>
        <Button testID={triggerTestID()}
          disabled={p.disabled} expanded={open()} hasPopup accessibilityLabel="模型与代理设置"
          accessibilityHint={triggerHintText()}
          hitSlop={triggerHitSlop()} onPress={openPicker}
          class={triggerClass()}
          classList={{
            'bg-transparent hover:bg-muted/70 active:bg-accent/75':!open() && quietBar(),
            'bg-muted/85':open() && quietBar(),
            'bg-muted':open() && !p.topBar && !quietBar(),
            'bg-accent/55':open() && !!p.topBar,
            'opacity-50':p.disabled
          }}
          activeStyle={pressScale()}
          style={triggerStyle()}>
          {triggerContent()}
        </Button>
      </If>
      <AppSheet side="bottom" surface="canvas" open={open()} accessibilityLabel="模型与代理设置"
        detents={APP_SHEET_DETENTS.tall}
        onOpenChange={e=>setOpen(e.open)}
        onClose={sheetRetained.onClose}>
        <If when={sheetRetained.visible()}>
          <View class="flex-1 flex-col" style={{minHeight:0}}>
            <AppSheetHeader title="模型与代理设置" closeLabel="关闭模型与代理设置" onClose={()=>setOpen(false)}/>
            <If when={showWorker()}>
              <View class="px-4 pb-2 shrink-0">
                {roleTabs(true)}
              </View>
            </If>
            <AppScroll class="flex-1" style={{minHeight:0}}>
              {editorBody(true)}
            </AppScroll>
          </View>
        </If>
      </AppSheet>
    </>
  </If>;
}
