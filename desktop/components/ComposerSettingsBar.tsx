import {cleanup,computed,effect,linkedSignal,platform,Text,untracked,View,type Signal} from 'nsh';
import {Button} from 'nsh/base';
import {
  Glyph,Spinner,StatusDot,
  focusRingClass,hapticSelection,pressScale,pressTransition,radius,space,tooltip,typeClass
} from '../../shared/ui';
import type {RepoStore} from '../store/repoStore';
import {quietBarTouchHitSlop,SessionAgentFields} from './SessionAgentFields';
import {
  createSessionSettingsControls,ExecutionOptionsTrigger,resolveExecutionOptionsSummary,
  type ExecutionOptionsSummary,type SessionSettingsControls
} from './SessionSettingsPopover';

export {formatQuietBarAgentSummary,quietBarTouchHitSlop} from './SessionAgentFields';
export {resolveExecutionOptionsSummary,type ExecutionOptionsSummary,type ExecutionOptionsTone} from './SessionSettingsPopover';

export interface ComposerSettingsBarState{
  controls:SessionSettingsControls;
  hasRepo:()=>boolean;
  showAgent:()=>boolean;
  showNativeMode:()=>boolean;
  showExecutionOptions:()=>boolean;
  showBar:()=>boolean;
  agentDisabled:()=>boolean;
  agentReviewerBusy:()=>boolean;
  agentReviewerDisabled:()=>boolean;
  nativeModeActive:()=>boolean;
  nativeModeBusy:()=>boolean;
  nativeModeDisabled:()=>boolean;
  nativeModeDisabledReason:()=>string;
  nativeModeHint:()=>string;
  executionOptionsSummary:()=>ExecutionOptionsSummary;
  toggleNativeMode:()=>boolean;
  toggleReviewer:()=>boolean;
  toggleSkipModule:()=>boolean;
  toggleSkipFull:()=>boolean;
}

export function createComposerSettingsBarState(r:RepoStore):ComposerSettingsBarState{
  const controls=createSessionSettingsControls(r);
  const hasRepo=computed(()=>!!r.repo());
  const showAgent=computed(()=>hasRepo() && r.editAgentOptions());
  const showNativeMode=computed(()=>hasRepo());
  const showExecutionOptions=computed(()=>hasRepo() && !r.sessionReadOnly() && !controls.isDelivered());
  const showBar=computed(()=>showAgent() || showNativeMode() || showExecutionOptions());

  const agentDisabled=computed(()=>r.busy() || r.disconnected());
  const agentReviewerBusy=computed(()=>r.actionBusy('set-reviewer-config',r.activeRepo(),r.requirement()));
  const agentReviewerDisabled=computed(()=>controls.isDelivered() || r.readOnly() || r.disconnected() || agentReviewerBusy());

  const nativeModeActive=computed(()=>r.sessionReadOnly());
  const nativeModeBusy=computed(()=>controls.readOnlyBusy());
  const nativeModeDisabled=computed(()=>controls.modeDisabled());
  const nativeModeDisabledReason=computed(()=>{
    if(!nativeModeDisabled())return '';
    const err=controls.modeError();
    if(err)return err;
    if(r.disconnected())return '当前未连接，暂不可切换模式';
    if(r.readOnly())return '当前会话只读，暂不可切换模式';
    if(controls.readOnlyBusy())return '正在切换对话模式';
    return '当前操作进行中，请稍后再切换';
  });
  const nativeModeHint=computed(()=>nativeModeDisabledReason() || controls.readOnlyDescription());

  const executionOptionsSummary=computed(()=>resolveExecutionOptionsSummary({
    hasRequirement:controls.hasRequirement(),
    skipModuleVerification:controls.skipModuleVerification(),
    skipFullVerification:controls.skipFullVerification(),
    reviewerEnabled:controls.reviewerEnabled()
  }));

  function toggleNativeMode(){
    if(nativeModeDisabled())return false;
    controls.setReadOnly(!r.sessionReadOnly());
    return true;
  }

  function toggleReviewer(){
    if(r.sessionReadOnly() || controls.reviewerDisabled())return false;
    controls.setReviewer(!controls.reviewerEnabled());
    return true;
  }

  function toggleSkipModule(){
    if(!controls.hasRequirement() || r.sessionReadOnly() || controls.skipDisabled())return false;
    controls.setSkipModuleVerification(!controls.skipModuleVerification());
    return true;
  }

  function toggleSkipFull(){
    if(!controls.hasRequirement() || r.sessionReadOnly() || controls.skipDisabled())return false;
    controls.setSkipFullVerification(!controls.skipFullVerification());
    return true;
  }

  return {
    controls,
    hasRepo,showAgent,showNativeMode,showExecutionOptions,showBar,
    agentDisabled,agentReviewerBusy,agentReviewerDisabled,
    nativeModeActive,nativeModeBusy,nativeModeDisabled,nativeModeDisabledReason,nativeModeHint,
    executionOptionsSummary,
    toggleNativeMode,toggleReviewer,toggleSkipModule,toggleSkipFull
  };
}

/** Borderless 3-item quiet settings bar rendered directly below the composer card on the warm paper canvas. */
export function ComposerSettingsBar(p:{
  repo:RepoStore;
  hidden?:()=>boolean;
  agentSheetOpen?:Signal<boolean>;
  optionsSheetOpen?:Signal<boolean>;
  onPopupOpenChange?:(open:boolean)=>void;
}){
  const r=p.repo;
  const state=createComposerSettingsBarState(r);
  const touch=!platform.desktop;
  const visualHeight=()=>touch?28:26;

  const localAgentOpen=linkedSignal(()=>{
    void r.draftKey();
    void r.newRequirementSeq();
    void state.showAgent();
    return false;
  });
  const localOptionsOpen=linkedSignal(()=>{
    void r.draftKey();
    void r.newRequirementSeq();
    void state.showExecutionOptions();
    return false;
  });

  const agentOpen=()=>p.agentSheetOpen?p.agentSheetOpen():localAgentOpen();
  const optionsOpen=()=>p.optionsSheetOpen?p.optionsSheetOpen():localOptionsOpen();

  function setOptionsOpen(next:boolean){
    if(next){
      r.blurComposer();
      if(untracked(agentOpen)){
        if(p.agentSheetOpen)p.agentSheetOpen.set(false);
        else localAgentOpen.set(false);
      }
    }
    if(p.optionsSheetOpen)p.optionsSheetOpen.set(next);
    else localOptionsOpen.set(next);
  }

  function setAgentOpen(next:boolean){
    if(next){
      r.blurComposer();
      if(untracked(optionsOpen)){
        if(p.optionsSheetOpen)p.optionsSheetOpen.set(false);
        else localOptionsOpen.set(false);
      }
    }
    if(p.agentSheetOpen)p.agentSheetOpen.set(next);
    else localAgentOpen.set(next);
  }

  let disposed=false;
  let lastPopupOpen=false;
  cleanup(()=>{
    disposed=true;
    if(lastPopupOpen){
      lastPopupOpen=false;
      p.onPopupOpenChange?.(false);
    }
  });

  effect(()=>{
    const open=agentOpen() || optionsOpen();
    if(open===lastPopupOpen)return;
    lastPopupOpen=open;
    p.onPopupOpenChange?.(open);
  });

  effect(()=>{
    if(state.showAgent() || !agentOpen())return;
    queueMicrotask(()=>{
      if(!disposed && !untracked(state.showAgent) && untracked(agentOpen))setAgentOpen(false);
    });
  });

  effect(()=>{
    if(state.showExecutionOptions() || !optionsOpen())return;
    queueMicrotask(()=>{
      if(!disposed && !untracked(state.showExecutionOptions) && untracked(optionsOpen))setOptionsOpen(false);
    });
  });

  return <If when={state.showBar()}>
    <View
      testID="composer-settings-bar"
      class="flex-row items-center"
      style={{
        marginTop:r.mobile?space.sm:space.xs,
        paddingHorizontal:space.xs,
        gap:r.mobile?space.xs:space.sm,
        justifyContent:r.mobile?'space-between':'flex-start',
        minWidth:0,
        display:p.hidden?.()?'none':'flex'
      }}>
      <If when={state.showAgent()}>
        <View style={{flexShrink:1,minWidth:0}}>
          <SessionAgentFields
            quietBar
            existing={!!r.requirement()}
            sessionReadOnly={r.sessionReadOnly()}
            root={r.activeRepo()}
            agentCatalog={r.agentCatalog}
            value={r.agents()}
            reviewer={r.reviewerConfig()}
            onReviewerChange={r.setReviewerConfig}
            reviewerBusy={state.agentReviewerBusy()}
            reviewerDisabled={state.agentReviewerDisabled()}
            open={agentOpen()}
            onOpenChange={setAgentOpen}
            change={r.setAgents}
            disabled={state.agentDisabled()}/>
        </View>
      </If>
      <If when={state.showNativeMode() || state.showExecutionOptions()}>
        <View class="flex-row items-center shrink-0" style={{gap:r.mobile?space.xs:space.sm,flexShrink:0}}>
          <If when={state.showNativeMode()}>
            <Button
              testID="composer-native-mode-toggle"
              selected={state.nativeModeActive()}
              disabled={state.nativeModeDisabled()}
              busy={state.nativeModeBusy()}
              accessibilityLabel={state.nativeModeActive()?'原生对话，已开启':'原生对话'}
              accessibilityHint={state.nativeModeHint()}
              tooltip={tooltip(state.nativeModeHint())}
              hitSlop={touch?quietBarTouchHitSlop(visualHeight()):undefined}
              onPress={()=>{
                if(state.nativeModeDisabled())return;
                hapticSelection();
                state.toggleNativeMode();
              }}
              class={`group flex-row items-center gap-1 px-2 rounded-lg shrink-0 disabled:opacity-45 ${focusRingClass}`}
              classList={{
                'bg-action-soft/80 hover:bg-action-soft active:bg-action-soft-hover':state.nativeModeActive(),
                'bg-transparent hover:bg-muted/70 active:bg-accent/75':!state.nativeModeActive()
              }}
              activeStyle={state.nativeModeDisabled()?undefined:pressScale()}
              style={{minHeight:visualHeight(),borderRadius:radius.md,flexShrink:0,...pressTransition()}}>
              <View accessible={false} class="shrink-0">
                <If when={state.nativeModeBusy()} else={
                  <If when={state.nativeModeActive()} else={
                    <Glyph name="chat" size={touch?14:13} tone="muted" animate={false}/>
                  }>
                    <StatusDot tone="lead"/>
                  </If>
                }>
                  <Spinner size={12} tone={state.nativeModeActive()?'lead':'muted'}/>
                </If>
              </View>
              <Text
                class={typeClass.caption+' font-medium'}
                classList={{
                  'text-lead-ink':state.nativeModeActive(),
                  'text-muted-foreground group-hover:text-foreground':!state.nativeModeActive()
                }}
                style={{numberOfLines:1}}>
                原生对话
              </Text>
            </Button>
          </If>
          <If when={state.showExecutionOptions()}>
            <ExecutionOptionsTrigger
              repo={r}
              controls={state.controls}
              open={optionsOpen()}
              onOpenChange={setOptionsOpen}/>
          </If>
        </View>
      </If>
    </View>
  </If>;
}
