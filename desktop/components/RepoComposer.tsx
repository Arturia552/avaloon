import {Animated,batch,cleanup,computed,createAnimatedValue,createMotion,effect,fontScale,keyboardFrame,lifecycle,linkedSignal,motions,Overlay,reduceMotion,signal,Text,untracked,View,windowSize,type CompositeAnimation,type InputRef,type ViewRef} from 'nsh';
import {Button} from 'nsh/base';
import {
  applyPickedSkill,hasLeadingSkillMention,inferCaret,removeSkillMention,skillAtCaret,skillCatalogTtlMs,splitLeadingSkills,type ChatSkill,type SkillWorkflow
} from '../../shared/skills';
import {
  Action,AppDialog,AppMenu,AppMenuItem,AppMenuSeparator,AppOverlay,AppScroll,Glyph,PrismComposerShell,Spinner,StatusDot,StatusHint,captionClass,chatLayout,chatType,codeFont,easeOutCurve,floatingComposerSurface,focusRingClass,hapticImpact,hapticNotify,hapticSelection,layoutSpace,mobileGlassIslandSurface,mobileTouchSize,motion,pressScale,pressTransition,radius,space,spring,springLayout,tabular,textScale,tooltip,typeClass,typeScale,type TypeMetric
} from '../../shared/ui';
import {SkillPicker} from '../SkillPicker';
import {ComposerAttachments,ComposerUploadStatus} from './ComposerAttachments';
import type {OpenPreviewFn} from './AttachmentPreviewDialog';
import {SessionAgentFields} from './SessionAgentFields';
import {createSessionSettingsState,SessionSettingsMenuItems,SessionSettingsPopover,type SkipVerificationTarget} from './SessionSettingsPopover';
import {ComposerSkillTags,SkillInput} from './SkillInput';
import {createComposerPredictController} from '../store/composerPredictStore';
import {parseCodeReferenceTarget} from '../store/diffReference';
import {isRequirementActive,type RepoStore} from '../store/repoStore';

export type SelectedOption={index:number;label:string};

export function formatOptionReply(options:string[],note:string){
  const picked=options.length>1?options.map(label=>'- '+label).join('\n'):(options[0]??'');
  return [picked,note].filter(s=>s.trim()).join('\n\n');
}

export function createMobileSkipTagPress(session:()=>string|null,activate:()=>void){
  let pressed:string|null=null;
  let release:ReturnType<typeof setTimeout>|undefined;
  function reset(){
    clearTimeout(release);
    release=undefined;
    pressed=null;
  }
  effect(()=>{
    session();
    return reset;
  });
  return {
    onPressDown(){
      reset();
      pressed=session();
    },
    onPressUp(){
      // A release can precede onPress, but cancellation also ends with onPressUp.
      if(pressed && release===undefined)release=setTimeout(reset,0);
    },
    onPress(){
      const key=pressed;
      reset();
      if(key && key===session())activate();
    }
  };
}

type RestoreSource='tag'|'menu';
type RestoreTarget='all'|SkipVerificationTarget;
type RestoreRequest={key:string;source:RestoreSource;target:RestoreTarget};

const restoreDialogCopy:Record<RestoreTarget,{label:string;title:string;description:string}>={
  all:{
    label:'恢复自动验证',
    title:'恢复当前会话的自动验证？',
    description:'整合和合并候选时将自动执行验证。'
  },
  module:{
    label:'恢复模块检查',
    title:'恢复当前会话的模块检查？',
    description:'候选整合与简化时将自动执行模块检查。'
  },
  full:{
    label:'恢复全量测试',
    title:'恢复当前会话的全量测试？',
    description:'合并候选到分支时将自动执行全量测试。'
  }
};

const COMPOSER_INPUT_PAD_Y=space.xs;
const COMPOSER_INPUT_PAD_TOTAL=COMPOSER_INPUT_PAD_Y*2;
const COMPOSER_INPUT_MAX_BASE=124;

export function createComposerInputHeight(options:{
  metric:()=>TypeMetric;
  scale:()=>number;
  draftKey:()=>string;
  body:()=>string;
  composing:()=>boolean;
}){
  const measured=signal<{height:number;scale:number;key:string}|null>(null);
  const base=signal<{height:number;scale:number}|null>(null);
  const singleLineHeight=()=>Math.round(options.metric().lineHeight*options.scale());
  const minMeasuredHeight=()=>Math.ceil(options.metric().fontSize*options.scale());
  const maxInputHeight=()=>Math.max(singleLineHeight(),Math.round(COMPOSER_INPUT_MAX_BASE*Math.max(1,options.scale()))-COMPOSER_INPUT_PAD_TOTAL);
  const scaleHeight=(height:number,fromScale:number,toScale:number)=>
    fromScale===toScale?height:Math.ceil(height*(fromScale>0?toScale/fromScale:1)-0.01);
  const minInputHeight=()=>{
    const entry=base();
    if(!entry)return singleLineHeight();
    const height=scaleHeight(entry.height,entry.scale,options.scale());
    return Math.max(minMeasuredHeight(),Math.min(maxInputHeight(),height));
  };
  const inputHeight=()=>{
    if(!options.body() && !options.composing())return minInputHeight();
    const entry=measured();
    const scale=options.scale();
    const key=options.draftKey();
    const target=entry && entry.key===key
      ? scaleHeight(entry.height,entry.scale,scale)
      : minInputHeight();
    return Math.max(minMeasuredHeight(),Math.min(maxInputHeight(),target));
  };

  function onContentSizeChange(raw:number){
    if(!Number.isFinite(raw) || raw<=0)return;
    const next=Math.ceil(raw-0.01);
    if(next<=0)return;
    const scale=untracked(options.scale);
    const key=untracked(options.draftKey);
    const composingNow=untracked(options.composing);
    const body=untracked(options.body);
    const line=untracked(singleLineHeight);
    const singleLineCap=Math.round(line*1.35);
    if(!composingNow && !body && next>singleLineCap)return;
    const prev=untracked(measured);
    if(!prev || prev.height!==next || prev.scale!==scale || prev.key!==key){
      measured.set({height:next,scale,key});
    }
    if(composingNow)return;
    const curBase=untracked(base);
    if(!body){
      if(next<=singleLineCap && (!curBase || curBase.height!==next || curBase.scale!==scale)){
        base.set({height:next,scale});
      }
    }else if(!body.includes('\n') && next<=line){
      if(!curBase || curBase.scale!==scale || next<curBase.height){
        base.set({height:next,scale});
      }
    }
  }

  function reset(){
    measured.set(null);
  }

  return {minInputHeight,maxInputHeight,inputHeight,onContentSizeChange,reset};
}

export function RepoComposer(p:{
  repo:RepoStore;
  onPreview:OpenPreviewFn;
  compact:()=>boolean;
  gutter:()=>number;
  centered?:()=>boolean;
  review?:boolean;
  floating?:boolean|(()=>boolean);
  bottomInset?:()=>number;
  dragOver?:()=>'code'|'file'|null;
  autoFocusRequest?:()=>number;
  autoFocusBlocked?:()=>boolean;
  onAutoFocusHandled?:(id:number)=>void;
  onEditingChange?:(editing:boolean)=>void;
  selectedOptions?:()=>SelectedOption[];
  selectedOptionLabels?:()=>string[];
  onRemoveOption?:(index:number)=>void;
  onClearOptions?:()=>void;
  onSending?:()=>void;
}){
  const r=p.repo;
  const editing=r.composerEditing;
  const composerFocused=signal(false);
  const composing=r.composerComposing;
  let compositionEnd:ReturnType<typeof setTimeout>|undefined;
  const caret=signal({start:0,end:0});
  const dismissedSkillStart=signal<number|null>(null);
  const workflowSkill=linkedSignal<{workflows:SkillWorkflow[];start:number;draft:string}|null>(()=>{
    void r.draftKey();
    return null;
  });
  let latestComposerAnchor:ViewRef|null=null;
  const composerAnchor=signal<ViewRef|null>(null);
  let latestComposerBox:ViewRef|null=null;
  const composerBox=signal<ViewRef|null>(null);
  const composerWidth=signal(0);
  let composerInput:InputRef|undefined;
  let disposed=false;
  function setComposing(active:boolean){
    clearTimeout(compositionEnd);
    if(active){
      if(untracked(predict.suggestion))dismissPrediction();
      composing.set(true);
      workflowSkill.set(null);
    }else if(composing()){
      // Some IMEs report the confirming Enter after composition ends in the same turn.
      compositionEnd=setTimeout(()=>composing.set(false),1);
    }
  }
  function setEditing(active:boolean){
    if(!active)setComposing(false);
    editing.set(active);
    p.onEditingChange?.(active);
  }
  cleanup(()=>{
    disposed=true;
    clearTimeout(compositionEnd);
    const onEditingChange=p.onEditingChange;
    if(untracked(editing) && onEditingChange)queueMicrotask(()=>onEditingChange(false));
    const input=composerInput;
    composerInput=undefined;
    if(input)r.unbindComposer(input);
  });

  if(r.mobile)effect(()=>{
    const reqId=r.requirement();
    const repoRoot=reqId?r.activeRepo():'';
    if(!reqId || !repoRoot)return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled || disposed)return;
      if(untracked(r.requirement)===reqId && untracked(r.activeRepo)===repoRoot){
        composerInput?.blur();
      }
    });
    return ()=>{cancelled=true;};
  });

  function scheduleAutoFocus(requestId:number,input:InputRef|undefined){
    if(!requestId || !input)return;
    queueMicrotask(()=>{
      if(disposed || (p.autoFocusRequest?.()??0)!==requestId || composerInput!==input)return;
      if(p.autoFocusBlocked?.() || !r.repo() || r.requirement())return;
      p.onAutoFocusHandled?.(requestId);
      input.focus();
    });
  }

  effect(()=>{
    scheduleAutoFocus(p.autoFocusRequest?.()??0,composerInput);
  });

  const req=()=>r.selectedRequirement();
  const {
    execution,isDelivered,
    skipModuleVerification,skipFullVerification,skipAnyVerification,
    skipBusy,skipDisabled
  }=createSessionSettingsState(r);
  const hasSessionSettings=computed(()=>!!r.repo());
  const canSelectTask=computed(()=>!r.readOnly() && !r.sessionReadOnly() && r.enabledSessionTasks().length>0);
  const canAddContent=computed(()=>!r.picking() && !r.busy() && !r.disconnected());
  const canOpenAddMenu=computed(()=>(!r.mobile || lifecycle()==='active') &&
    !r.picking() && (canAddContent() || hasSessionSettings() || canSelectTask()));
  const addMenuOpen=linkedSignal(()=>{
    void canOpenAddMenu();
    return false;
  });
  const showSkipTag=computed(()=>hasSessionSettings() && !isDelivered() && skipAnyVerification());
  const skipTagStatic=computed(()=>skipDisabled() || r.busy() || r.disconnected());
  const skipTagId=r.mobile?'composer-verification-status':'composer-skip-verification-tag';
  const skipTagLabel=computed(()=>{
    const mod=skipModuleVerification(),full=skipFullVerification();
    if(mod && full)return r.mobile?'已免验证':'已开启跳过验证';
    if(mod)return r.mobile?'已跳过模块检查':'已开启跳过模块检查';
    if(full)return r.mobile?'已跳过全量测试':'已开启跳过全量测试';
    return '';
  });
  const skipTagActionLabel=()=>r.mobile?skipTagLabel():skipTagLabel()+'，点击关闭';
  const canRestoreTag=computed(()=>showSkipTag() && !skipTagStatic());
  const canRestoreMenuModule=computed(()=>hasSessionSettings() && !isDelivered() && skipModuleVerification() && !skipDisabled());
  const canRestoreMenuFull=computed(()=>hasSessionSettings() && !isDelivered() && skipFullVerification() && !skipDisabled());
  const readOnlyBusy=computed(()=>r.actionBusy('set-read-only',r.activeRepo(),r.requirement()));
  const switchBackError=computed(()=>r.sessionReadOnly()?r.sessionModeError(false):'');
  const switchBackDisabled=computed(()=>r.busy() || r.disconnected() || readOnlyBusy() || !!switchBackError());
  const canRestore=(source:RestoreSource,target:RestoreTarget)=>{
    if(source==='tag')return canRestoreTag();
    if(target==='module')return canRestoreMenuModule();
    if(target==='full')return canRestoreMenuFull();
    return showSkipTag() && !skipDisabled();
  };
  let lastRestore:RestoreRequest|null=null;
  const restoreRequest=linkedSignal<RestoreRequest|null>(()=>{
    const key=r.draftKey();
    const tagOk=canRestoreTag();
    const menuModuleOk=canRestoreMenuModule();
    const menuFullOk=canRestoreMenuFull();
    if(!r.mobile){
      lastRestore=null;
      return null;
    }
    const pending=lastRestore;
    const ok=pending
      ? (pending.source==='tag'
          ? tagOk
          : pending.target==='module'
            ? menuModuleOk
            : pending.target==='full'
              ? menuFullOk
              : (menuModuleOk || menuFullOk))
      : false;
    if(!pending || pending.key!==key || !ok){
      lastRestore=null;
      return null;
    }
    return pending;
  });
  const restoreDialogTarget=computed<RestoreTarget>((previous:RestoreTarget|undefined)=>restoreRequest()?.target??previous??'all');
  const restoreDialog=computed(()=>restoreDialogCopy[restoreDialogTarget()]);
  function setRestoreRequest(next:RestoreRequest|null){
    lastRestore=next;
    restoreRequest.set(next);
  }
  function requestRestore(source:RestoreSource,target:RestoreTarget){
    if(restoreRequest() || !canRestore(source,target))return;
    addMenuOpen.set(false);
    setRestoreRequest({key:r.draftKey(),source,target});
  }
  function restoreVerification(){
    const request=restoreRequest();
    if(r.mobile && (!request || request.key!==r.draftKey()))return;
    const source=request?.source??'tag';
    const target=request?.target??'all';
    setRestoreRequest(null);
    if(!canRestore(source,target))return;
    if(source==='menu')hapticSelection();
    else hapticImpact('light');
    if(target==='module')void r.setSkipVerification({module:false});
    else if(target==='full')void r.setSkipVerification({full:false});
    else void r.setSkipVerification(false);
  }
  const skipTagPress=r.mobile
    ?createMobileSkipTagPress(()=>canRestore('tag','all') && !addMenuOpen() && !restoreRequest()?r.draftKey():null,()=>requestRestore('tag','all'))
    :{onPress:restoreVerification};
  const highlightedCodeRefId=()=>(r as RepoStore & {highlightedCodeRefId?:()=>string}).highlightedCodeRefId?.()??'';
  const inactive=()=>!isRequirementActive(req()?.state);
  const parsedLeading=computed(()=>{
    const text=r.draftValue();
    if(!text.startsWith('$'))return {skills:[],prefix:'',body:text};
    return splitLeadingSkills(text,r.skills()??[]);
  });
  const composerHeight=createComposerInputHeight({
    metric:()=>typeScale.body,
    scale:fontScale,
    draftKey:()=>r.draftKey(),
    body:()=>parsedLeading().body,
    composing
  });
  const inputHeight=composerHeight.inputHeight;
  const popoverOffset=()=>inputHeight()+COMPOSER_INPUT_PAD_TOTAL+space.lg;
  const attachments=()=>r.draftAttachments();
  const codeRefs=()=>r.draftRefs();
  const selectedOptions=():SelectedOption[]=>p.selectedOptions
    ? p.selectedOptions()
    : (p.selectedOptionLabels?.()??[]).map((label,index)=>({index,label}));
  const optionLabels=()=>selectedOptions().map(item=>item.label);
  const isCompactChip=()=>r.mobile || p.compact();
  const chipCloseSize=()=>isCompactChip()?22:18;
  const chipCloseSlop=()=>{
    const touch=mobileTouchSize();
    return touch
      ? {top:6,bottom:6,left:2,right:4}
      : isCompactChip()
        ? {top:4,bottom:4,left:2,right:4}
        : {top:3,bottom:3,left:2,right:2};
  };
  const skipTagHitSlop=()=>{
    const touch=mobileTouchSize();
    if(!touch)return isCompactChip()?{top:2,bottom:2,left:2,right:2}:undefined;
    return {top:4,bottom:4,left:2,right:2};
  };
  const codeRefJumpHitSlop=()=>{
    const touch=mobileTouchSize();
    if(!touch)return isCompactChip()?{top:3,bottom:3,left:2,right:0}:undefined;
    return {top:4,bottom:4,left:2,right:0};
  };
  const draftTask=()=>r.sessionReadOnly()?undefined:r.draftTask();
  const hasDraft=computed(()=>!!r.draftValue().trim() || attachments().length>0 || codeRefs().length>0 || optionLabels().length>0);
  const reviewIdle=()=>p.review && !composerFocused() && !editing() && !hasDraft() && !draftTask() && !stopAction();
  const skipTagMask=computed(()=>showSkipTag()?(skipModuleVerification()?1:0)+(skipFullVerification()?2:0):0);
  const chipSummary=computed(()=>selectedOptions().length+':'+codeRefs().length+':'+attachments().length+':'+(draftTask()?.id??'')+':'+skipTagMask());
  let lastChipDraftKey=untracked(()=>r.draftKey());
  let lastChipSummary=untracked(chipSummary);
  effect(()=>{
    const key=r.draftKey(),next=chipSummary();
    if(key!==lastChipDraftKey){
      lastChipDraftKey=key;
      lastChipSummary=next;
      return;
    }
    if(next===lastChipSummary)return;
    lastChipSummary=next;
    springLayout('fluid');
  });
  const sendScale=createAnimatedValue(1);
  let prevHasDraft=untracked(hasDraft);
  effect(()=>{
    const active=hasDraft();
    const becameActive=active && !prevHasDraft;
    prevHasDraft=active;
    if(!becameActive || reduceMotion())return;
    let alive=true;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!alive)return;
      sendScale.set(0.9);
      anim=Animated.spring(sendScale,{toValue:1,...spring.tactile});
      void anim.start();
    });
    return ()=>{alive=false;anim?.stop();};
  });
  const errMotion=createMotion();
  let lastComposerErr=untracked(()=>r.composerError());
  effect(()=>{
    const err=r.composerError();
    if(!err){
      lastComposerErr='';
      return;
    }
    if(err===lastComposerErr)return;
    lastComposerErr=err;
    hapticNotify('error');
    if(!reduceMotion()){
      let alive=true;
      queueMicrotask(()=>{
        if(alive)void errMotion.play(motions.headShake,{duration:280});
      });
      return ()=>{alive=false;};
    }
  });
  const mobileNarrowInset=space.xl;
  const mobileKeyboardOpen=computed(()=>r.mobile && keyboardFrame().height>0);
  const mobileTrayCount=computed(()=>
    selectedOptions().length
    + codeRefs().length
    + attachments().length
    + (draftTask()?1:0)
    + (r.mobile?parsedLeading().skills.length:0)
  );
  const mobileTrayExpanded=linkedSignal(()=>{
    void r.draftKey();
    void mobileKeyboardOpen();
    return false;
  });
  const mobileTrayCollapsed=computed(()=>mobileKeyboardOpen() && mobileTrayCount()>0 && !mobileTrayExpanded());
  const mobileTrayBounded=computed(()=>r.mobile && !mobileTrayCollapsed() && mobileTrayCount()>0 && (mobileKeyboardOpen() || mobileTrayCount()>=4));
  const mobileTrayMaxHeight=computed(()=>Math.max(
    96,
    Math.round(windowSize().height*(mobileKeyboardOpen()?0.22:0.28))
  ));
  const mobileTraySummary=computed(()=>{
    const parts:string[]=[];
    if(selectedOptions().length>0)parts.push('已选 '+selectedOptions().length+' 项');
    if(codeRefs().length>0)parts.push(codeRefs().length+' 处引用');
    if(attachments().length>0)parts.push(attachments().length+' 个附件');
    if(draftTask())parts.push('定向任务');
    if(r.mobile && parsedLeading().skills.length>0)parts.push(parsedLeading().skills.length+' 项技能');
    if(showSkipTag())parts.push(skipTagLabel());
    return parts.join(' / ');
  });
  const mobileTrayToggleHitSlop=()=>{
    const touch=mobileTouchSize();
    if(!touch)return undefined;
    return {top:6,bottom:4,left:2,right:2};
  };
  const mobileShouldExpand=computed(()=>editing() || hasDraft() || !!draftTask());
  const mobileExpanded=computed(()=>!r.mobile || mobileShouldExpand());
  let lastExpandDraftKey=untracked(()=>r.draftKey());
  let lastMobileExpanded=untracked(mobileExpanded);
  if(r.mobile)effect(()=>{
    const key=r.draftKey(),next=mobileExpanded();
    const switched=key!==lastExpandDraftKey;
    const changed=next!==lastMobileExpanded;
    lastExpandDraftKey=key;
    lastMobileExpanded=next;
    if(!changed)return;
    if(!switched && (next || !untracked(r.discussing))){
      springLayout('fluid');
    }
  });
  const stopAction=computed(()=>{
    if(r.mobile && r.actionBusy('stop-analysis'))return 'stop-analysis';
    if(hasDraft() || r.discussing())return null;
    if(req()?.state==='planning' || r.actionBusy('stop-analysis'))return 'stop-analysis';
    if(!r.mobile && !r.sessionReadOnly() && (execution()==='running' || execution()==='pausing'))return 'stop';
    return null;
  });
  const stopping=computed(()=>r.actionBusy('stop-analysis') || (!r.mobile && !r.sessionReadOnly() && (r.actionBusy('stop') || !!req()?.stopping)));
  const controlsBusy=computed(()=>r.busy() || r.discussing() || r.disconnected() || r.pasting() || r.picking() || stopping());
  const sendDisabled=computed(()=>controlsBusy() || composing() || !hasDraft());
  const isCentered=()=>!!p.centered?.();
  const isFloating=()=>typeof p.floating==='function'?p.floating():!!p.floating;
  const bottomInset=()=>p.bottomInset?.()??0;
  const composerBusy=()=>isRequirementActive(req()?.state) || r.discussing();
  const isDragOver=()=>!!p.dragOver?.();
  const composerLit=()=>editing() || isDragOver();

  const rawSkillToken=computed(()=>{
    if(composing())return null;
    const text=r.draftValue();
    if(!text.includes('$'))return null;
    const {start,end}=caret();
    return skillAtCaret(text,start,end);
  });
  const skillToken=computed(()=>{
    const tok=rawSkillToken();
    return tok && tok.start!==dismissedSkillStart()?tok:null;
  });
  const showSkillPicker=computed(()=>!!skillToken() && (editing() || composerFocused()));
  const pickerOpen=computed(()=>!!workflowSkill() || showSkillPicker());

  function applyPrediction(text:string){
    workflowSkill.set(null);
    dismissedSkillStart.set(null);
    r.setDraftValue(text,true);
    focusAt(text.length);
  }

  const predict=createComposerPredictController({
    repo:r,
    selectedOptionsCount:()=>optionLabels().length,
    pickerOpen:()=>pickerOpen(),
    onAccept:applyPrediction
  });
  const desktopPrediction=computed(()=>!r.mobile?predict.suggestion():null);
  const mobilePrediction=computed(()=>r.mobile?predict.suggestion():null);

  function acceptPrediction(){
    if(r.mobile && !reduceMotion())springLayout('fluid');
    predict.accept();
  }

  function dismissPrediction(){
    if(r.mobile && !reduceMotion())springLayout('fluid');
    predict.dismiss();
  }

  const mobilePredictOpacity=createAnimatedValue(1);
  const mobilePredictShift=createAnimatedValue(0);
  let lastMobilePredictDraftKey=untracked(()=>r.draftKey());
  let lastMobilePredictShown=untracked(()=>!!mobilePrediction());
  if(r.mobile)effect(()=>{
    const key=r.draftKey(),shown=!!mobilePrediction();
    const switched=key!==lastMobilePredictDraftKey;
    const changed=shown!==lastMobilePredictShown;
    lastMobilePredictDraftKey=key;
    lastMobilePredictShown=shown;
    if(!changed)return;
    if(!switched && !reduceMotion())springLayout('fluid');
    if(!shown || reduceMotion()){
      mobilePredictOpacity.set(1);
      mobilePredictShift.set(0);
      return;
    }
    let alive=true;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!alive || disposed)return;
      mobilePredictOpacity.set(0);
      mobilePredictShift.set(6);
      anim=Animated.parallel([
        Animated.timing(mobilePredictOpacity,{toValue:1,duration:motion.reveal,easing:'easeOut'}),
        Animated.spring(mobilePredictShift,{toValue:0,...spring.fluid})
      ]);
      void anim.start();
    });
    return ()=>{alive=false;anim?.stop();};
  });

  const mobilePredictAcceptHitSlop=()=>{
    const touch=mobileTouchSize();
    if(!touch)return {top:4,bottom:4,left:6,right:0};
    return {top:6,bottom:6,left:6,right:0};
  };
  const mobilePredictCloseHitSlop=()=>{
    const touch=mobileTouchSize();
    if(!touch)return {top:4,bottom:4,left:2,right:6};
    return {top:6,bottom:6,left:2,right:Math.max(8,touch-26-4)};
  };
  const singleLinePrediction=(text:string)=>text.replace(/\s*\n+\s*/g,' ').trim();

  const needsSkillCatalog=computed(()=>showSkillPicker() || hasLeadingSkillMention(r.draftValue()));
  effect(()=>{
    if(!needsSkillCatalog())return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled)return;
      untracked(()=>{
        if(r.skillsStale(skillCatalogTtlMs))r.loadSkills(false);
      });
    });
    return ()=>{cancelled=true;};
  });

  function clearDismissedIfMoved(nextInput:string,nextCaret:{start:number;end:number}){
    const dismissed=dismissedSkillStart();
    if(dismissed===null)return;
    const tok=composing() || !nextInput.includes('$')?null:skillAtCaret(nextInput,nextCaret.start,nextCaret.end);
    if(!tok || tok.start!==dismissed)dismissedSkillStart.set(null);
  }

  function onDraftChange(value:string){
    const prev=r.draftValue();
    if(value && value!==prev && untracked(predict.suggestion))dismissPrediction();
    const nextCaret=inferCaret(prev,value,caret());
    if(value!==prev)workflowSkill.set(null);
    caret.set(nextCaret);
    clearDismissedIfMoved(value,nextCaret);
    r.setDraftValue(value);
  }

  function triggerSkillPicker(){
    if(composing())return;
    if(untracked(predict.suggestion))dismissPrediction();
    const text=r.draftValue();
    const pos=Math.max(0,Math.min(caret().end,text.length));
    const needSpace=pos>0 && !/\s/.test(text[pos-1]);
    const insert=needSpace?' $':'$';
    const next=text.slice(0,pos)+insert+text.slice(pos);
    const nextPos=pos+insert.length;
    workflowSkill.set(null);
    dismissedSkillStart.set(null);
    r.setDraftValue(next);
    focusAt(nextPos);
  }

  function focusAt(pos:number){
    const input=composerInput,key=r.draftKey();
    const selection={start:pos,end:pos};
    caret.set(selection);
    if(!input)return;
    queueMicrotask(()=>{
      if(disposed || composerInput!==input || r.draftKey()!==key || caret()!==selection || composing())return;
      input.focus();
      input.setSelection(Math.max(0,pos-parsedLeading().prefix.length));
    });
  }

  function pickSkill(s:ChatSkill){
    const tok=skillToken();
    if(!tok)return;
    const {text:next,caret:pos,workflowStart}=applyPickedSkill(r.draftValue(),tok,s.name,r.skills()??[]);
    dismissedSkillStart.set(null);
    workflowSkill.set(s.workflows?.length?{workflows:s.workflows,start:workflowStart,draft:next}:null);
    r.setDraftValue(next);
    focusAt(pos);
  }

  function pickWorkflow(name:string){
    const selection=workflowSkill();
    if(!selection || composing())return;
    const text=r.draftValue();
    workflowSkill.set(null);
    if(text!==selection.draft)return;
    const start=selection.start;
    const before=text.slice(0,start);
    const after=text.slice(start);
    const command=(before && !/\s$/.test(before)?' ':'')+name+(/^\s/.test(after)?'':' ');
    const pos=Math.max(caret().end,start)+command.length;
    r.setDraftValue(before+command+after);
    focusAt(pos);
  }

  function dismissSkillPicker(){
    workflowSkill.set(null);
    dismissedSkillStart.set(rawSkillToken()?.start??null);
  }

  async function sendMessage(){
    if(sendDisabled())return;
    const key=r.draftKey();
    const sent=r.draftValue();
    const sentFiles=r.draftAttachments();
    const sentRefs=r.draftRefs();
    const choices=optionLabels();
    const questionTaskId=choices.length?req()?.question?.targetTaskId:undefined;
    const body=formatOptionReply(choices,sent);
    const text=[...sentRefs.map(item=>item.text),body].filter(s=>s.trim()).join('\n\n');
    if(!text && !sentFiles.length)return;
    hapticImpact('light');
    const receipt=r.sendDiscussion(text,sentFiles,questionTaskId);
    r.clearDraftFor(key,sent,sentFiles,sentRefs.map(item=>item.id));
    p.onClearOptions?.();
    composerHeight.reset();
    caret.set({start:0,end:0});
    workflowSkill.set(null);
    dismissedSkillStart.set(null);
    p.onSending?.();
    if(!(await receipt)){
      batch(()=>{
        const restoreCaret=key===r.draftKey() && !r.draftValue();
        r.restoreDraftFor(key,body,sentFiles,sentRefs);
        if(restoreCaret){
          const len=r.draftValue().length;
          caret.set({start:len,end:len});
        }
      });
    }
  }

  function removeSkill(name:string){
    if(composing())return;
    const offset=Math.max(0,caret().start-parsedLeading().prefix.length);
    const next=removeSkillMention(r.draftValue(),name);
    onDraftChange(next);
    focusAt(Math.min(next.length,parsedLeading().prefix.length+offset));
  }

  function Input(){
    return <SkillInput
      parsed={parsedLeading}
      caret={caret}
      composing={composing}
      height={inputHeight}
      compact={p.compact}
      tags={!r.mobile}
      paddingVertical={COMPOSER_INPUT_PAD_Y}
      onRemove={removeSkill}
      inputRef={el=>{
        composerInput=el;
        r.bindComposer(el,pos=>{workflowSkill.set(null);dismissedSkillStart.set(null);focusAt(pos);});
        scheduleAutoFocus(untracked(()=>p.autoFocusRequest?.()??0),el);
      }}
      accessibilityLabel="输入消息或补充说明"
      placeholder={inactive() || r.sessionReadOnly()?'输入消息或问题':r.mobile?'继续补充或调整':'继续补充或调整后，会重新评估相关任务'}
      prediction={desktopPrediction}
      predictionActive={()=>!r.mobile && editing() && !pickerOpen()}
      onAcceptPrediction={acceptPrediction}
      onDismissPrediction={dismissPrediction}
      submitBehavior={pickerOpen()?'newline':'submit'}
      onFocus={()=>setEditing(true)}
      onBlur={()=>setEditing(false)}
      onCompositionChange={e=>setComposing(e.composing)}
      onPaste={e=>void r.pasteFromEvent(e)}
      onSelectionChange={e=>{
        const next={start:e.start,end:e.end};
        caret.set(next);
        clearDismissedIfMoved(r.draftValue(),next);
      }}
      onContentSizeChange={e=>composerHeight.onContentSizeChange(e.size.height)}
      onSubmit={()=>{if(!pickerOpen())void sendMessage();}}
      onChange={e=>onDraftChange(e.value)}/>;
  }

  function SendControls(){
    return <If when={!!stopAction()} else={
      <View style={reduceMotion()?undefined:{transform:[{scale:sendScale}]}}>
        <Action variant="primary" shape="composer" centered touch={r.mobile || p.compact()}
          icon="send"
          disabled={sendDisabled()}
          busy={r.discussing()} label={r.discussing()?'发送中':'发送'} hint={r.discussing()?undefined:'发送 (Enter)'}
          onPress={()=>void sendMessage()}/>
      </View>
    }>
      <Action variant="danger" centered touch={r.mobile || p.compact()} shape="composer"
        icon="stop"
        label={stopAction()==='stop-analysis'?'停止分析':'停止会话'}
        disabled={controlsBusy() || composing()}
        busy={stopping()} busyLabel="正在停止"
        onPress={()=>{
          const action=stopAction();
          if(!action || controlsBusy() || composing())return;
          void r.sendCoordinator(action,'');
        }}/>
    </If>;
  }

  return <View onFocusIn={()=>composerFocused.set(true)} onFocusOut={()=>composerFocused.set(false)} style={{
    alignSelf:'center',width:'100%',
    maxWidth:isCentered()?chatLayout.column:undefined,
    paddingHorizontal:(p.compact()?space.md:p.gutter())+(r.mobile && !mobileExpanded() && textScale()===1?mobileNarrowInset:0),
    paddingTop:isCentered()?0:space.sm,
    paddingBottom:(p.review?space.sm:isCentered()?space.md:space.lg)+bottomInset(),
    ...(isFloating()?{pointerEvents:'box-none'}:{})
  }}>
    <If when={r.composerError()}>
      {err=><View class="mb-2" style={errMotion.style}><Text accessibilityLiveRegion="polite" class="text-destructive">{err()}</Text></View>}
    </If>
    <View
      ref={v=>{
        latestComposerAnchor=v;
        queueMicrotask(()=>{if(!disposed && latestComposerAnchor===v && untracked(composerAnchor)!==v)composerAnchor.set(v);});
      }}
      style={isFloating()?{pointerEvents:'box-none'}:undefined}>
      <If when={mobilePrediction()}>
        {text=><View testID="mobile-composer-predict-pill"
          class="mb-2 flex-row items-center rounded-full"
          style={{
            alignSelf:'flex-start',
            maxWidth:'100%',
            minWidth:0,
            minHeight:36,
            paddingLeft:space.xs,
            paddingRight:space.xs,
            gap:space.xs,
            ...mobileGlassIslandSurface(),
            ...(reduceMotion()?{}:{opacity:mobilePredictOpacity,transform:[{translateY:mobilePredictShift}]})
          }}>
          <Button testID="mobile-composer-predict-accept"
            accessibilityLabel={'填入建议：'+singleLinePrediction(text())}
            accessibilityHint="点击填入草稿并聚焦编辑"
            hitSlop={mobilePredictAcceptHitSlop()}
            onPress={()=>{hapticImpact('light');acceptPrediction();}}
            class={'flex-row items-center gap-2 pl-2 pr-1 py-1 rounded-full active:bg-accent/70 '+focusRingClass}
            activeStyle={pressScale()}
            style={{flexShrink:1,minWidth:0,minHeight:30,...pressTransition()}}>
            <View accessible={false} style={{flexShrink:0}}>
              <Glyph name="skill" size={13} tone="lead"/>
            </View>
            <Text class="text-foreground"
              style={{
                minWidth:0,
                flexShrink:1,
                ...typeScale.label,
                fontWeight:500,
                numberOfLines:1,
                textOverflow:'ellipsis'
              }}>
              {singleLinePrediction(text())}
            </Text>
          </Button>
          <Button testID="mobile-composer-predict-dismiss"
            accessibilityLabel="关闭输入建议"
            hitSlop={mobilePredictCloseHitSlop()}
            onPress={()=>{hapticSelection();dismissPrediction();}}
            class={'items-center justify-center rounded-full active:bg-accent '+focusRingClass}
            activeStyle={pressScale(true)}
            style={{width:26,height:26,flexShrink:0,...pressTransition(true)}}>
            <Glyph name="close" size={12} tone="muted"/>
          </Button>
        </View>}
      </If>
      <PrismComposerShell active={editing()} busy={composerBusy()} dragOver={isDragOver()} floating={isFloating()} mobilePill={r.mobile}>
      <View testID={editing()?'repo-composer-focused':'repo-composer'}
        ref={v=>{
          latestComposerBox=v;
          queueMicrotask(()=>{if(!disposed && latestComposerBox===v && untracked(composerBox)!==v)composerBox.set(v);});
        }}
        onLayout={e=>composerWidth.set(e.bounds.size.width)}
        class="p-2 gap-1"
        classList={{
          'bg-secondary':!isFloating() && isDragOver(),
          'bg-card':!isFloating() && !isDragOver(),
          'border':!isFloating(),
          'border-input':!isFloating() && !composerLit(),
          'border-transparent':!isFloating() && composerLit()
        }}
        style={{
          borderRadius:r.mobile?radius.composerPill:radius.composer,
          ...(isFloating()
            ? floatingComposerSurface({active:editing(),busy:composerBusy(),dragOver:isDragOver(),mobile:r.mobile})
            : (!reduceMotion()?{transitionProperty:'border-color, background-color',transitionDuration:motion.fast,transitionTimingFunction:easeOutCurve}:{}))
        }}>
        <If when={r.sessionReadOnly()}>
          <View testID="session-read-only" class="flex-row flex-wrap items-center justify-between gap-2 px-2 pt-1" style={{minWidth:0}}>
            <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
              <View style={{flexShrink:0}}><StatusDot tone="lead"/></View>
              <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} font-medium text-action-soft-foreground`} style={{flexShrink:0}}>
                原生对话
              </Text>
              <If when={!r.mobile && !p.compact()}>
                <Text class={captionClass} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {switchBackError() || '空闲时可随时切回编排模式'}
                </Text>
              </If>
            </View>
            <If when={!r.readOnly()}>
              <Action variant="chip" size="sm" compact centered touch={isCompactChip()}
                label="切回编排模式"
                busy={readOnlyBusy()}
                busyLabel="切换中"
                disabled={switchBackDisabled()}
                hint={switchBackError() || '切回编排模式，支持任务规划与多代理执行'}
                onPress={()=>{hapticSelection();void r.setSessionReadOnly(false);}}/>
            </If>
          </View>
        </If>
        <If when={isDragOver()}>
          <Text class={`${typeClass.label} text-ring px-2`}>{p.dragOver?.()==='code'?'松开引用代码':'松开添加附件'}</Text>
        </If>
        <If when={mobileTrayCollapsed()} else={(()=>{
          const trayBody=()=><>
            <If when={mobileKeyboardOpen() && mobileTrayCount()>0}>
              <View class="flex-row items-center justify-between gap-2 px-1">
                <Text class={captionClass} style={{...tabular,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {mobileTraySummary()}
                </Text>
                <Button testID="mobile-composer-tray-collapse"
                  accessibilityLabel="收起已附内容"
                  hitSlop={mobileTrayToggleHitSlop()}
                  onPress={()=>{hapticSelection();springLayout('fluid');mobileTrayExpanded.set(false);}}
                  class={'flex-row items-center gap-1 px-2 py-1 rounded-md hover:bg-muted active:bg-accent '+focusRingClass}
                  activeStyle={pressScale()}
                  style={{minHeight:26,flexShrink:0,...pressTransition()}}>
                  <Text class={`${typeClass.caption} font-medium text-muted-foreground`}>收起</Text>
                  <Glyph name="chevronUp" size={12} tone="muted"/>
                </Button>
              </View>
            </If>
            <If when={selectedOptions().length>0}>
              <View testID="repo-composer-choice-row" class={`${layoutSpace.inlineGap} ${layoutSpace.rowPad} bg-secondary`} style={{borderRadius:radius.composerInner,minWidth:0}}>
                <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                  <Text class="text-muted-foreground font-medium" style={{...chatType.meta,...tabular}}>
                    {'已选 '+selectedOptions().length+' 项'}
                  </Text>
                  <If when={!!p.onClearOptions}>
                    <Action variant="ghost" size="sm" compact centered touch={isCompactChip()} shape="composer" label="清空"
                      hint="清空选项" disabled={r.busy()} onPress={p.onClearOptions}/>
                  </If>
                </View>
                <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
                  <Each of={selectedOptions()} key={item=>item.index}>
                    {item=><View class="flex-row items-center rounded-full bg-card border border-input"
                      tooltip={tooltip(item().label)}
                      style={{
                        maxWidth:'100%',
                        minWidth:0,
                        minHeight:isCompactChip()?28:24,
                        paddingLeft:isCompactChip()?space.md:space.sm,
                        paddingRight:p.onRemoveOption?space.xs:(isCompactChip()?space.md:space.sm),
                        gap:space.xs
                      }}>
                      <Text class="text-foreground"
                        style={{
                          minWidth:0,flexShrink:1,
                          ...(isCompactChip()?typeScale.label:typeScale.caption),
                          fontWeight:500,
                          numberOfLines:1,textOverflow:'ellipsis'
                        }}>
                        {item().label}
                      </Text>
                      <If when={!!p.onRemoveOption}>
                        <Button accessibilityLabel={'移除选项 '+item().label}
                          tooltip={tooltip('移除 '+item().label)}
                          disabled={r.busy()}
                          hitSlop={chipCloseSlop()}
                          onPress={()=>{if(!r.busy()){hapticImpact('light');p.onRemoveOption?.(item().index);}}}
                          class={'items-center justify-center rounded-full hover:bg-muted active:bg-accent disabled:opacity-45 '+focusRingClass}
                          activeStyle={pressScale(true)}
                          style={{width:chipCloseSize(),height:chipCloseSize(),flexShrink:0,...pressTransition(true)}}>
                          <Glyph name="close" size={isCompactChip()?11:10} tone="muted"/>
                        </Button>
                      </If>
                    </View>}
                  </Each>
                </View>
              </View>
            </If>
            <If when={!!draftTask() || showSkipTag()}>
              <View class="flex-row flex-wrap items-center gap-2 px-1 pt-1" style={{minWidth:0}}>
                <If when={showSkipTag()}>
                  <If when={skipTagStatic()} else={
                    <Button testID={skipTagId}
                      accessibilityLabel={skipTagActionLabel()}
                      accessibilityHint={r.mobile?'确认后恢复自动验证':'恢复全部自动验证'}
                      tooltip={tooltip('当前会话'+skipTagActionLabel())}
                      hitSlop={skipTagHitSlop()}
                      {...skipTagPress}
                      class={'flex-row items-center gap-1 px-2 py-1 rounded-lg bg-warning/15 hover:bg-warning/20 active:bg-warning/25 '+focusRingClass}
                      activeStyle={pressScale()}
                      style={{alignSelf:'flex-start',minHeight:24,maxWidth:'100%',...pressTransition()}}>
                      <View style={{flexShrink:0}}><StatusDot tone="warning"/></View>
                      <Text class={`${typeClass.caption} font-semibold text-warning`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {skipTagLabel()}
                      </Text>
                      <View style={{flexShrink:0}}><Glyph name={r.mobile?'chevronRight':'close'} size={11} tone="warning"/></View>
                    </Button>
                  }>
                    <View testID={skipTagId}
                      accessibilityLabel={skipTagLabel()}
                      class="flex-row items-center gap-1 px-2 py-1 rounded-lg bg-warning/15"
                      style={{alignSelf:'flex-start',minHeight:24,maxWidth:'100%',opacity:skipBusy()?0.75:1}}>
                      <View style={{flexShrink:0}}><StatusDot tone="warning"/></View>
                      <Text class={`${typeClass.caption} font-semibold text-warning`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {skipTagLabel()}
                      </Text>
                    </View>
                  </If>
                </If>
                <If when={draftTask()}>
                  {task=><View testID="composer-task-tag" class="flex-row items-center gap-1 rounded-lg bg-task-avatar/85 pl-2 pr-1"
                    style={{alignSelf:'flex-start',maxWidth:'100%',minHeight:isCompactChip()?28:24}}>
                    <View style={{flexShrink:0}}><Glyph name="tree" size={13} tone="muted"/></View>
                    <Text class={`${typeClass.caption} font-medium text-task-ink`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{task().title}</Text>
                    <Button accessibilityLabel={'移除任务 '+task().title}
                      tooltip={tooltip('移除任务 '+task().title)}
                      disabled={r.readOnly()}
                      hitSlop={chipCloseSlop()}
                      onPress={()=>{if(!r.readOnly()){hapticImpact('light');r.removeDraftTask();}}}
                      class={'items-center justify-center rounded-full hover:bg-task-ink/15 active:bg-task-ink/25 disabled:opacity-45 '+focusRingClass}
                      activeStyle={pressScale(true)}
                      style={{width:chipCloseSize(),height:chipCloseSize(),flexShrink:0,...pressTransition(true)}}>
                      <Glyph name="close" size={isCompactChip()?11:10} tone="muted"/>
                    </Button>
                  </View>}
                </If>
              </View>
            </If>
            <If when={codeRefs().length>0}>
              <View testID="composer-code-refs" class="flex-row flex-wrap items-center gap-2 px-1 pt-1">
                <Each of={codeRefs()} key={item=>item.id}>
                  {item=>{
                    const highlighted=()=>highlightedCodeRefId()===item().id;
                    const target=computed(()=>parseCodeReferenceTarget(item()));
                    const isSource=()=>target().kind==='source';
                    return <View testID={'composer-code-ref-'+item().id}
                      class="flex-row items-center gap-1 pl-2 pr-1 border"
                      classList={{
                        'border-ring bg-hit':highlighted(),
                        'border-transparent bg-hit/55':!highlighted()
                      }}
                      style={{
                        maxWidth:'100%',minHeight:isCompactChip()?28:26,borderRadius:radius.composerInner,
                        ...(reduceMotion()?{}:{transitionProperty:'background-color, border-color',transitionDuration:motion.fast})
                      }}>
                      <Button accessibilityLabel={(isSource()?'在源码中查看 ':'在代码改动中查看 ')+item().label}
                        tooltip={tooltip((isSource()?'定位源码\n\n':'定位改动\n\n')+item().text)}
                        hitSlop={codeRefJumpHitSlop()}
                        onPress={()=>{
                          const loc=target();
                          if(loc.kind==='source'){
                            r.openInspector({kind:'source',file:loc.path,...(loc.line!==undefined?{line:loc.line}:{})});
                          }else if(p.compact()){
                            r.openInspector({
                              kind:'diff',
                              file:loc.path,
                              ...(loc.line!==undefined?{line:loc.line}:{}),
                              ...(loc.line!==undefined && loc.side!==undefined?{side:loc.side}:{})
                            });
                          }else{
                            r.openWideDiff(
                              loc.path,
                              undefined,
                              loc.line!==undefined?{line:loc.line,side:loc.side}:undefined
                            );
                          }
                        }}
                        class={'px-1 py-1 rounded hover:bg-hit active:bg-hit '+focusRingClass}
                        activeStyle={pressScale()}
                        style={{flexShrink:1,minWidth:0,...pressTransition()}}>
                        <Text class="text-link font-medium" style={{...codeFont,...typeScale.caption,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {item().label}
                        </Text>
                      </Button>
                      <Button accessibilityLabel={'移除代码引用 '+item().label}
                        accessibilityHint={'移除 '+item().label}
                        tooltip={tooltip('移除 '+item().label)}
                        disabled={r.busy()}
                        hitSlop={chipCloseSlop()}
                        onPress={()=>{if(!r.busy()){hapticImpact('light');r.removeCodeRef(item().id);}}}
                        class={'items-center justify-center rounded-full hover:bg-link/15 active:bg-link/25 disabled:opacity-45 '+focusRingClass}
                        activeStyle={pressScale(true)}
                        style={{width:chipCloseSize(),height:chipCloseSize(),flexShrink:0,...pressTransition(true)}}>
                        <Glyph name="close" size={isCompactChip()?11:10} tone="muted"/>
                      </Button>
                    </View>;
                  }}
                </Each>
              </View>
            </If>
            <ComposerAttachments files={attachments} previews={r.imagePreviews} compact={p.compact} disabled={r.busy}
              onPreview={p.onPreview} onRemove={file=>r.removeAttachment(file)}/>
            <If when={r.mobile}>
              <ComposerSkillTags skills={()=>parsedLeading().skills} compact={p.compact} onRemove={removeSkill}/>
            </If>
          </>;
          return <If when={mobileTrayBounded()} else={trayBody()}>
            <AppScroll testID="mobile-composer-tray-scroll" style={{maxHeight:mobileTrayMaxHeight()}} keyboardShouldPersistTaps="handled">
              <View class="gap-1">{trayBody()}</View>
            </AppScroll>
          </If>;
        })()}>
          <Button testID="mobile-composer-tray-summary"
            accessibilityLabel={'展开已附内容：'+mobileTraySummary()}
            hitSlop={mobileTrayToggleHitSlop()}
            onPress={()=>{hapticSelection();springLayout('fluid');mobileTrayExpanded.set(true);}}
            class={'flex-row items-center justify-between gap-2 px-3 py-1 rounded-xl bg-secondary/85 active:bg-accent '+focusRingClass}
            activeStyle={pressScale()}
            style={{minHeight:28,...pressTransition()}}>
            <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
              <If when={showSkipTag()}>
                <View style={{flexShrink:0}}><StatusDot tone="warning"/></View>
              </If>
              <Text class={`${typeClass.caption} font-medium text-foreground`}
                style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                {mobileTraySummary()}
              </Text>
            </View>
            <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
              <Text class={`${typeClass.caption} font-medium text-muted-foreground`}>展开</Text>
              <Glyph name="chevronDown" size={12} tone="muted"/>
            </View>
          </Button>
        </If>
        <ComposerUploadStatus active={r.picking} status={r.pickStatus} touch={()=>r.mobile || p.compact()} onCancel={r.cancelPick}/>
        <If when={r.mobile} else={<>
          <Input/>
          <View class="flex-row items-center gap-1" style={{display:reviewIdle()?'none':'flex'}}>
            <Action variant="ghost" centered touch={p.compact()} shape="composer" icon="attach"
              label="添加文件" busyLabel={r.pickStatus()} disabled={r.picking() || r.busy() || r.disconnected()}
              busy={r.picking()} onPress={()=>void r.pickFiles()}/>
            <Action variant="ghost" centered touch={p.compact()} shape="composer" icon="skill"
              label="插入技能" hint="插入技能 ($)" disabled={r.busy() || r.disconnected()}
              onPress={triggerSkillPicker}/>
            <If when={hasSessionSettings()}>
              <SessionSettingsPopover repo={r} compact={p.compact} offset={popoverOffset}/>
            </If>
            <If when={r.editAgentOptions()}>
              <SessionAgentFields existing={!!r.requirement()} sessionReadOnly={r.sessionReadOnly()} root={r.activeRepo()} agentCatalog={r.agentCatalog} value={r.agents()} compact={p.compact()}
                reviewer={r.reviewerConfig()}
                onReviewerChange={r.setReviewerConfig}
                reviewerBusy={r.actionBusy('set-reviewer-config',r.activeRepo(),r.requirement())}
                reviewerDisabled={isDelivered() || r.readOnly() || r.disconnected()}
                popoverOffset={popoverOffset}
                change={r.setAgents} disabled={r.busy()}/>
            </If>
            <View class="flex-1 pl-1" style={{minWidth:0}}>
              <If when={r.pasting()}>
                <StatusHint label="正在粘贴截图" style={{alignSelf:'flex-start'}}
                  trigger={<View accessibilityLiveRegion="polite" class="py-1"><Spinner size={14}/></View>}/>
              </If>
            </View>
            <If when={desktopPrediction()}>
              {text=><Button testID="composer-predict-tab-hint"
                accessibilityLabel={'填入预测：'+singleLinePrediction(text())}
                accessibilityHint="点击或按 Tab、右方向键填入草稿，按 Esc 关闭"
                tooltip={tooltip('按 Tab 或右方向键填入预测，Esc 关闭')}
                onPress={acceptPrediction}
                class={'group flex-row items-center gap-1 px-2 rounded-md border border-border bg-secondary/75 hover:bg-muted active:bg-accent '+focusRingClass}
                activeStyle={pressScale()}
                style={{minHeight:24,flexShrink:0,...pressTransition()}}>
                <Text class={`${typeClass.micro} font-medium text-muted-foreground group-hover:text-foreground`} style={codeFont}>Tab</Text>
                <If when={!p.compact()}>
                  <Text class={`${typeClass.micro} text-muted-foreground group-hover:text-foreground`}>填入</Text>
                </If>
              </Button>}
            </If>
            <SendControls/>
          </View>
        </>}>
          <View class="flex-row items-center gap-1">
            <AppMenu open={addMenuOpen()} onOpenChange={e=>{
              if(e.open && !canOpenAddMenu())return;
              if(e.open)composerInput?.blur();
              addMenuOpen.set(e.open);
            }}
              placement="top" align="start" minWidth={268} trigger={
                <Action variant="ghost" touch centered shape="composer" icon="plus"
                  label={hasSessionSettings()?(showSkipTag()?'添加内容与会话设置，'+skipTagLabel():'添加内容与会话设置'):'添加内容'}
                  dot={showSkipTag()?'warning':undefined}
                  dotTestID="session-settings-warning-dot"
                  disabled={!canOpenAddMenu()}/>
              }>
              <>
                <AppMenuItem icon="attach" label="添加文件" disabled={!canAddContent()} onSelect={()=>{addMenuOpen.set(false);void r.pickFiles();}}/>
                <AppMenuItem icon="skill" label="插入技能" disabled={!canAddContent()} onSelect={()=>{addMenuOpen.set(false);triggerSkillPicker();}}/>
                <If when={canSelectTask()}>
                  <AppMenuItem icon="tree" label="选择子任务" onSelect={()=>{addMenuOpen.set(false);r.openInspector({kind:'tasks'});}}/>
                </If>
                <If when={hasSessionSettings()}>
                  <>
                    <AppMenuSeparator/>
                    <Text class={`px-3 py-1 ${typeClass.caption} font-medium text-muted-foreground`}>会话设置</Text>
                    <SessionSettingsMenuItems repo={r} open={addMenuOpen} onRestore={target=>requestRestore('menu',target)}/>
                  </>
                </If>
              </>
            </AppMenu>
            <View class="flex-1" style={{minWidth:0}}><Input/></View>
            <SendControls/>
          </View>
        </If>
      </View>
    </PrismComposerShell>
    </View>
    <If when={r.mobile}>
      <AppDialog open={!!restoreRequest()} accessibilityLabel={restoreDialog().label} onOpenChange={e=>{if(!e.open)setRestoreRequest(null);}}>
        <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`}>
          <Text role="header" accessibilityLevel={2} class={`${typeClass.title} text-foreground`}>{restoreDialog().title}</Text>
          <Text class={`${typeClass.body} text-muted-foreground`}>{restoreDialog().description}</Text>
          <View class="flex-row flex-wrap justify-end gap-2">
            <Action touch variant="ghost" label="取消" onPress={()=>setRestoreRequest(null)}/>
            <Action touch variant="primary" label="确认恢复" onPress={restoreVerification}/>
          </View>
        </View>
      </AppDialog>
    </If>
    <If when={editing() && !pickerOpen() && (composerAnchor() || composerBox())}>
      <View accessible={false} style={{position:'absolute',width:0,height:0,pointerEvents:'none'}}>
        <Overlay anchor={(composerAnchor() || composerBox())!} style={{width:0,height:0}} onPressOutside={()=>composerInput?.blur()}/>
      </View>
    </If>
    <If when={pickerOpen() && composerBox()}>
      <AppOverlay anchor={composerBox()!} placement="top" align="start"
        width={Math.min(composerWidth() || 260,640)}
        onPressOutside={()=>{dismissSkillPicker();composerInput?.blur();}} onCancel={dismissSkillPicker}>
        <SkillPicker query={skillToken()?.query??''} active={()=>editing() && !composing()}
          workflows={workflowSkill()?.workflows} pickWorkflow={pickWorkflow}
          catalog={r.skills()} loading={r.skillsLoading()} error={r.skillsError()}
          reload={()=>r.loadSkills(true)} pick={pickSkill} dismiss={dismissSkillPicker}/>
      </AppOverlay>
    </If>
  </View>;
}
