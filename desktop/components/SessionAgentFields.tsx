import {batch,computed,platform,signal,Text,View,windowSize,type ViewRef} from 'nsh';
import {Button,type OpenChangeReason} from 'nsh/base';
import {
  AppPopover,AppScroll,AppSheet,AppSheetHeader,Glyph,IconButton,ProviderGlyph,Spinner,
  captionClass,controlMetrics,createDelayedReveal,createRetainedOpen,focusRingClass,hapticSelection,layoutSpace,mobileControlMetrics,mobileMinimalCardSurface,
  mobileTouchSize,pressScale,pressTransition,radius,space,typeClass
} from '../../shared/ui';
import {modelOptions,type AgentConfig,type AgentOptions,type AgentSelection,type Provider} from '../../shared/agents';
import type {RepoStore} from '../store/repoStore';
import {AgentModelPicker,SessionModelList,createAgentModelCatalog,formatAgentModelShort,formatModelShortName,providerLabels,sessionEffortLabel} from './AgentModelPicker';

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
  const quietBarHeight=()=>p.embedded?(mobileTouchSize()??44):touch?mobileControlMetrics.sm.minHeight:controlMetrics.sm.minHeight;
  const triggerClass=()=>stackedTopBar()
    ? ('flex-row items-center gap-1 pl-0 pr-1 bg-transparent hover:bg-muted/60 active:bg-accent/65 '+focusRingClass)
    : p.topBar
      ? ('flex-row items-center gap-2 px-2 bg-transparent hover:bg-muted/60 active:bg-accent/65 '+focusRingClass)
      : quietBar()
        ? ('group flex-row items-center gap-1 rounded-lg px-2 '+focusRingClass)
        : compactPill()
          ? ('flex-row items-center justify-center gap-1 px-3 rounded-full bg-secondary/75 border border-border/60 hover:bg-muted active:bg-accent '+focusRingClass)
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
  const role=signal<SessionRole>('主代理');
  const browsing=signal<Provider|null>(null);
  const query=signal<string|null>(null);
  const pendingReviewer=signal<AgentConfig|null>(null);
  const isLead=()=>role()==='主代理';
  const isReviewer=()=>role()==='审查员';
  const busy=()=>isReviewer() && !!p.reviewerBusy;
  const disabled=()=>isReviewer()?reviewerDisabled():p.disabled;
  const providerLocked=()=>!!p.existing && !isReviewer();
  const canInherit=()=>!isLead() && (isReviewer() || !inheritDisabled());
  const config=()=>{
    if(isLead())return p.value.lead;
    if(!isReviewer())return p.value.worker;
    return (busy()?pendingReviewer():null)??p.reviewer??null;
  };
  const effective=()=>config()??p.value.lead;
  const choosing=()=>browsing()!==null || !config();
  const provider=()=>providerLocked()?effective().provider:browsing()??effective().provider;
  const catalog=createAgentModelCatalog({
    agentCatalog:()=>p.agentCatalog,
    root:()=>p.root,
    config:()=>provider()===effective().provider?effective():{provider:provider(),model:null,effort:null},
    open,
    retained:()=>usesSheet()?sheetRetained.visible():open(),
    pinInitialModel:()=>usesSheet() && config()?.provider===provider()?config()?.model??null:null
  });
  const showRefreshBusy=createDelayedReveal(()=>catalog.loading() && !catalog.modelsLoading());
  let modelButton:ViewRef|undefined;
  const roleButtons:Partial<Record<SessionRole,ViewRef>>={};

  function focusModel(){
    if(open() && !choosing())modelButton?.focus();
  }

  function goHome(){
    const previous=role();
    batch(()=>{
      query.set(null);
      browsing.set(null);
      role.set('主代理');
    });
    queueMicrotask(()=>{if(open())roleButtons[previous]?.focus();});
  }

  function showConfig(){
    batch(()=>{
      query.set(null);
      browsing.set(null);
    });
    queueMicrotask(focusModel);
  }

  function back(){
    if(choosing() && config())showConfig();
    else goHome();
  }

  function changeOpen(e:{open:boolean;reason:OpenChangeReason}){
    if(e.open && p.disabled)return;
    if(!e.open && e.reason==='cancel'){
      if(query()!==null){query.set(null);return;}
      if(choosing() || !isLead()){back();return;}
    }
    setOpen(e.open);
  }

  function onClose(){
    sheetRetained.onClose();
    if(open())return;
    query.set(null);
    browsing.set(null);
    pendingReviewer.set(null);
    role.set('主代理');
  }

  function change(next:AgentConfig|null){
    if(disabled() || !open())return;
    const fromList=choosing();
    batch(()=>{
      if(next!==config()){
        if(isReviewer()){
          pendingReviewer.set(next);
          p.onReviewerChange?.(next);
        }else if(!isLead())p.change({...p.value,worker:next});
        else if(next)p.change({...p.value,lead:next});
      }
      if(!next)goHome();
      else if(fromList)showConfig();
    });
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
        ? `${typeClass.label} ${open()?'text-foreground':'text-muted-foreground group-hover:text-foreground'}`
        : `${compactPill()?typeClass.micro:typeClass.caption} font-medium text-foreground`;
    return <>
      <View accessible={false} class="shrink-0">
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
        <View class={(stackedTopBar()?'px-1 rounded-md bg-secondary':'px-2 rounded-md bg-secondary')+' shrink-0'}>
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
  function RoleSection(s:{role:'子代理'|'审查员';inSheet:boolean}){
    const reviewer=s.role==='审查员';
    const saving=()=>reviewer && !!p.reviewerBusy;
    const independent=()=>!!(reviewer?p.reviewer:p.value.worker);
    const status=()=>saving()?'正在保存':independent()?'独立配置':'沿用主代理';

    function enter(){
      hapticSelection();
      batch(()=>{
        role.set(s.role);
        if(!independent())browsing.set(p.value.lead.provider);
      });
      if(independent())queueMicrotask(focusModel);
    }

    return <View class={s.inSheet?`${narrowSheet()?'px-3':'px-4'} py-2`:'border-t border-border/70 pt-3'}
      style={s.inSheet?mobileMinimalCardSurface():undefined}>
      <Button ref={view=>{roleButtons[s.role]=view;}} disabled={reviewer?reviewerDisabled():p.disabled}
        busy={saving()} accessibilityLabel={s.role+'，'+status()+'，配置模型'} onPress={enter}
        class={'flex-row items-center justify-between gap-2 px-2 rounded-lg hover:bg-muted/65 active:bg-accent disabled:opacity-50 '+focusRingClass}
        style={{marginHorizontal:-space.sm,minHeight:mobileTouchSize()??32,minWidth:0,...pressTransition()}}
        activeStyle={pressScale()}>
        <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
          <Glyph name={reviewer?'review':'branch'} size={16} tone="muted"/>
          <Text class={`${typeClass.heading} text-foreground`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{s.role}</Text>
        </View>
        <View class="flex-row items-center gap-1 shrink-0">
          <If when={saving()}><Spinner size={12} tone="muted"/></If>
          <Text class={captionClass} accessibilityLiveRegion="polite">{status()}</Text>
          <If when={!saving()}><Glyph name="chevronRight" size={14} tone="muted"/></If>
        </View>
      </Button>
    </View>;
  }

  function editorBody(inSheet=false){
    const nested=()=>choosing() || !isLead();
    const title=()=>choosing()?role()+'模型':isLead()?'模型与代理设置':role();
    const bodyClass=()=>inSheet?`${narrowSheet()?'px-2':'px-4'} pt-1 pb-4 gap-3`:`${layoutSpace.cardPadDesktop} gap-3 bg-popover`;
    return <View style={{minHeight:0,flexShrink:1,maxHeight:inSheet?undefined:popoverMaxHeight()}}>
      <If when={inSheet || nested()}>
        <View class={inSheet?'':'border-b border-border shrink-0'}>
          <AppSheetHeader title={title()} showClose={false}
            leading={<If when={nested()}>
              <IconButton icon="back" size="md" touch={touch} round={touch} elevated={touch} label="返回" onPress={back}/>
            </If>}
            trailing={<If when={choosing()} else={
              <IconButton icon="close" size="md" touch={touch} round={touch} elevated={touch}
                label="关闭模型与代理设置" onPress={()=>setOpen(false)}/>
            }>
              <IconButton icon="refresh" size="md" touch={touch} round={touch} elevated={touch}
                label="刷新模型" busy={showRefreshBusy()} disabled={disabled() || catalog.loading()} onPress={()=>catalog.refresh()}/>
            </If>}/>
        </View>
      </If>
      <If when={choosing()} else={
        <AppScroll style={{minHeight:0,flexShrink:1}}>
          <View class={bodyClass()}>
            <View class={inSheet?`${narrowSheet()?'px-3':'px-4'} pt-2 pb-4`:undefined} style={inSheet?mobileMinimalCardSurface():undefined}>
              <AgentModelPicker layout="session" config={effective()} catalog={catalog} disabled={disabled()}
                sessionContext={{role:role(),busy:busy(),onBrowse:()=>browsing.set(effective().provider)}}
                onModelRef={view=>{modelButton=view;}} softSurface={inSheet} touch={touch} showInputModalities onChange={change}/>
              <If when={canInherit()}>
                <View class="mt-3 pt-2 border-t border-border/70">
                  <Button disabled={disabled()} accessibilityLabel="恢复沿用主代理" onPress={()=>{hapticSelection();change(null);}}
                    activeStyle={disabled()?undefined:pressScale()}
                    class={'flex-row items-center gap-2 px-2 rounded-lg hover:bg-muted active:bg-accent disabled:opacity-50 '+focusRingClass}
                    style={{minHeight:mobileTouchSize()??36,...pressTransition()}}>
                    <Glyph name="reuse" size={16} tone="lead"/>
                    <Text class={`${typeClass.label} text-lead-ink`}>恢复沿用主代理</Text>
                  </Button>
                </View>
              </If>
            </View>
            <If when={isLead()}>
              <RoleSection role="子代理" inSheet={inSheet}/>
              <If when={showReviewer()}><RoleSection role="审查员" inSheet={inSheet}/></If>
            </If>
          </View>
        </AppScroll>
      }>
        <View class={bodyClass()} style={{minHeight:0,flexShrink:1}}>
          <View class={inSheet?'pt-2 px-3 pb-3':undefined}
            style={{...(inSheet?mobileMinimalCardSurface():{}),minHeight:0,flexShrink:1}}>
            <SessionModelList catalog={catalog} config={config()} provider={provider()} providerDisabled={providerLocked()}
              disabled={disabled()} canInherit={canInherit()} query={query()} onQuery={value=>query.set(value)}
              onProvider={value=>browsing.set(value)} onSelect={change} onBack={back}/>
          </View>
        </View>
      </If>
    </View>;
  }

  const triggerTestID=()=>quietBar()?'composer-agent-trigger':compactPill()?'composer-agent-summary-pill':undefined;
  const triggerHintText=()=>summary().text || providerLabels[p.value.lead.provider];

  return <If when={usesSheet()} else={
    <AppPopover open={open()} onOpen={focusModel} onOpenChange={changeOpen} onClose={onClose}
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
        avoidKeyboard={query()!==null}
        onOpen={focusModel} onOpenChange={changeOpen} onClose={onClose}>
        <If when={sheetRetained.visible()}>{editorBody(true)}</If>
      </AppSheet>
    </>
  </If>;
}
