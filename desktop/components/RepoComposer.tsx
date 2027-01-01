import {Animated,batch,cleanup,computed,createAnimatedValue,createMotion,effect,fontScale,keyboardFrame,keymap,lifecycle,linkedSignal,motions,Overlay,platform,reduceMotion,signal,Text,untracked,View,windowSize,type CompositeAnimation,type InputRef,type JSX,type Signal,type ViewRef} from 'nsh';
import {Button} from 'nsh/base';
import {draftAttachmentName} from '../../shared/chat';
import {confirmAlert} from '../../shared/ui';
import {
  applyPickedSkill,hasLeadingSkillMention,inferCaret,removeSkillMention,skillAtCaret,skillCatalogTtlMs,splitLeadingSkills,type ChatSkill,type SkillWorkflow
} from '../../shared/skills';
import {
  Action,AppMenu,AppMenuItem,AppOverlay,AppScroll,Glyph,PrismComposerShell,Spinner,StatusHint,chatLayout,codeFont,color,controlMetrics,easeOutCurve,floatingComposerSurface,focusRingClass,hapticImpact,hapticNotify,hapticSelection,mobileGlassIslandSurface,mobileTouchSize,motion,pressScale,pressTransition,primaryTouchShadow,radius,space,spring,springLayout,tabular,textScale,tooltip,typeClass,typeScale,type TypeMetric
} from '../../shared/ui';
import {SkillPicker} from '../SkillPicker';
import {ComposerAttachments,ComposerUploadStatus} from './ComposerAttachments';
import type {OpenPreviewFn} from './AttachmentPreviewDialog';
import {ComposerSettingsBar,createComposerSettingsBarState} from './ComposerSettingsBar';
import {NativeQueueTray} from './NativeQueueTray';
import {ComposerSkillTags,SkillInput} from './SkillInput';
import type {SentDraft} from '../store/repo/drafts';
import {createComposerPredictController} from '../store/composerPredictStore';
import {parseCodeReferenceTarget} from '../store/diffReference';
import {getTaskSpec,isRequirementActive,type NativeDiscussMode,type RepoStore} from '../store/repoStore';

export type SelectedOption=SentDraft['options'][number];
export type ComposerDragOver='code'|'file'|'file-path'|null;

export function formatOptionReply(options:string[],note:string){
  const picked=options.length>1?options.map(label=>'- '+label).join('\n'):(options[0]??'');
  return [picked,note].filter(s=>s.trim()).join('\n\n');
}

const COMPOSER_INPUT_PAD_Y=space.xs;
const COMPOSER_INPUT_PAD_TOTAL=COMPOSER_INPUT_PAD_Y*2;
const COMPOSER_INPUT_MAX_BASE=124;

export function createComposerInputHeight(options:{
  metric:()=>TypeMetric;
  maxLines?:number;
  scale:()=>number;
  draftKey:()=>string;
  body:()=>string;
  composing:()=>boolean;
}){
  const measured=signal<{height:number;scale:number;key:string}|null>(null);
  const base=signal<{height:number;scale:number}|null>(null);
  const singleLineHeight=()=>Math.round(options.metric().lineHeight*options.scale());
  const minMeasuredHeight=()=>Math.ceil(options.metric().fontSize*options.scale());
  const maxInputHeight=()=>options.maxLines
    ? singleLineHeight()*options.maxLines
    : Math.max(singleLineHeight(),Math.round(COMPOSER_INPUT_MAX_BASE*Math.max(1,options.scale()))-COMPOSER_INPUT_PAD_TOTAL);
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
  taskDrawer?:JSX.Element;
  bottomInset?:()=>number;
  agentSheetOpen?:Signal<boolean>;
  optionsSheetOpen?:Signal<boolean>;
  dragOver?:()=>ComposerDragOver;
  autoFocusRequest?:()=>number;
  autoFocusBlocked?:()=>boolean;
  onAutoFocusHandled?:(id:number)=>void;
  onEditingChange?:(editing:boolean)=>void;
  selectedOptions?:()=>SelectedOption[];
  selectedOptionLabels?:()=>string[];
  onRemoveOption?:(index:number)=>void;
  onRestoreOptions?:(selection:{key:string;options:number[]})=>void;
  onClearOptions?:()=>void;
  onSending?:()=>void;
}){
  const r=p.repo;
  const editing=r.composerEditing;
  const focusWithin=signal(false);
  const drawerFocused=signal(false);
  const composerFocused=()=>focusWithin() && !drawerFocused();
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
    if(active && r.mobile)focusWithin.set(true);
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
  const execution=()=>req()?.executionState??req()?.state;
  const canSelectTask=computed(()=>!r.readOnly() && r.enabledSessionTasks().length>0);
  const canAddContent=computed(()=>!r.picking() && !r.busy() && !r.disconnected());
  const canOpenAddMenu=computed(()=>(!r.mobile || lifecycle()==='active') &&
    !r.picking() && (canAddContent() || canSelectTask()));
  const addMenuOpen=linkedSignal(()=>{
    void canOpenAddMenu();
    return false;
  });
  const settingsPopupOpen=signal(false);
  const settings=createComposerSettingsBarState(r);
  const highlightedCodeRefId=()=>(r as RepoStore & {highlightedCodeRefId?:()=>string}).highlightedCodeRefId?.()??'';
  const inactive=()=>!isRequirementActive(req()?.state);
  const parsedLeading=computed(()=>{
    const text=r.draftValue();
    if(!text.startsWith('$'))return {skills:[],prefix:'',body:text};
    return splitLeadingSkills(text,r.skills()??[]);
  });
  const inputMetric=typeScale.body;
  const composerHeight=createComposerInputHeight({
    metric:()=>inputMetric,
    maxLines:r.mobile?6:undefined,
    scale:fontScale,
    draftKey:()=>r.draftKey(),
    body:()=>parsedLeading().body,
    composing
  });
  const inputHeight=composerHeight.inputHeight;
  const attachments=()=>r.draftAttachments();
  const codeRefs=()=>r.draftRefs();
  const selectedOptions=computed<SelectedOption[]>(()=>p.selectedOptions
    ? p.selectedOptions()
    : (p.selectedOptionLabels?.()??[]).map((label,index)=>({index,label})));
  const optionLabels=()=>selectedOptions().map(item=>item.label);
  const isCompactChip=()=>r.mobile || p.compact();
  const touchSize=mobileTouchSize()??44;
  const chipCloseSize=()=>r.mobile?touchSize:isCompactChip()?22:18;
  const chipCloseSlop=()=>r.mobile?undefined:isCompactChip()
    ? {top:4,bottom:4,left:2,right:4}
    : {top:3,bottom:3,left:2,right:2};
  const draftTask=()=>r.draftTask();
  const hasDraft=computed(()=>!!r.draftValue().trim() || attachments().length>0 || codeRefs().length>0 || optionLabels().length>0);
  const nativeLive=computed(()=>{
    if(!r.requirement())return false;
    const current=req();
    return current?.nativeLive!==undefined
      ? (current.nativeLive || r.interrupting())
      : (current?.state==='planning' || r.interrupting());
  });
  const nativeQueueMode=computed(()=>nativeLive() && hasDraft());
  const sendingMode=signal<'send'|NativeDiscussMode|null>(null);
  const nativeDualSend=computed(()=>nativeQueueMode() || (nativeLive() && r.actionBusy('discuss')));
  const queueSending=computed(()=>r.actionBusy('discuss') && sendingMode()==='queue');
  const interruptSending=computed(()=>r.actionBusy('discuss') && sendingMode()==='interrupt');
  const interruptShortcutLabel=()=>keymap.label('mod+enter');
  const reviewIdle=()=>!!p.review && !composerFocused() && !editing() && !hasDraft() && !draftTask() && !stopAction() && !settingsPopupOpen();
  const chipSummary=computed(()=>[selectedOptions().length,codeRefs().length,attachments().length,parsedLeading().skills.length,
    draftTask()?.id,r.mobile && nativeDualSend()].join(':'));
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
  let errorDraftKey=untracked(r.draftKey);
  effect(()=>{
    const key=r.draftKey(),err=r.composerError();
    if(!err || key!==errorDraftKey){
      errorDraftKey=key;
      lastComposerErr=err;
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
      return ()=>{alive=false;errMotion.reset();};
    }
  });
  const mobileKeyboardOpen=computed(()=>r.mobile && keyboardFrame().height>0);
  const questionTarget=()=>selectedOptions().length?req()?.question?.targetTaskId:undefined;
  const trayTarget=computed(()=>{
    const id=questionTarget();
    if(!id || id===draftTask()?.id)return draftTask();
    const task=r.sessionTasksById().get(id);
    return {id,title:task?getTaskSpec(task).title:id};
  });
  const trayCount=computed(()=>
    selectedOptions().length
    + codeRefs().length
    + attachments().length
    + (trayTarget()?1:0)
    + parsedLeading().skills.length
  );
  const previewLimit=r.mobile?1:3;
  const trayFoldable=computed(()=>mobileKeyboardOpen()?trayCount()>0:trayCount()>previewLimit+1);
  const trayExpanded=linkedSignal(()=>{
    void r.draftKey();
    void mobileKeyboardOpen();
    void trayFoldable();
    return false;
  });
  const trayCollapsed=()=>trayFoldable() && !trayExpanded();
  const trayPreview=()=>trayCollapsed()?(mobileKeyboardOpen()?0:previewLimit):trayCount();
  const optionLimit=()=>Math.max(0,trayPreview()-(trayTarget()?1:0));
  const refLimit=()=>Math.max(0,optionLimit()-selectedOptions().length);
  const fileLimit=()=>Math.max(0,refLimit()-codeRefs().length);
  const skillLimit=()=>Math.max(0,fileLimit()-attachments().length);
  const trayMaxHeight=()=>r.mobile
    ? Math.max(96,Math.min(152,Math.round(windowSize().height*(mobileKeyboardOpen()?0.22:0.28))))
    : 112;
  const trayCounts=computed(()=>{
    const parts:string[]=[];
    if(attachments().length>0)parts.push('附件'+attachments().length);
    if(codeRefs().length>0)parts.push('引用'+codeRefs().length);
    if(selectedOptions().length>0)parts.push('已选 '+selectedOptions().length+' 项');
    if(parsedLeading().skills.length>0)parts.push('技能 '+parsedLeading().skills.length);
    return parts;
  });
  const targetTitle=computed(()=>{
    const task=trayTarget();
    return task?'至 '+(task.title || task.id):'';
  });
  const traySummary=()=>[targetTitle(),...trayCounts()].filter(Boolean).join('，');
  const stopAction=computed(()=>{
    if(r.mobile && r.actionBusy('stop-analysis'))return 'stop-analysis';
    if(hasDraft() || r.discussing() || (nativeLive() && r.actionBusy('discuss')))return null;
    if(req()?.state==='planning' || r.interrupting() || r.actionBusy('stop-analysis'))return 'stop-analysis';
    if(!r.mobile && (execution()==='running' || execution()==='pausing'))return 'stop';
    return null;
  });
  const stopping=computed(()=>r.actionBusy('stop-analysis') || (!r.mobile && (r.actionBusy('stop') || !!req()?.stopping)));
  const controlsBusy=computed(()=>r.busy() || r.discussing() || r.disconnected() || r.pasting() || r.picking() || stopping());
  const sendDisabled=computed(()=>controlsBusy() || composing() || !hasDraft());
  const isCentered=()=>!!p.centered?.();
  const isFloating=()=>typeof p.floating==='function'?p.floating():!!p.floating;
  const useGlass=()=>r.mobile || isFloating();
  const bottomInset=()=>p.bottomInset?.()??0;
  const composerBusy=()=>isRequirementActive(req()?.state) || r.interrupting() || r.discussing();
  const isDragOver=()=>!!p.dragOver?.();
  const dragOverLabel=()=>{
    const kind=p.dragOver?.();
    if(kind==='code')return '松开引用代码';
    if(kind==='file-path')return '松开插入路径';
    return '松开添加附件（按住 Shift 插入路径）';
  };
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
  const mobileCollapsed=computed(()=>r.mobile && !editing() && !composerFocused() && !composing()
    && !addMenuOpen() && !settingsPopupOpen() && !pickerOpen());
  const mobilePadding=()=>mobileCollapsed()?space.xs:space.sm;
  const separateMobileSend=computed(()=>{
    if(!r.mobile || !nativeDualSend() || !composerWidth())return false;
    const scale=textScale();
    const middle=mobileCollapsed()
      ? space.sm+typeScale.caption.fontSize*scale*(trayTarget() && trayCounts().length?11:7)
      : (settings.showAgent()?touchSize+space.gutter*scale:0)
        +(settings.showExecutionOptions()?touchSize+(settings.executionOptionsSummary().active?space.lg*scale:0):0);
    // Action 为常态和忙态中较宽的标签占位，打断发送和入队中共 7 字。
    const actions=controlMetrics.md.padX*4+controlMetrics.md.fontSize*scale*7+space.xs;
    return composerWidth()-2*mobilePadding()-touchSize-middle<actions;
  });
  const mobilePlaceholder=()=>nativeLive()?'输入消息（默认排队）':inactive()?'输入消息或问题':'继续补充或调整';
  const mobileDraftSummary=computed(()=>parsedLeading().body.trim().replace(/\s+/g,' '));

  function TrayContext(){
    return <View class="flex-row flex-wrap items-center gap-1" style={{minWidth:0}}>
      <If when={targetTitle()}>
        <Text class={`${typeClass.caption} flex-1 font-medium text-task-ink`}
          style={{minWidth:4*typeScale.caption.fontSize*textScale(),numberOfLines:1,textOverflow:'ellipsis'}}>{targetTitle()}</Text>
      </If>
      <If when={trayCounts().length>0}>
        <Text class={`${typeClass.caption} text-lead-ink`} style={{...tabular,maxWidth:'100%'}}>
          {(mobileCollapsed()?trayCounts().slice(0,2):trayCounts()).join('  ')}
        </Text>
      </If>
    </View>;
  }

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

  let lastModEnterInterruptAt=0;
  function triggerInterruptShortcut():boolean{
    if(r.mobile || composing() || pickerOpen())return false;
    if(nativeQueueMode() && !sendDisabled()){
      lastModEnterInterruptAt=Date.now();
      void sendMessage('interrupt');
      return true;
    }
    if(lastModEnterInterruptAt && Date.now()-lastModEnterInterruptAt<80){
      return true;
    }
    return false;
  }

  if(!r.mobile && platform.os==='macos')effect(()=>{
    if(!editing() || composing() || pickerOpen() || !nativeQueueMode())return;
    return keymap.bind('ctrl+enter',()=>{void triggerInterruptShortcut();},{when:'always'});
  });

  function canRestoreOptions(sent:SentDraft){
    const question=r.activeQuestion();
    return !!p.onRestoreOptions && !!question && sent.questionKey===r.questionKey()
      && sent.options.every(item=>question.options[item.index]===item.label)
      && !selectedOptions().length
      && (!sent.questionTaskId || !draftTask() || draftTask()===sent.task || draftTask()?.id===sent.questionTaskId);
  }
  function restoreOptions(sent:SentDraft){
    if(sent.options.length && canRestoreOptions(sent)){
      p.onRestoreOptions?.({key:sent.questionKey,options:sent.options.map(item=>item.index)});
    }
  }
  const activeQuestionKey=computed(()=>r.activeQuestion()?r.questionKey():'');
  function matchesDraft(sent:SentDraft){
    return sent.text===r.draftValue() && sent.task===draftTask()
      && (sent.files.length?sent.files===attachments():!attachments().length)
      && (sent.refs.length?sent.refs===codeRefs():!codeRefs().length);
  }
  const retryAvailable=computed(()=>{
    const sent=r.failedDraft();
    if(!sent?.restored || !matchesDraft(sent) || (sent.options.length && sent.questionKey!==activeQuestionKey()))return false;
    const choices=selectedOptions();
    return choices.length===sent.options.length && choices.every((item,i)=>item.index===sent.options[i].index);
  });
  let lastRestored:SentDraft|undefined;
  effect(()=>{
    const sent=r.failedDraft();
    if(!sent?.restored || (sent.options.length && (!p.onRestoreOptions || sent.questionKey!==activeQuestionKey()))){
      lastRestored=undefined;
      return;
    }
    if(lastRestored!==sent){
      lastRestored=sent;
      untracked(()=>{if(matchesDraft(sent))restoreOptions(sent);});
    }
    if(!retryAvailable())untracked(()=>r.setFailedDraft(r.draftKey()));
  });
  const recoveryLabel=()=>{
    const sent=r.failedDraft();
    if(!sent)return '';
    if(!sent.restored)return '找回原消息';
    if(!retryAvailable())return '';
    if(nativeLive())return sent.mode==='interrupt'?'重试打断发送':'重试排队';
    return '重试发送';
  };
  const failureMessage=()=>{
    const sent=r.failedDraft();
    if(!sent)return r.composerError();
    const status=!sent.restored?'新输入已保留':retryAvailable()
      ? (sent.options.length?'已恢复草稿和选项':'已恢复草稿'):'原问题不可用，未恢复选项';
    const other=r.composerError();
    return ['发送失败',status,sent.reason,other!==sent.reason?other:''].filter(Boolean).join('。');
  };

  async function recoverMessage(){
    const sent=r.failedDraft(),key=r.draftKey();
    if(!sent || controlsBusy() || composing())return;
    if(sent.restored){
      if(retryAvailable() && !pickerOpen())void sendMessage(sent.mode);
      return;
    }
    const canAppend=!!(sent.text || sent.files.length || sent.refs.length || canRestoreOptions(sent));
    const target=sent.questionTaskId || sent.task?.title;
    const description=[
      target?'定向任务 '+target:'',
      sent.options.length?'选项 '+sent.options.map(item=>item.label).join('、'):'',
      sent.refs.length?'引用 '+sent.refs.map(item=>item.label).join('、'):'',
      sent.files.length?'附件 '+sent.files.map(draftAttachmentName).join('、'):'',
      sent.text,
      sent.options.length && !canRestoreOptions(sent)?'原选项无法追加，将保留当前选择。':'',
      target && draftTask()?'将保留当前定向任务。':''
    ].filter(Boolean).join('\n\n');
    const result=await confirmAlert({
      title:'未发送的消息',description,closeOnEscape:true,closeOnBackdropPress:true,
      actions:[{id:'cancel',label:'取消',role:'cancel'},...(canAppend?[{id:'append',label:'追加到草稿'}]:[])]
    });
    if(result.action!=='append' || disposed || key!==r.draftKey() || sent!==r.failedDraft() || controlsBusy() || composing())return;
    batch(()=>{
      if(!r.restoreDraftFor(key,selectedOptions().length?{...sent,task:undefined}:sent,true))return;
      restoreOptions(sent);
      r.setFailedDraft(key);
      if(r.composerError()===sent.reason)r.setComposerError('');
      focusAt(r.draftValue().length);
    });
  }

  async function sendMessage(mode?:NativeDiscussMode){
    if(sendDisabled())return;
    const key=r.draftKey();
    const options=selectedOptions();
    const effectiveMode:NativeDiscussMode|undefined=nativeLive()?(mode??'queue'):undefined;
    const sent:SentDraft={
      text:r.draftValue(),files:attachments(),refs:codeRefs(),task:draftTask(),options,
      questionKey:options.length?r.questionKey():'',
      questionTaskId:options.length?r.activeQuestion()?.targetTaskId:undefined,mode:effectiveMode
    };
    const body=formatOptionReply(options.map(item=>item.label),sent.text);
    const text=[...sent.refs.map(item=>item.text),body].filter(s=>s.trim()).join('\n\n');
    if(!text && !sent.files.length)return;
    hapticImpact(effectiveMode==='interrupt'?'medium':'light');
    sendingMode.set(effectiveMode??'send');
    const receipt=batch(()=>{
      r.setFailedDraft(key);
      const request=r.sendDiscussion(text,sent.files,sent.questionTaskId,effectiveMode);
      r.clearDraftFor(key,sent.text,sent.files,sent.refs.map(item=>item.id));
      if(draftTask())r.removeDraftTask(key);
      p.onClearOptions?.();
      return request;
    });
    composerHeight.reset();
    caret.set({start:0,end:0});
    workflowSkill.set(null);
    dismissedSkillStart.set(null);
    if(effectiveMode!=='queue')p.onSending?.();
    const ok=await receipt;
    if(!disposed && sendingMode()!==null)sendingMode.set(null);
    if(!ok){
      batch(()=>{
        const current=!disposed && key===r.draftKey();
        const restored=(!current || (!composing() && !selectedOptions().length)) && r.restoreDraftFor(key,sent);
        r.setFailedDraft(key,sent,restored);
        if(current && restored){
          const len=sent.text.length;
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
      tags={false}
      mobileMetric={r.mobile?inputMetric:undefined}
      paddingVertical={r.mobile?0:COMPOSER_INPUT_PAD_Y}
      onRemove={removeSkill}
      inputRef={el=>{
        composerInput=el;
        r.bindComposer(el,pos=>{workflowSkill.set(null);dismissedSkillStart.set(null);focusAt(pos);},triggerInterruptShortcut);
        scheduleAutoFocus(untracked(()=>p.autoFocusRequest?.()??0),el);
      }}
      accessibilityLabel="输入消息"
      placeholder={r.mobile
        ? mobilePlaceholder()
        : nativeLive()?'输入消息（Enter 排队，'+interruptShortcutLabel()+' 打断发送）':inactive()?'输入消息或问题':'继续补充或调整'}
      prediction={desktopPrediction}
      predictionActive={()=>!r.mobile && editing() && !pickerOpen()}
      onAcceptPrediction={acceptPrediction}
      onDismissPrediction={dismissPrediction}
      submitBehavior={pickerOpen()?'newline':'submit'}
      onFocus={()=>setEditing(true)}
      onBlur={()=>setEditing(false)}
      onCompositionChange={e=>setComposing(e.composing)}
      onPaste={e=>void r.pasteFromEvent(e)}
      onKeyPress={e=>{
        if(!r.mobile && e.key==='Enter' && (e.ctrlKey || e.metaKey) && !e.altKey){
          triggerInterruptShortcut();
        }
      }}
      onSelectionChange={e=>{
        const next={start:e.start,end:e.end};
        caret.set(next);
        clearDismissedIfMoved(r.draftValue(),next);
      }}
      onContentSizeChange={e=>composerHeight.onContentSizeChange(e.size.height)}
      onSubmit={()=>{if(!pickerOpen())void sendMessage(nativeLive()?'queue':undefined);}}
      onChange={e=>onDraftChange(e.value)}/>;
  }

  function SettingsBar(){
    return <ComposerSettingsBar
      repo={r}
      state={settings}
      hidden={r.mobile?mobileCollapsed:reviewIdle}
      agentSheetOpen={p.agentSheetOpen}
      optionsSheetOpen={p.optionsSheetOpen}
      onPopupOpenChange={open=>settingsPopupOpen.set(open)}/>;
  }

  function UploadStatus(){
    return <ComposerUploadStatus active={r.picking} status={r.pickStatus} touch={()=>r.mobile} onCancel={r.cancelPick}/>;
  }

  function SendButton(){
    if(!r.mobile)return <Action variant="primary" shape="composer" centered touch={false}
      icon="send"
      disabled={sendDisabled()}
      busy={r.discussing()} label={r.discussing()?'发送中':'发送'} hint={r.discussing()?undefined:'发送 (Enter)'}
      onPress={()=>void sendMessage()}/>;

    const activeSurface=()=>!sendDisabled() || r.discussing();
    return <Button accessibilityLabel={r.discussing()?'发送中':'发送'} disabled={sendDisabled()} busy={r.discussing()}
      onPress={()=>void sendMessage()}
      class={'items-center justify-center rounded-full '+focusRingClass}
      activeStyle={sendDisabled()?undefined:pressScale(true)}
      style={{width:touchSize,height:touchSize,...pressTransition(true)}}>
      <View class="items-center justify-center rounded-full" style={{
        width:36,height:36,
        backgroundColor:activeSurface()?color.action:color.tint,
        boxShadow:activeSurface()?primaryTouchShadow:undefined,
        opacity:activeSurface()?1:0.55,
        ...pressTransition(true)
      }}>
        <If when={r.discussing()} else={
          <Glyph name="send" size={21} tone={activeSurface()?'action':'muted'}/>
        }>
          <Spinner size={18} tone="action"/>
        </If>
      </View>
    </Button>;
  }

  function SendControls(){
    return <If when={!!stopAction()} else={
      <If when={nativeDualSend()} else={
        <View style={reduceMotion()?undefined:{transform:[{scale:sendScale}]}}>
          <SendButton/>
        </View>
      }>
        <View testID="composer-native-send-controls" class="flex-row flex-wrap items-center justify-end shrink-0"
          style={{maxWidth:'100%',gap:r.mobile?space.xs:space.sm}}>
          <Action variant="tonal" size={!r.mobile && p.compact()?'sm':'md'} shape="composer" centered touch={r.mobile}
            disabled={sendDisabled()}
            busy={interruptSending()} busyLabel="打断中"
            label="打断发送"
            hint={r.mobile?undefined:'打断回复并发送 ('+interruptShortcutLabel()+')'}
            onPress={()=>void sendMessage('interrupt')}/>
          <View style={reduceMotion()?undefined:{transform:[{scale:sendScale}]}}>
            <Action variant="primary" size={!r.mobile && p.compact()?'sm':'md'} shape="composer" centered touch={r.mobile}
              disabled={sendDisabled()}
              busy={queueSending()} busyLabel="入队中"
              label="排队"
              hint={r.mobile?undefined:'排队发送 (Enter)'}
              onPress={()=>void sendMessage('queue')}/>
          </View>
        </View>
      </If>
    }>
      <Action variant="danger" centered touch={r.mobile} shape="composer"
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

  return <View onFocusIn={()=>{if(!mobileCollapsed())focusWithin.set(true);}} onFocusOut={()=>focusWithin.set(false)} style={{
    alignSelf:'center',width:'100%',
    maxWidth:isCentered()?chatLayout.column:undefined,
    paddingHorizontal:r.mobile || p.compact()?space.md:p.gutter(),
    paddingTop:isCentered()?0:space.sm,
    paddingBottom:(p.review || r.mobile?space.sm:space.md)+bottomInset(),
    ...(isFloating()?{pointerEvents:'box-none'}:{})
  }}>
    <If when={failureMessage()}>
      {err=><View class="mb-2 flex-row flex-wrap items-center gap-2 rounded-lg bg-card px-3 py-1" style={reduceMotion()?undefined:errMotion.style}>
        <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}
          style={{flexGrow:1,flexShrink:1,flexBasis:180,minWidth:0}}>{err()}</Text>
        <If when={recoveryLabel()}>{label=>
          <Action variant="tonal" size={r.mobile?'lg':'sm'} touch={r.mobile} label={label()}
            disabled={controlsBusy() || composing() || (retryAvailable() && (sendDisabled() || pickerOpen()))}
            onPress={()=>void recoverMessage()}/>
        }</If>
      </View>}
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
            minHeight:touchSize,
            paddingLeft:space.xs,
            paddingRight:space.xs,
            gap:space.xs,
            ...mobileGlassIslandSurface(),
            ...(reduceMotion()?{}:{opacity:mobilePredictOpacity,transform:[{translateY:mobilePredictShift}]})
          }}>
          <Button testID="mobile-composer-predict-accept"
            accessibilityLabel={'填入建议：'+singleLinePrediction(text())}
            accessibilityHint="填入输入框"
            onPress={()=>{hapticImpact('light');acceptPrediction();}}
            class={'flex-row items-center gap-2 pl-2 pr-1 py-1 rounded-full active:bg-accent/70 '+focusRingClass}
            activeStyle={pressScale()}
            style={{flexShrink:1,minWidth:touchSize,minHeight:touchSize,...pressTransition()}}>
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
            onPress={()=>{hapticSelection();dismissPrediction();}}
            class={'items-center justify-center rounded-full active:bg-accent '+focusRingClass}
            activeStyle={pressScale(true)}
            style={{width:touchSize,height:touchSize,flexShrink:0,...pressTransition(true)}}>
            <Glyph name="close" size={12} tone="muted"/>
          </Button>
        </View>}
      </If>
      <NativeQueueTray repo={r} compact={p.compact} onPromote={p.onSending}/>
      <If when={r.mobile && r.picking()}>
        <View class="mb-2"><UploadStatus/></View>
      </If>
      <If when={p.taskDrawer}>{drawer=>
        <View onFocusIn={()=>drawerFocused.set(true)} onFocusOut={()=>drawerFocused.set(false)}>
          {drawer()}
        </View>
      }</If>
      <PrismComposerShell active={editing()} busy={composerBusy()} dragOver={isDragOver()} floating={isFloating()} mobilePill={r.mobile}>
      <View testID={editing()?'repo-composer-focused':'repo-composer'}
        ref={v=>{
          latestComposerBox=v;
          queueMicrotask(()=>{if(!disposed && latestComposerBox===v && untracked(composerBox)!==v)composerBox.set(v);});
        }}
        onLayout={e=>{
          const width=e.bounds.size.width;
          if(width>0 && Math.abs(width-composerWidth())>0.5)composerWidth.set(width);
        }}
        class={r.mobile?'gap-1':'p-2 gap-1'}
        classList={{
          'bg-secondary':!useGlass() && isDragOver(),
          'bg-card':!useGlass() && !isDragOver(),
          'border':!useGlass(),
          'border-input':!useGlass() && !composerLit(),
          'border-transparent':!useGlass() && composerLit()
        }}
        style={{
          borderRadius:r.mobile?radius.composerPill:radius.composer,
          ...(r.mobile?{paddingHorizontal:mobilePadding(),paddingVertical:mobileCollapsed()?0:space.xs}:{}),
          ...(useGlass()
            ? floatingComposerSurface({active:editing(),busy:composerBusy(),dragOver:isDragOver(),mobile:r.mobile})
            : (!reduceMotion()?{transitionProperty:'border-color, background-color',transitionDuration:motion.fast,transitionTimingFunction:easeOutCurve}:{}))
        }}>
        <If when={isDragOver()}>
          <Text class={`${typeClass.label} text-ring px-2`}>{dragOverLabel()}</Text>
        </If>
        <If when={!mobileCollapsed() && trayCount()>0}>
          <View class="flex-row items-center gap-1" style={{minWidth:0}}>
            <If when={trayPreview()>0}>
              <AppScroll testID={r.mobile?'mobile-composer-tray-scroll':'composer-tray-scroll'}
                class="flex-1" contentClass="flex-row flex-wrap items-center gap-1 p-1"
                style={{maxHeight:trayMaxHeight(),minHeight:0,minWidth:0}} keyboardShouldPersistTaps="handled">
                <If when={trayTarget()}>
                  {task=><View testID="composer-task-tag" class="flex-row items-center gap-1 rounded-lg bg-task-avatar/85 pl-2 pr-1"
                    style={{maxWidth:'100%',minHeight:isCompactChip()?28:24}}>
                    <View style={{flexShrink:0}}><Glyph name="tree" size={13} tone="muted"/></View>
                    <Text class={`${typeClass.caption} font-medium text-task-ink`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{questionTarget()?'回复 '+task().title:task().title}</Text>
                    <If when={!questionTarget()}>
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
                    </If>
                  </View>}
                </If>
                <If when={optionLimit()>0 && selectedOptions().length>0}>
                  <View testID="repo-composer-choice-row" class="flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
                    <Each of={selectedOptions().slice(0,optionLimit())} key={item=>item.index}>
                      {item=><View class="flex-row items-center rounded-full bg-secondary"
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
                    <If when={!!p.onClearOptions && selectedOptions().length>1 && optionLimit()>=selectedOptions().length}>
                      <Action variant="ghost" size={r.mobile?'md':'sm'} compact={!r.mobile} centered touch={r.mobile} shape="composer"
                        label="清空选项" disabled={r.busy()} onPress={p.onClearOptions}/>
                    </If>
                  </View>
                </If>
                <If when={refLimit()>0 && codeRefs().length>0}>
                  <View testID="composer-code-refs" class="flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
                    <Each of={codeRefs().slice(0,refLimit())} key={item=>item.id}>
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
                          <Button accessibilityLabel={(isSource()?'预览文件 ':'在代码改动中查看 ')+item().label}
                            hitSlop={!r.mobile && p.compact()?{top:3,bottom:3,left:2,right:0}:undefined}
                            onPress={()=>{
                              const loc=target();
                              if(loc.kind==='source'){
                                r.openFilePreview(loc.path,loc.line);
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
                            style={{flexShrink:1,minWidth:r.mobile?touchSize:0,minHeight:r.mobile?touchSize:undefined,justifyContent:'center',...pressTransition()}}>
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
                <ComposerAttachments files={attachments} limit={fileLimit()} previews={r.imagePreviews} compact={p.compact} disabled={r.busy}
                  onPreview={p.onPreview} onRemove={file=>r.removeAttachment(file)}/>
                <ComposerSkillTags skills={()=>parsedLeading().skills.slice(0,skillLimit())} compact={p.compact} onRemove={removeSkill}/>
              </AppScroll>
            </If>
            <If when={trayFoldable()}>
              <Button testID={r.mobile?(trayCollapsed()?'mobile-composer-tray-summary':'mobile-composer-tray-collapse'):'composer-tray-toggle'}
                expanded={trayExpanded()}
                accessibilityLabel={(trayCollapsed()?'展开已附内容，':'收起已附内容，')+traySummary()}
                onPress={()=>{hapticSelection();springLayout('fluid');trayExpanded.set(!trayExpanded());}}
                class={'flex-row shrink-0 items-center gap-1 px-2 py-1 rounded-lg hover:bg-muted active:bg-accent '+focusRingClass}
                classList={{'w-full bg-secondary/85':!trayPreview()}}
                activeStyle={pressScale()}
                style={{minHeight:r.mobile?touchSize:26,maxWidth:'100%',...pressTransition()}}>
                <If when={!trayPreview()}>
                  <View class="flex-1" style={{minWidth:0}}><TrayContext/></View>
                </If>
                <Text class={`${typeClass.caption} font-medium text-muted-foreground`} style={tabular}>
                  {trayExpanded()?'收起':trayPreview()?'另有 '+(trayCount()-trayPreview())+' 项':'展开'}
                </Text>
                <Glyph name={trayExpanded()?'chevronUp':'chevronDown'} size={12} tone="muted"/>
              </Button>
            </If>
          </View>
        </If>
        <If when={r.mobile} else={<>
          <UploadStatus/>
          <Input/>
          <View class="flex-row flex-wrap items-center justify-end gap-1" style={{display:reviewIdle()?'none':'flex'}}>
            <Action variant="ghost" centered touch={false} shape="composer" icon="attach"
              label="添加文件" disabled={r.picking() || r.busy() || r.disconnected()}
              onPress={()=>void r.pickFiles()}/>
            <Action variant="ghost" centered touch={false} shape="composer" icon="skill"
              label="插入技能" hint="插入技能 ($)" disabled={r.busy() || r.disconnected()}
              onPress={triggerSkillPicker}/>
            <View class="flex-1 pl-1" style={{minWidth:0}}>
              <If when={r.pasting()}>
                <StatusHint label="正在粘贴截图" style={{alignSelf:'flex-start'}}
                  trigger={<View accessibilityLiveRegion="polite" class="py-1"><Spinner size={14}/></View>}/>
              </If>
            </View>
            <If when={desktopPrediction()}>
              {text=><Button testID="composer-predict-tab-hint"
                accessibilityLabel={'填入预测：'+singleLinePrediction(text())}
                accessibilityHint="按 Tab 或点击填入，Esc 关闭"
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
          <View focusable={false} onPress={()=>{if(!editing())composerInput?.focus();}}
            accessibilityElementsHidden={mobileCollapsed()}
            importantForAccessibility={mobileCollapsed()?'no-hide-descendants':'auto'}
            style={mobileCollapsed()
              ? {position:'absolute',left:space.xs,right:space.xs,top:0,opacity:0,pointerEvents:'none'}
              : {paddingHorizontal:space.xs,paddingVertical:space.sm,minHeight:touchSize,justifyContent:'center'}}>
            <Input/>
          </View>
          <View class="flex-row items-center" classList={{'flex-wrap':separateMobileSend()}}>
            <AppMenu open={addMenuOpen()} onOpenChange={e=>{
              if(e.open && !canOpenAddMenu())return;
              addMenuOpen.set(e.open);
              if(e.open)composerInput?.blur();
            }}
              placement="top" align="start" minWidth={200} trigger={
                <Button accessibilityLabel="添加内容" expanded={addMenuOpen()} hasPopup disabled={!canOpenAddMenu()}
                  class={'relative items-center justify-center rounded-full active:bg-accent disabled:opacity-45 '+focusRingClass}
                  activeStyle={pressScale(true)}
                  style={{width:touchSize,height:touchSize,flexShrink:0,...pressTransition(true)}}>
                  <Glyph name="plus" size={22} tone="muted"/>
                  <If when={mobileCollapsed() && trayCount()>0}>
                    <View accessible={false} class="absolute top-0 right-0 items-center rounded-full bg-lead-avatar px-1"
                      style={{minWidth:space.lg,pointerEvents:'none'}}>
                      <Text class={`${typeClass.micro} text-lead-ink`} style={tabular}>{trayCount()}</Text>
                    </View>
                  </If>
                </Button>
              }>
              <>
                <AppMenuItem icon="attach" label="添加文件" disabled={!canAddContent()} onSelect={()=>{addMenuOpen.set(false);void r.pickFiles();}}/>
                <AppMenuItem icon="skill" label="插入技能" disabled={!canAddContent()} onSelect={()=>{addMenuOpen.set(false);triggerSkillPicker();}}/>
                <If when={canSelectTask()}>
                  <AppMenuItem icon="tree" label="选择子任务" onSelect={()=>{addMenuOpen.set(false);r.openInspector({kind:'tasks'});}}/>
                </If>
              </>
            </AppMenu>
            <View class="flex-1" style={{minWidth:0}}>
              <If when={mobileCollapsed()}>
                <Button testID="mobile-composer-summary" focusable expanded={false}
                  accessibilityLabel={['输入消息',traySummary(),mobileDraftSummary()].filter(Boolean).join('，')}
                  accessibilityHint="展开并编辑消息"
                  onPress={()=>composerInput?.focus()}
                  class={'justify-center px-1 py-1 rounded-lg active:bg-accent '+focusRingClass}
                  style={{minHeight:touchSize,minWidth:0}}>
                  <If when={trayCount()>0}><TrayContext/></If>
                  <Text class={mobileDraftSummary()?'text-foreground':'text-muted-foreground'}
                    style={{...inputMetric,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {mobileDraftSummary() || mobilePlaceholder()}
                  </Text>
                </Button>
              </If>
              <SettingsBar/>
            </View>
            <View class={separateMobileSend()?'w-full flex-row items-center justify-end pt-1':'shrink-0'}>
              <SendControls/>
            </View>
          </View>
        </If>
      </View>
    </PrismComposerShell>
      <If when={!r.mobile}><SettingsBar/></If>
    </View>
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
