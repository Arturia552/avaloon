import {cleanup,computed,effect,linkedSignal,untracked,View,type Signal} from 'nsh';
import {space} from '../../shared/ui';
import type {RepoStore} from '../store/repoStore';
import {SessionAgentFields} from './SessionAgentFields';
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
  showExecutionOptions:()=>boolean;
  showBar:()=>boolean;
  agentDisabled:()=>boolean;
  agentReviewerBusy:()=>boolean;
  agentReviewerDisabled:()=>boolean;
  executionOptionsSummary:()=>ExecutionOptionsSummary;
  toggleReviewer:()=>boolean;
  toggleSkipModule:()=>boolean;
  toggleSkipFull:()=>boolean;
}

export function createComposerSettingsBarState(r:RepoStore):ComposerSettingsBarState{
  const controls=createSessionSettingsControls(r);
  const hasRepo=computed(()=>!!r.repo());
  const showAgent=computed(()=>hasRepo() && r.editAgentOptions());
  const showExecutionOptions=computed(()=>hasRepo() && !controls.isDelivered());
  const showBar=computed(()=>showAgent() || showExecutionOptions());

  const agentDisabled=computed(()=>r.busy() || r.disconnected());
  const agentReviewerBusy=computed(()=>r.actionBusy('set-reviewer-config',r.activeRepo(),r.requirement()));
  const agentReviewerDisabled=computed(()=>controls.isDelivered() || r.readOnly() || r.disconnected() || agentReviewerBusy());

  const executionOptionsSummary=computed(()=>resolveExecutionOptionsSummary({
    hasRequirement:controls.hasRequirement(),
    skipModuleVerification:controls.skipModuleVerification(),
    skipFullVerification:controls.skipFullVerification(),
    reviewerEnabled:controls.reviewerEnabled()
  }));

  function toggleReviewer(){
    if(controls.reviewerDisabled())return false;
    controls.setReviewer(!controls.reviewerEnabled());
    return true;
  }

  function toggleSkipModule(){
    if(!controls.hasRequirement() || controls.skipModuleDisabled())return false;
    controls.setSkipModuleVerification(!controls.skipModuleVerification());
    return true;
  }

  function toggleSkipFull(){
    if(!controls.hasRequirement() || controls.skipFullDisabled())return false;
    controls.setSkipFullVerification(!controls.skipFullVerification());
    return true;
  }

  return {
    controls,
    hasRepo,showAgent,showExecutionOptions,showBar,
    agentDisabled,agentReviewerBusy,agentReviewerDisabled,
    executionOptionsSummary,
    toggleReviewer,toggleSkipModule,toggleSkipFull
  };
}

/** Borderless quiet settings bar rendered directly below the composer card on the warm paper canvas. */
export function ComposerSettingsBar(p:{
  repo:RepoStore;
  hidden?:()=>boolean;
  agentSheetOpen?:Signal<boolean>;
  optionsSheetOpen?:Signal<boolean>;
  onPopupOpenChange?:(open:boolean)=>void;
}){
  const r=p.repo;
  const state=createComposerSettingsBarState(r);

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
      <If when={state.showExecutionOptions()}>
        <View class="flex-row items-center shrink-0" style={{gap:r.mobile?space.xs:space.sm,flexShrink:0}}>
          <ExecutionOptionsTrigger
            repo={r}
            controls={state.controls}
            open={optionsOpen()}
            onOpenChange={setOptionsOpen}/>
        </View>
      </If>
    </View>
  </If>;
}
