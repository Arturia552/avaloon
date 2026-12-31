import {computed,effect,platform,reduceMotion,signal,Text,untracked,View,windowSize,type ViewRef} from 'nsh';
import {Button} from 'nsh/base';
import {
  AppPopover,AppScroll,AppSheet,AppSheetHeader,Glyph,IconButton,ProviderGlyph,Spinner,
  captionClass,createRetainedOpen,focusRingClass,hapticSelection,layoutSpace,mobileMinimalCardSurface,
  mobileTouchSize,pressScale,pressTransition,radius,space,typeClass
} from '../../shared/ui';
import {modelOptions,type AgentConfig,type AgentOptions,type AgentSelection} from '../../shared/agents';
import type {RepoStore} from '../store/repoStore';
import {AgentModelPicker,createAgentModelCatalog,formatAgentModelShort,formatModelShortName,providerLabels,sessionEffortLabel} from './AgentModelPicker';

export {formatAgentModelShort,formatModelShortName,providerLabels};

const DESKTOP_POPOVER_MAX_WIDTH=432;

function triggerSummary(lead:AgentConfig,includeFallback:boolean,options?:AgentOptions){
  const id=lead.model??(options?.defaultModel==='default'?null:options?.defaultModel);
  const model=includeFallback
    ? options?.models.find(item=>item.id===id)?.label || formatModelShortName(id,lead.provider)
    : lead.model && platform.desktop?formatAgentModelShort(lead):lead.model;
  const effort=options && !options.efforts.some(item=>item.id!=='default')
    ? ''
    : lead.effort?sessionEffortLabel(lead.effort):includeFallback?'默认':'';
  return {model,effort,text:[model,effort].filter(Boolean).join(' / ')};
}

export function formatQuietBarAgentSummary(selection:AgentSelection){
  return triggerSummary(selection.lead,true).text;
}

export function quietBarTouchHitSlop(visualHeight:number,target:number|undefined=mobileTouchSize()){
  if(!target)return undefined;
  const y=Math.max(0,Math.ceil((target-visualHeight)/2));
  return {top:y,bottom:y,left:2,right:2};
}

type OptionSource={agentCatalog:RepoStore['agentCatalog'];root:string;existing?:boolean};
type SessionRole='主代理'|'子代理'|'审查员';

function RoleEditor(p:OptionSource & {
  role:SessionRole;
  open:boolean;
  retained:boolean;
  config:AgentConfig;
  disabled:boolean;
  inSheet:boolean;
  change:(config:AgentConfig)=>void;
  onModelRef:(view:ViewRef)=>void;
}){
  const inSheet=p.inSheet;
  const retained=()=>p.retained;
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
    layout="session"
    sessionContext={{role:p.role,agentCatalog:p.agentCatalog,root:p.root}}
    onModelRef={p.onModelRef}
    softSurface={inSheet}
    touch={touch}
    compactTouchProviderHeader={!inSheet}
    providerIconSize={18}
    showInputModalities
    refreshIcon={inSheet}
    onChange={p.change}/>;
}

/** Popover/sheet picker for lead, worker and reviewer configurations. */
export function SessionAgentFields(p:OptionSource & {
  value:AgentSelection;
  reviewer?:AgentConfig|null;
  onReviewerChange?:(config:AgentConfig|null)=>void;
  reviewerBusy?:boolean;
  reviewerDisabled?:boolean;
  disabled:boolean;
  compact?:boolean;
  quietBar?:boolean;
  embedded?:boolean;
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
  const popoverWidth=()=>Math.min(DESKTOP_POPOVER_MAX_WIDTH,Math.max(0,windowSize().width-space.md*2));
  const popoverMaxHeight=()=>{
    const height=windowSize().height;
    return Math.max(140,Math.min(height*0.7,height-124));
  };
  const stackedTopBar=()=>!!p.topBar && !!p.topBarStacked;
  const compactPill=()=>!!p.existing && !p.topBar && !quietBar();
  const quietBarHeight=()=>p.embedded?(mobileTouchSize()??44):touch?28:26;
  const triggerClass=()=>stackedTopBar()
    ? ('flex-row items-center gap-1 pl-0 pr-1 bg-transparent hover:bg-muted/60 active:bg-accent/65 '+focusRingClass)
    : p.topBar
      ? ('flex-row items-center gap-2 px-2 bg-transparent hover:bg-muted/60 active:bg-accent/65 '+focusRingClass)
      : quietBar()
        ? ('group flex-row items-center gap-1 rounded-lg '+(p.embedded?'px-1.5 ':'px-2 ')+focusRingClass)
        : compactPill()
          ? ('flex-row items-center justify-center gap-1 px-2.5 rounded-full bg-secondary/75 border border-border/60 hover:bg-muted active:bg-accent '+focusRingClass)
          : ('flex-row items-center justify-center gap-1 px-2 hover:bg-muted active:bg-accent '+focusRingClass);
  const triggerStyle=()=>({
    minHeight:stackedTopBar()?20:p.topBar?(mobileTouchSize()??44):quietBar()?quietBarHeight():compactPill()?(p.compact?28:26):p.compact?36:32,
    minWidth:stackedTopBar()?0:p.topBar || p.embedded?(mobileTouchSize()??44):0,
    alignSelf:p.topBar?'flex-start' as const:undefined,
    maxWidth:'100%' as const,
    borderRadius:stackedTopBar()?radius.sm:quietBar()?radius.md:compactPill()?999:radius.composerInner,
    flexShrink:1,
    ...pressTransition()
  });
  const triggerHitSlop=()=>{
    if(p.embedded)return undefined;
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

  const showReviewer=()=>!!p.onReviewerChange;
  const reviewerDisabled=()=>p.disabled || !!p.reviewerDisabled || !!p.reviewerBusy;
  const inheritDisabled=()=>!!p.value.worker && !!p.existing && p.value.worker.provider!==p.value.lead.provider;
  const summary=computed(()=>{
    const lead=p.value.lead;
    const cached=p.agentCatalog(p.root,lead.provider,lead.model).options();
    return triggerSummary(lead,!!p.topBar || compactPill() || quietBar(),cached?modelOptions(cached,lead.model):undefined);
  });
  let leadModel:ViewRef|undefined;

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
    setOpen(true);
  }

  function triggerContent(){
    const textClass=()=>p.topBar
      ? `${typeClass.heading} text-foreground`
      : quietBar()
        ? `text-[13px] leading-[18px] font-medium ${open()?'text-foreground':'text-muted-foreground group-hover:text-foreground'}`
        : `${compactPill()?typeClass.micro:typeClass.caption} font-medium text-foreground`;
    return <>
      <View accessibilityLabel={providerLabels[p.value.lead.provider]} class="shrink-0">
        <ProviderGlyph provider={p.value.lead.provider}
          size={compactPill()?13:p.topBar && !stackedTopBar()?18:16}
          tone={p.disabled?'muted':'default'}/>
      </View>
      <If when={summary().model}>
        <Text class={textClass()} style={{numberOfLines:1,textOverflow:'ellipsis',flexShrink:1,minWidth:0}}>
          {summary().model}
        </Text>
      </If>
      <If when={summary().effort}>
        <Text class={textClass()} style={{numberOfLines:1,textOverflow:'ellipsis',maxWidth:'40%',flexShrink:0}}>
          {(summary().model?'/ ':'')+summary().effort}
        </Text>
      </If>
      <If when={!!p.value.worker && !compactPill() && !quietBar()}>
        <View class={(stackedTopBar()?'px-1 rounded bg-secondary':'px-2 rounded bg-secondary')+' shrink-0'}>
          <Text class={(stackedTopBar()?typeClass.micro:typeClass.caption)+' font-medium text-muted-foreground'}
            style={{numberOfLines:1,textOverflow:'ellipsis'}}>
            子代理独立
          </Text>
        </View>
      </If>
      <View class="shrink-0">
        <Glyph name={open() && !quietBar()?'chevronUp':'chevronDown'} size={compactPill()?11:stackedTopBar()?12:14} tone="muted" animate={false}/>
      </View>
    </>;
  }

  const narrowSheet=()=>windowSize().width<=360;
  const cardClass=(expanded:boolean)=>`${narrowSheet()?'px-3':'px-4'} pt-2 ${expanded?'pb-4':'pb-2'} gap-2`;

  function RoleSection(s:{role:'子代理'|'审查员';inSheet:boolean}){
    const reviewer=s.role==='审查员';
    const config=()=>reviewer?p.reviewer:p.value.worker;
    const disabled=()=>reviewer?reviewerDisabled():p.disabled;
    const busy=()=>reviewer && !!p.reviewerBusy;
    const toggleDisabled=()=>disabled() || (!reviewer && inheritDisabled());
    let section:ViewRef|undefined;
    let button:ViewRef|undefined;
    let model:ViewRef|undefined;
    let toggled=false;

    function change(next:AgentConfig|null){
      if(reviewer)changeReviewer(next);
      else p.change({...p.value,worker:next});
    }

    function toggle(){
      if(toggleDisabled())return;
      hapticSelection();
      toggled=true;
      change(config()?null:{...p.value.lead});
    }

    effect(()=>{
      const expanded=!!config();
      const saving=busy();
      if(!open())toggled=false;
      if(!toggled || saving)return;
      toggled=false;
      let cancelled=false;
      queueMicrotask(()=>{
        if(cancelled)return;
        (expanded?model:button)?.focus();
        section?.reveal({vertical:'nearest',animated:!reduceMotion()});
      });
      return ()=>{cancelled=true;};
    });

    return <View ref={view=>{section=view;}}
      class={s.inSheet?cardClass(!!config()):'border-t border-border/70 pt-3 gap-2'}
      style={s.inSheet?mobileMinimalCardSurface():undefined}>
      <Button ref={view=>{button=view;}} disabled={toggleDisabled()} busy={busy()} expanded={!!config()}
        accessibilityLabel={s.role+(busy()?'，正在保存':config()?'，恢复沿用主代理':'，沿用主代理，点击独立配置')}
        onPress={toggle}
        class={'flex-row items-center justify-between gap-2 px-2 rounded-lg hover:bg-muted/65 active:bg-accent disabled:opacity-50 '+focusRingClass}
        style={{marginHorizontal:-space.sm,minHeight:mobileTouchSize()??32,minWidth:0,...pressTransition()}}
        activeStyle={pressScale()}>
        <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
          <Glyph name={reviewer?'review':'branch'} size={16} tone="muted"/>
          <Text class={`${typeClass.heading} text-foreground`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{s.role}</Text>
        </View>
        <View class="flex-row items-center gap-1 shrink-0">
          <If when={busy()} else={
            <If when={!!config()} else={<>
              <Text class={captionClass}>沿用主代理</Text>
              <Glyph name="chevronDown" size={14} tone="muted"/>
            </>}>
              <Glyph name="reuse" size={14} tone="primary"/>
              <Text class={`${typeClass.caption} text-primary`}>恢复沿用</Text>
            </If>
          }>
            <Spinner size={12} tone="muted"/>
            <Text class={captionClass} accessibilityLiveRegion="polite">正在保存</Text>
          </If>
        </View>
      </Button>
      <If when={config()}>
        {current=><RoleEditor role={s.role} config={current()} disabled={disabled()} existing={!reviewer && p.existing}
          open={open()} retained={s.inSheet?sheetRetained.visible():open()} inSheet={s.inSheet}
          root={p.root} agentCatalog={p.agentCatalog} onModelRef={view=>{model=view;}} change={change}/>}
      </If>
    </View>;
  }

  function editorBody(inSheet=false){
    return <View class={inSheet?`${narrowSheet()?'px-2':'px-4'} pt-1 pb-4 gap-3`:`${layoutSpace.cardPadDesktop} gap-3 bg-popover`}>
      <View class={inSheet?cardClass(true):undefined} style={inSheet?mobileMinimalCardSurface():undefined}>
        <RoleEditor role="主代理" config={p.value.lead} disabled={p.disabled} existing={p.existing}
          open={open()} retained={inSheet?sheetRetained.visible():open()} inSheet={inSheet}
          root={p.root} agentCatalog={p.agentCatalog} onModelRef={view=>{leadModel=view;}} change={changeLead}/>
      </View>
      <RoleSection role="子代理" inSheet={inSheet}/>
      <If when={showReviewer()}>
        <RoleSection role="审查员" inSheet={inSheet}/>
      </If>
    </View>;
  }

  const triggerTestID=()=>quietBar()?'composer-agent-trigger':compactPill()?'composer-agent-summary-pill':undefined;
  const triggerHintText=()=>summary().text || providerLabels[p.value.lead.provider];
  const focusLead=()=>leadModel?.focus();

  return <If when={usesSheet()} else={
    <AppPopover open={open()} onOpen={focusLead} onOpenChange={e=>{if(p.disabled && e.open)return;setOpen(e.open);}}
      placement={p.topBar?'bottom':'top'} align="start" offset={p.topBar?space.sm:(p.popoverOffset?.()??space.sm)} margin={space.md}
      width={popoverWidth()} padding={0}
      trigger={<Button testID={triggerTestID()}
        disabled={p.disabled} expanded={open()} hasPopup accessibilityLabel="模型与代理设置"
        accessibilityHint={triggerHintText()}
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
      <AppScroll style={{maxHeight:popoverMaxHeight(),minHeight:0,flexShrink:1}}>
        {editorBody()}
      </AppScroll>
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
        popupStyle={{maxHeight:'94%'}}
        onOpen={focusLead}
        onOpenChange={e=>setOpen(e.open)}
        onClose={sheetRetained.onClose}>
        <If when={sheetRetained.visible()}>
          <View style={{minHeight:0,flexShrink:1}}>
            <AppSheetHeader title="模型与代理设置" showClose={false}
              trailing={<IconButton icon="close" size="md" touch={touch} label="关闭模型与代理设置" onPress={()=>setOpen(false)}/>}/>
            <AppScroll style={{minHeight:0,flexShrink:1}}>
              {editorBody(true)}
            </AppScroll>
          </View>
        </If>
      </AppSheet>
    </>
  </If>;
}
