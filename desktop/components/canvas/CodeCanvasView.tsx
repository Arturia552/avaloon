import {
  batch,cleanup,computed,effect,keymap,linkedSignal,platform,signal,Text,untracked,View,windowSize,
  type Bounds,type InputRef,type JSX,type Point,type ViewRef
} from 'nsh';
import type {
  EditorBlock,EditorBounds,EditorDecoration,EditorRange,EditorRef,EditorSelection
} from 'nsh/base';
import {
  buildInlineDiffLineNumbers,
  composeInlineDiffReview,
  type CanvasDiffHunk,
  type CanvasInlineEditResponse,
  type CanvasKind,
  type InlineDiffBlockLayout,
  type InlineDiffDecision
} from '../../../shared/canvas';
import {
  Action,AppCodeEditor,AppInput,AppOverlay,Glyph,IconButton,StatusDot,
  codeFont,color,hapticImpact,hapticSelection,pushToast,space,tabular,typeClass,typeScale
} from '../../../shared/ui';

export type CodeCanvasInlineEditRequest={
  startLine:number;
  endLine:number;
  instruction:string;
  content:string;
  filePath?:string|null;
};

export type CodeCanvasViewProps={
  content:string;
  kind?:CanvasKind;
  language?:string|null;
  filePath?:string|null;
  isStub?:boolean;
  label:string;
  editable?:boolean;
  canInlineEdit?:boolean;
  saving?:boolean;
  canQuote?:boolean;
  bottomInset?:number;
  onSave?:(nextContent:string,changeNote?:string,filePath?:string|null)=>Promise<boolean>|boolean;
  onRequestInlineEdit?:(req:CodeCanvasInlineEditRequest)=>Promise<CanvasInlineEditResponse|null>;
  onCancelInlineEdit?:()=>void;
  onQuoteSelection?:(startLine:number,endLine:number,excerpt:string,filePath?:string|null)=>void;
};

type InlinePromptTarget={
  startLine:number;
  endLine:number;
  highlightRange:EditorRange;
  boundsRange:EditorRange;
  baseContent:string;
  filePath:string|null;
};

type InlineReviewSession={
  id:number;
  baseContent:string;
  filePath:string|null;
  summary:string;
  instruction:string;
  startLine:number;
  endLine:number;
  hunks:CanvasDiffHunk[];
};

type InlineEditPreset={
  readonly label:string;
  readonly instruction:string;
};

type InlineEditKindConfig={
  readonly presets:readonly InlineEditPreset[];
  readonly placeholder:string;
  readonly unchangedFallback:string;
};

const CODE_INLINE_EDIT_PRESETS:readonly InlineEditPreset[]=[
  {label:'简化重构',instruction:'简化重构选中代码，提高可读性与可维护性，保持原有行为不变'},
  {label:'补全错误处理',instruction:'为选中代码补全边界校验与错误处理，避免静默失败'},
  {label:'添加注释',instruction:'为选中代码补充简洁清晰的中文注释，说明关键逻辑与边界条件'}
];

const MARKDOWN_INLINE_EDIT_PRESETS:readonly InlineEditPreset[]=[
  {label:'润色表达',instruction:'润色选中文档段落，提升表达清晰度与专业度，保持原意与 Markdown 结构'},
  {label:'精简结构',instruction:'精简选中文档内容，删减冗余表述并优化标题与列表层次'},
  {label:'补全细节',instruction:'为选中文档补充关键细节、示例或上下文说明，使内容更完整'}
];

const CHART_INLINE_EDIT_PRESETS:readonly InlineEditPreset[]=[
  {label:'优化标题与配置',instruction:'优化图表 JSON 的标题、副标题与展示 options 配置，保持合法图表规范'},
  {label:'调整数据与字段',instruction:'调整选中区域的图表数据项或字段映射，保持数值有效且结构一致'},
  {label:'校验修复结构',instruction:'检查并修复图表 JSON 的语法、必填字段与数据类型错误，确保可正常渲染'}
];

const GRAPHIC_INLINE_EDIT_PRESETS:readonly InlineEditPreset[]=[
  {label:'优化布局配色',instruction:'优化选中图形的布局层次、间距与配色对比度，保持视觉清晰'},
  {label:'简化节点结构',instruction:'简化选中图形的冗余节点、路径或连线结构，提升可读性并保持核心含义'},
  {label:'补充标注说明',instruction:'为选中图形补充清晰的文字标注、分组标题或关键流向说明'}
];

function resolveInlineEditConfig(kind?:CanvasKind):InlineEditKindConfig{
  switch(kind??'code'){
    case 'markdown':
      return {
        presets:MARKDOWN_INLINE_EDIT_PRESETS,
        placeholder:'输入文档改写指令（如润色、精简、补全），回车提交...',
        unchangedFallback:'AI 未产生文档变更，请调整指令后重试'
      };
    case 'chart':
      return {
        presets:CHART_INLINE_EDIT_PRESETS,
        placeholder:'输入图表 JSON 修改指令（如优化配置、调整字段），回车提交...',
        unchangedFallback:'AI 未产生图表变更，请调整指令后重试'
      };
    case 'svg':
      return {
        presets:GRAPHIC_INLINE_EDIT_PRESETS,
        placeholder:'输入 SVG 图形修改指令（如优化布局、配色、标注），回车提交...',
        unchangedFallback:'AI 未产生图形变更，请调整指令后重试'
      };
    case 'mermaid':
      return {
        presets:GRAPHIC_INLINE_EDIT_PRESETS,
        placeholder:'输入 Mermaid 图表修改指令（如优化布局、简化节点），回车提交...',
        unchangedFallback:'AI 未产生图形变更，请调整指令后重试'
      };
    default:
      return {
        presets:CODE_INLINE_EDIT_PRESETS,
        placeholder:'输入代码改写指令（如重构、错误处理、加注释），回车提交...',
        unchangedFallback:'AI 未产生代码变更，请调整指令后重试'
      };
  }
}

const BLOCK_HEADER_PT=32;
const BLOCK_LINE_PT=18;
const BLOCK_PREVIEW_PAD_TOP=5;
const BLOCK_PREVIEW_PAD_BOTTOM=6;

function orderedRange(selection?:EditorSelection):EditorRange|null{
  if(!selection)return null;
  const {anchor,head}=selection;
  const order=anchor.line-head.line || anchor.column-head.column;
  if(!order)return null;
  return order<0?{start:anchor,end:head}:{start:head,end:anchor};
}

function formatLineLabel(startLine:number,endLine:number):string{
  return startLine===endLine?`L${startLine}`:`L${startLine}-L${endLine}`;
}

function formatHunkLineRange(baseStartLine:number,baseEndLine:number):string{
  if(baseEndLine<baseStartLine){
    return `L${Math.max(1,baseStartLine)} 插入`;
  }
  return formatLineLabel(baseStartLine,baseEndLine);
}

function errorMessage(err:unknown,fallback:string):string{
  if(err instanceof Error && err.message.trim())return err.message.trim();
  if(typeof err==='string' && err.trim())return err.trim();
  return fallback;
}

function lineEndColumn(text:string,offsets:number[],lineIdx:number):number{
  if(!text.length || lineIdx<0 || lineIdx>=offsets.length)return 0;
  const start=offsets[lineIdx];
  let end=lineIdx+1<offsets.length?offsets[lineIdx+1]-1:text.length;
  if(end>start && text.charCodeAt(end-1)===13)end--;
  return Math.max(0,end-start);
}

function resolveTargetFromSelection(
  sel:EditorSelection|null,
  text:string,
  offsets:number[],
  filePath:string|null
):InlinePromptTarget{
  const maxLine=text.length===0?1:offsets.length;
  const ordered=orderedRange(sel??undefined);
  let startLine=1;
  let endLine=1;
  if(ordered){
    startLine=Math.max(1,Math.min(ordered.start.line+1,maxLine));
    const rawEnd=ordered.end.line+(ordered.end.column===0?0:1);
    endLine=Math.max(startLine,Math.min(rawEnd,maxLine));
  }else if(sel){
    startLine=Math.max(1,Math.min(sel.head.line+1,maxLine));
    endLine=startLine;
  }
  const highlightRange:EditorRange={
    start:{line:startLine-1,column:0},
    end:{line:endLine-1,column:lineEndColumn(text,offsets,endLine-1)}
  };
  return {
    startLine,
    endLine,
    highlightRange,
    boundsRange:ordered??highlightRange,
    baseContent:text,
    filePath
  };
}

export function CodeCanvasView(p:CodeCanvasViewProps){
  const editing=linkedSignal(()=>{
    void p.label;
    void p.filePath;
    void p.content;
    return false;
  });
  const draft=linkedSignal(()=>{
    void p.filePath;
    return p.content;
  });
  const primarySelection=linkedSignal<EditorSelection|null>(()=>{
    void p.label;
    void p.filePath;
    void p.content;
    return null;
  });
  const viewFocused=signal(false);
  const editorFocused=signal(false);

  const promptOpen=signal(false);
  const promptTarget=signal<InlinePromptTarget|null>(null);
  const overlayAnchor=signal<Bounds|ViewRef|null>(null);
  const instruction=signal('');
  const promptComposing=signal(false);
  const inlineLoading=signal(false);
  const inlineError=signal('');

  const reviewSession=signal<InlineReviewSession|null>(null);
  const decisions=signal<InlineDiffDecision[]>([]);
  const reviewSaving=signal(false);

  let editorRef:EditorRef|null=null;
  let toolbarRef:ViewRef|null=null;
  let aiTriggerRef:ViewRef|null=null;
  let retryTriggerRef:ViewRef|null=null;
  let promptInputRef:InputRef|null=null;
  let promptOpenSeq=0;
  let requestSeq=0;
  let reviewSessionSeq=0;
  let disposed=false;

  const currentText=()=>editing()?draft():p.content;
  const dirty=computed(()=>editing() && draft()!==p.content);
  const canEdit=()=>!!p.editable && platform.desktop && !!p.onSave;
  const canAiEdit=()=>!!p.canInlineEdit && platform.desktop && !!p.onRequestInlineEdit && !!p.onSave;
  const reviewActive=()=>!!reviewSession();
  const inlineEditConfig=computed(()=>resolveInlineEditConfig(p.kind));

  const composedReview=computed(()=>{
    const session=reviewSession();
    if(!session)return null;
    return composeInlineDiffReview(session.baseContent,session.hunks,decisions());
  });

  const reviewLineLabels=computed<string[]|null>(()=>{
    const session=reviewSession();
    const review=composedReview();
    if(!session || !review || review.error)return null;
    return buildInlineDiffLineNumbers(session.baseContent,session.hunks,decisions());
  });

  const editorLineNumbers=computed<boolean|((line:number)=>string)>(()=>{
    const labels=reviewLineLabels();
    if(!labels)return true;
    return (line:number)=>labels[line]??String(line+1);
  });

  const blockLayoutById=computed(()=>{
    const map=new Map<string,InlineDiffBlockLayout>();
    const session=reviewSession();
    const review=composedReview();
    if(!session || !review)return map;
    for(const item of review.blocks){
      map.set(`${session.id}:${item.hunkId}`,item);
    }
    return map;
  });

  const editorBlocks=computed<EditorBlock[]>(()=>{
    const session=reviewSession();
    const review=composedReview();
    if(!session || !review)return [];
    return review.blocks.map(item=>({
      id:`${session.id}:${item.hunkId}`,
      line:item.line,
      placement:item.placement,
      height:item.height
    }));
  });

  const editorDecorations=computed<EditorDecoration[]>(()=>{
    const review=composedReview();
    if(review){
      return review.decorations.map(dec=>{
        const decRange:EditorRange={
          start:{line:dec.startLine,column:0},
          end:{line:dec.endLine,column:dec.endColumn}
        };
        if(dec.kind==='deleted_marker'){
          return {
            range:decRange,
            lineStyle:{
              borderTopWidth:1,
              borderTopColor:color.tintDangerBorder
            },
            gutter:{
              placement:'before',
              style:{backgroundColor:color.dotDanger}
            },
            overviewRuler:{
              lane:'left',
              style:{backgroundColor:color.dotDanger}
            }
          };
        }
        return {
          range:decRange,
          lineStyle:{backgroundColor:color.tintSuccessSubtle},
          gutter:{
            placement:'lines',
            style:{backgroundColor:color.dotSuccess}
          },
          overviewRuler:{
            lane:'left',
            style:{backgroundColor:color.dotSuccess}
          }
        };
      });
    }
    const target=promptOpen()?promptTarget():null;
    if(target){
      return [{
        range:target.highlightRange,
        lineStyle:{backgroundColor:color.tintAccentSubtle},
        gutter:{
          placement:'lines',
          style:{backgroundColor:color.accent}
        }
      }];
    }
    return [];
  });

  const editorValue=()=>composedReview()?.displayText ?? currentText();
  const isEditorReadOnly=()=>reviewActive() || !editing() || !!p.saving || reviewSaving() || inlineLoading();

  const overlayWidth=computed(()=>{
    const w=windowSize().width;
    return w>0?Math.min(400,Math.max(280,w-space.xl*2)):380;
  });

  const lineStarts=computed(()=>{
    const text=currentText();
    const offsets=[0];
    for(let i=text.indexOf('\n');i>=0;i=text.indexOf('\n',i+1))offsets.push(i+1);
    return offsets;
  });

  const range=computed(()=>orderedRange(primarySelection()??undefined));

  function extractSelection(sel:EditorRange):string{
    const offsets=lineStarts();
    if(sel.end.line>=offsets.length)return '';
    return currentText().slice(offsets[sel.start.line]+sel.start.column,offsets[sel.end.line]+sel.end.column);
  }

  const selectedLines=computed(()=>{
    const cur=range();
    if(!cur)return null;
    return {
      startLine:cur.start.line+1,
      endLine:cur.end.line+(cur.end.column===0?0:1)
    };
  });

  const hasSelectionText=computed(()=>{
    const cur=range();
    return !!cur && extractSelection(cur).length>0;
  });

  const aiLineBadge=computed(()=>{
    const sel=selectedLines();
    if(sel)return formatLineLabel(sel.startLine,sel.endLine);
    const cur=primarySelection();
    if(!cur)return '';
    const maxLine=currentText().length===0?1:lineStarts().length;
    const line=Math.max(1,Math.min(cur.head.line+1,maxLine));
    return formatLineLabel(line,line);
  });

  function cancelInFlightRequest(){
    const wasLoading=untracked(inlineLoading);
    requestSeq++;
    if(wasLoading){
      inlineLoading.set(false);
      p.onCancelInlineEdit?.();
    }
  }

  function clearReviewState(){
    batch(()=>{
      reviewSession.set(null);
      decisions.set([]);
      reviewSaving.set(false);
    });
  }

  function closePrompt(){
    promptOpenSeq++;
    batch(()=>{
      promptOpen.set(false);
      promptTarget.set(null);
      overlayAnchor.set(null);
      inlineError.set('');
      promptComposing.set(false);
    });
  }

  function cancelOrClosePrompt(){
    const wasLoading=untracked(inlineLoading);
    if(!untracked(promptOpen) && !wasLoading)return;
    cancelInFlightRequest();
    closePrompt();
    queueMicrotask(()=>{if(!disposed)editorRef?.focus();});
  }

  function resetAllInlineState(){
    promptOpenSeq++;
    cancelInFlightRequest();
    batch(()=>{
      promptOpen.set(false);
      promptTarget.set(null);
      overlayAnchor.set(null);
      instruction.set('');
      promptComposing.set(false);
      inlineError.set('');
      reviewSession.set(null);
      decisions.set([]);
      reviewSaving.set(false);
    });
  }

  let lastResetKind=untracked(()=>p.kind??'code');
  let lastResetLabel=untracked(()=>p.label);
  let lastResetFilePath=untracked(()=>p.filePath??'');
  let lastResetContent=untracked(()=>p.content);
  effect(()=>{
    const nextKind=p.kind??'code';
    const nextLabel=p.label;
    const nextFilePath=p.filePath??'';
    const nextContent=p.content;
    if(nextKind===lastResetKind && nextLabel===lastResetLabel && nextFilePath===lastResetFilePath && nextContent===lastResetContent)return;
    lastResetKind=nextKind;
    lastResetLabel=nextLabel;
    lastResetFilePath=nextFilePath;
    lastResetContent=nextContent;
    resetAllInlineState();
  });

  effect(()=>{
    if(!canAiEdit() && (untracked(inlineLoading) || untracked(promptOpen) || untracked(reviewSession))){
      resetAllInlineState();
    }
  });

  cleanup(()=>{
    disposed=true;
    const hadInFlight=untracked(inlineLoading);
    promptOpenSeq++;
    requestSeq++;
    editorRef=null;
    toolbarRef=null;
    aiTriggerRef=null;
    retryTriggerRef=null;
    promptInputRef=null;
    if(hadInFlight){
      p.onCancelInlineEdit?.();
    }
  });

  async function resolveOverlayAnchor(
    targetRange:EditorRange,
    fallbackRef:ViewRef|null
  ):Promise<Bounds|ViewRef|null>{
    const editor=editorRef;
    if(!editor)return fallbackRef;
    let editorRect:{bounds:Bounds;pagePosition:Point}|null=null;
    try{
      editorRect=await editor.node.measure();
    }catch{
      editorRect=null;
    }
    const viewportHeight=editorRect?.bounds.size.height??0;
    const isBoxVisible=(box:EditorBounds):boolean=>{
      const pb=box.pageBounds;
      if(!Number.isFinite(pb.origin.x) || !Number.isFinite(pb.origin.y))return false;
      if(!Number.isFinite(pb.size.height) || pb.size.height<=0)return false;
      if(viewportHeight>0){
        const localTop=box.bounds.origin.y;
        const localBottom=localTop+box.bounds.size.height;
        if(localBottom<=0 || localTop>=viewportHeight)return false;
      }
      return true;
    };

    try{
      const boxes=await editor.rangeBounds(targetRange);
      const visible=boxes.filter(isBoxVisible);
      if(visible.length>0){
        let minX=Infinity,minY=Infinity,maxX=-Infinity,maxY=-Infinity;
        for(const box of visible){
          const {origin,size}=box.pageBounds;
          minX=Math.min(minX,origin.x);
          minY=Math.min(minY,origin.y);
          maxX=Math.max(maxX,origin.x+Math.max(1,size.width));
          maxY=Math.max(maxY,origin.y+size.height);
        }
        if(editorRect && viewportHeight>0){
          const editorTop=editorRect.pagePosition.y;
          const editorBottom=editorTop+viewportHeight;
          minY=Math.max(minY,editorTop);
          maxY=Math.min(maxY,editorBottom);
        }
        if(maxY>minY){
          return {
            origin:{x:minX,y:minY},
            size:{width:Math.max(1,maxX-minX),height:maxY-minY}
          };
        }
      }
    }catch{
      // Fall through to caretBounds
    }

    try{
      const caret=await editor.caretBounds();
      if(caret && isBoxVisible(caret)){
        return caret.pageBounds;
      }
    }catch{
      // Fall through to toolbar button ref
    }

    return fallbackRef;
  }

  async function openInlinePrompt(opts?:{retry?:boolean}){
    if(!canAiEdit() || p.saving || untracked(reviewSaving))return;
    const openId=++promptOpenSeq;
    const activeReview=untracked(reviewSession);
    const isRetry=!!opts?.retry || !!activeReview;

    let target:InlinePromptTarget;
    let anchorRange:EditorRange;
    let fallbackRef:ViewRef|null;

    if(isRetry && activeReview){
      const review=untracked(composedReview);
      const anchorLine=review?.blocks[0]?.line ?? Math.max(0,activeReview.startLine-1);
      anchorRange={start:{line:anchorLine,column:0},end:{line:anchorLine,column:0}};
      target={
        startLine:activeReview.startLine,
        endLine:activeReview.endLine,
        highlightRange:{
          start:{line:Math.max(0,activeReview.startLine-1),column:0},
          end:{line:Math.max(0,activeReview.endLine-1),column:0}
        },
        boundsRange:anchorRange,
        baseContent:activeReview.baseContent,
        filePath:activeReview.filePath
      };
      fallbackRef=retryTriggerRef ?? aiTriggerRef ?? toolbarRef;
    }else{
      let sel=untracked(primarySelection);
      if(!sel && editorRef){
        try{
          const live=await editorRef.selections();
          if(disposed || openId!==promptOpenSeq)return;
          sel=live.at(-1)??null;
          if(sel)primarySelection.set(sel);
        }catch{
          sel=null;
        }
      }
      target=resolveTargetFromSelection(sel,untracked(currentText),untracked(lineStarts),untracked(()=>p.filePath??null));
      anchorRange=target.boundsRange;
      fallbackRef=aiTriggerRef ?? toolbarRef;
    }

    const anchor=await resolveOverlayAnchor(anchorRange,fallbackRef);
    if(disposed || openId!==promptOpenSeq)return;

    batch(()=>{
      promptTarget.set(target);
      overlayAnchor.set(anchor);
      inlineError.set('');
      if(isRetry && activeReview){
        instruction.set(activeReview.instruction);
      }
      promptOpen.set(true);
    });
    queueMicrotask(()=>{
      if(!disposed && untracked(promptOpen))promptInputRef?.focus();
    });
  }

  function applyPreset(presetInstruction:string){
    if(untracked(inlineLoading))return;
    hapticSelection();
    batch(()=>{
      instruction.set(presetInstruction);
      inlineError.set('');
    });
    queueMicrotask(()=>{if(!disposed)promptInputRef?.focus();});
  }

  async function submitInlineEdit(){
    const target=untracked(promptTarget);
    const text=untracked(instruction).trim();
    if(!canAiEdit() || !target || !text || untracked(inlineLoading) || p.saving || untracked(reviewSaving))return;
    const seq=++requestSeq;
    batch(()=>{
      inlineLoading.set(true);
      inlineError.set('');
    });
    try{
      const res=await p.onRequestInlineEdit!({
        startLine:target.startLine,
        endLine:target.endLine,
        instruction:text,
        content:target.baseContent,
        ...(target.filePath?{filePath:target.filePath}:{})
      });
      if(disposed || seq!==requestSeq)return;
      if(!res)return;
      if(res.unchanged || !res.hunks.length){
        const note=res.summary?.trim();
        inlineError.set(note && note!=='无需修改'?note:untracked(inlineEditConfig).unchangedFallback);
        return;
      }
      const initialDecisions:InlineDiffDecision[]=res.hunks.map(()=>'pending');
      const preview=composeInlineDiffReview(target.baseContent,res.hunks,initialDecisions);
      if(preview.error){
        inlineError.set(preview.error);
        return;
      }
      const nextSession:InlineReviewSession={
        id:++reviewSessionSeq,
        baseContent:target.baseContent,
        filePath:target.filePath,
        summary:res.summary?.trim() || 'AI 就地改写',
        instruction:text,
        startLine:target.startLine,
        endLine:target.endLine,
        hunks:res.hunks
      };
      batch(()=>{
        reviewSession.set(nextSession);
        decisions.set(initialDecisions);
        promptOpen.set(false);
        promptTarget.set(null);
        overlayAnchor.set(null);
        inlineError.set('');
      });
      const firstBlock=preview.blocks[0];
      if(firstBlock){
        queueMicrotask(()=>{if(!disposed)editorRef?.scrollToLine(firstBlock.line);});
      }
    }catch(err){
      if(disposed || seq!==requestSeq)return;
      inlineError.set(errorMessage(err,'AI 改写失败'));
    }finally{
      if(!disposed && seq===requestSeq)inlineLoading.set(false);
    }
  }

  async function commitReview(
    nextContent:string,
    summary:string,
    fallbackDecisions:InlineDiffDecision[],
    filePath:string|null
  ){
    if(!p.onSave || untracked(reviewSaving) || p.saving)return;
    reviewSaving.set(true);
    try{
      const ok=await p.onSave(nextContent,summary.trim() || 'AI 就地改写',filePath);
      if(disposed)return;
      if(ok){
        batch(()=>{
          reviewSession.set(null);
          decisions.set([]);
          promptOpen.set(false);
          promptTarget.set(null);
          overlayAnchor.set(null);
          inlineError.set('');
          editing.set(false);
        });
      }else{
        decisions.set(fallbackDecisions);
      }
    }catch(err){
      if(!disposed){
        decisions.set(fallbackDecisions);
        pushToast(errorMessage(err,'保存改写失败'),'danger');
      }
    }finally{
      if(!disposed)reviewSaving.set(false);
    }
  }

  function decideHunk(hunkZeroIdx:number,decision:'accepted'|'rejected'){
    const session=untracked(reviewSession);
    if(!session || untracked(reviewSaving) || p.saving)return;
    const prev=untracked(decisions);
    if(hunkZeroIdx<0 || hunkZeroIdx>=session.hunks.length)return;
    const next=prev.slice();
    next[hunkZeroIdx]=decision;
    hapticSelection();
    decisions.set(next);
    const updated=untracked(composedReview);
    if(!updated)return;
    if(updated.error){
      decisions.set(prev);
      pushToast(updated.error,'danger');
      return;
    }
    if(updated.pendingCount===0){
      if(updated.hasChanges){
        void commitReview(updated.displayText,session.summary,prev,session.filePath);
      }else{
        clearReviewState();
      }
    }
  }

  async function acceptAllReview(){
    const session=untracked(reviewSession);
    if(!session || untracked(reviewSaving) || p.saving)return;
    const prev=untracked(decisions);
    const next:InlineDiffDecision[]=prev.map(d=>d==='pending'?'accepted':d);
    hapticImpact('light');
    decisions.set(next);
    const updated=untracked(composedReview);
    if(!updated)return;
    if(updated.error){
      decisions.set(prev);
      pushToast(updated.error,'danger');
      return;
    }
    if(!updated.hasChanges){
      clearReviewState();
      return;
    }
    await commitReview(updated.displayText,session.summary,prev,session.filePath);
  }

  function discardReview(){
    if(untracked(reviewSaving) || p.saving)return;
    hapticSelection();
    cancelInFlightRequest();
    closePrompt();
    clearReviewState();
    queueMicrotask(()=>{if(!disposed)editorRef?.focus();});
  }

  function enterEdit(){
    if(!canEdit() || reviewActive() || untracked(inlineLoading))return;
    cancelInFlightRequest();
    closePrompt();
    batch(()=>{
      draft.set(p.content);
      editing.set(true);
    });
    queueMicrotask(()=>{if(!disposed)editorRef?.focus();});
  }

  function exitEdit(){
    if(p.saving || untracked(inlineLoading))return;
    cancelInFlightRequest();
    closePrompt();
    batch(()=>{
      draft.set(p.content);
      editing.set(false);
    });
  }

  async function saveChanges(){
    if(!dirty() || p.saving || !p.onSave || reviewActive() || untracked(inlineLoading))return;
    cancelInFlightRequest();
    closePrompt();
    const ok=await p.onSave(draft(),undefined,p.filePath??null);
    if(ok && !disposed){
      editing.set(false);
    }
  }

  function quoteSelection(){
    const cur=range();
    const lines=selectedLines();
    if(!cur || !lines || !p.onQuoteSelection)return;
    const excerpt=extractSelection(cur);
    if(!excerpt.length)return;
    hapticImpact('light');
    p.onQuoteSelection(lines.startLine,lines.endLine,excerpt,p.filePath??null);
  }

  effect(()=>{
    if(!editing() || reviewActive())return;
    return keymap.bind('mod+s',()=>{
      if(dirty() && !p.saving && !untracked(inlineLoading) && canEdit())void saveChanges();
    },{when:'always',overFocused:true});
  });

  effect(()=>{
    if(!canAiEdit() || (!viewFocused() && !editorFocused() && !promptOpen()))return;
    return keymap.bind('mod+k',()=>{
      if(!canAiEdit() || p.saving || untracked(reviewSaving))return;
      if(untracked(promptOpen)){
        promptInputRef?.focus();
        return;
      }
      void openInlinePrompt();
    },{when:'always',overFocused:true});
  });

  function renderInlineDiffBlock(block:EditorBlock):JSX.Element{
    const layout=untracked(blockLayoutById).get(block.id);
    if(!layout){
      return <View style={{height:block.height}}/>;
    }
    const hasRemoved=layout.previewRemovedLines.length>0 || layout.hiddenRemovedCount>0;
    const hunkZeroIdx=layout.hunkIndex-1;
    const headerHeight=hasRemoved?BLOCK_HEADER_PT-1:Math.max(0,layout.height-2);
    return <View
      testID={`inline-diff-block-${layout.hunkId}`}
      style={{
        height:layout.height,
        overflow:'hidden',
        backgroundColor:color.surfaceSubtle,
        borderTopWidth:1,
        borderBottomWidth:1,
        borderLeftWidth:3,
        borderTopColor:color.line,
        borderBottomColor:color.line,
        borderLeftColor:hasRemoved?color.dotDanger:color.dotSuccess
      }}>
      <View
        class="flex-row items-center justify-between gap-2 px-2"
        style={{
          height:headerHeight,
          minWidth:0,
          ...(hasRemoved?{borderBottomWidth:1,borderBottomColor:color.line}:{})
        }}>
        <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
          <Text class={`${typeClass.micro} font-semibold text-foreground`} style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
            {`变更 ${layout.hunkIndex}/${layout.totalHunks}`}
          </Text>
          <View class="px-2 rounded-md bg-muted/80 shrink-0">
            <Text class={`${typeClass.micro} text-muted-foreground`} style={{...codeFont,...tabular,numberOfLines:1}}>
              {formatHunkLineRange(layout.baseStartLine,layout.baseEndLine)}
            </Text>
          </View>
        </View>
        <View class="flex-row items-center gap-1 shrink-0">
          <Action size="sm" variant="tonal" compact leadingIcon="check" label="接受"
            accessibilityLabel={`接受变更 ${layout.hunkIndex}/${layout.totalHunks}`}
            disabled={!!p.saving || reviewSaving()}
            onPress={()=>decideHunk(hunkZeroIdx,'accepted')}/>
          <Action size="sm" variant="ghost" compact leadingIcon="close" label="放弃"
            accessibilityLabel={`放弃变更 ${layout.hunkIndex}/${layout.totalHunks}`}
            disabled={!!p.saving || reviewSaving()}
            onPress={()=>decideHunk(hunkZeroIdx,'rejected')}/>
        </View>
      </View>
      <If when={hasRemoved}>
        <View
          style={{
            backgroundColor:color.tintDanger,
            paddingTop:BLOCK_PREVIEW_PAD_TOP,
            paddingBottom:BLOCK_PREVIEW_PAD_BOTTOM,
            paddingHorizontal:space.sm,
            overflow:'hidden'
          }}>
          <Each of={layout.previewRemovedLines} key="index">
            {line=><View style={{height:BLOCK_LINE_PT,justifyContent:'center',minWidth:0}}>
              <Text
                style={{
                  ...codeFont,
                  fontSize:typeScale.caption.fontSize,
                  lineHeight:BLOCK_LINE_PT,
                  color:color.error,
                  numberOfLines:1,
                  textOverflow:'ellipsis'
                }}>
                {'- '+line()}
              </Text>
            </View>}
          </Each>
          <If when={layout.hiddenRemovedCount>0}>
            <View style={{height:BLOCK_LINE_PT,justifyContent:'center',minWidth:0}}>
              <Text
                class={`${typeClass.micro} text-muted-foreground`}
                style={{...tabular,lineHeight:BLOCK_LINE_PT,numberOfLines:1,textOverflow:'ellipsis'}}>
                {`... 还有 ${layout.hiddenRemovedCount} 行已删除内容`}
              </Text>
            </View>
          </If>
        </View>
      </If>
    </View>;
  }

  return <View
    testID="canvas-code-view"
    class="flex-1"
    style={{minWidth:0,minHeight:0}}
    onFocusIn={()=>viewFocused.set(true)}
    onFocusOut={()=>viewFocused.set(false)}>
    <View
      ref={node=>{toolbarRef=node;}}
      class="flex-row flex-wrap items-center justify-between gap-2 px-3 py-0.5 border-b border-border/60 bg-card/70"
      style={{minHeight:32}}>
      <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
        <If when={!!p.filePath} else={
          <Text class="text-muted-foreground" style={{...codeFont,...typeScale.caption,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
            {p.language || 'text'}
          </Text>
        }>
          <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
            <Text testID="canvas-code-file-path" class="text-foreground font-medium"
              style={{...codeFont,...typeScale.caption,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
              {p.filePath}
            </Text>
            <View class="shrink-0 px-1.5 rounded bg-secondary/75">
              <Text testID="canvas-code-language" class="text-muted-foreground" style={{...codeFont,...typeScale.micro,numberOfLines:1}}>
                {p.language || 'text'}
              </Text>
            </View>
            <If when={!!p.isStub}>
              <View class="shrink-0 flex-row items-center gap-1">
                <StatusDot tone="warning"/>
                <Text class={`${typeClass.micro} font-medium text-warning`}>占位</Text>
              </View>
            </If>
          </View>
        </If>
        <If when={!reviewActive() && dirty()}>
          <View class="flex-row items-center gap-1">
            <StatusDot tone="warning"/>
            <Text class={`${typeClass.micro} font-medium text-warning`}>未保存</Text>
          </View>
        </If>
        <If when={reviewActive() && !!composedReview()}>
          <View testID="canvas-inline-review-status" class="flex-row items-center gap-1" style={{minWidth:0,flexShrink:1}}>
            <Glyph name="skill" size={13} tone="lead" animate={false}/>
            <Text class={`${typeClass.caption} font-medium text-foreground`} style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {`AI 改写预览 · 待审阅 ${composedReview()?.pendingCount??0}/${reviewSession()?.hunks.length??0}`}
            </Text>
          </View>
        </If>
      </View>

      <View class="flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
        <If when={reviewActive()} else={
          <>
            <If when={!!p.canQuote && !!p.onQuoteSelection && !!selectedLines() && hasSelectionText()}>
              <Action size={platform.desktop?'sm':'md'} variant="tonal" compact={platform.desktop} touch={!platform.desktop} leadingIcon="quote"
                tabular
                label={'引用到对话 '+formatLineLabel(selectedLines()!.startLine,selectedLines()!.endLine)}
                onPress={quoteSelection}/>
            </If>
            <If when={canAiEdit()}>
              <Action size="sm" variant="tonal" compact leadingIcon="skill"
                tabular
                label={aiLineBadge()?'AI 改写 '+aiLineBadge():'AI 改写'}
                hint={'AI 就地改写 ('+keymap.label('mod+k')+')'}
                selected={promptOpen()}
                expanded={promptOpen()}
                disabled={!!p.saving || inlineLoading()}
                busy={inlineLoading() && !promptOpen()}
                busyLabel="AI 改写中"
                onBind={node=>{aiTriggerRef=node;}}
                onPress={()=>void openInlinePrompt()}/>
            </If>
            <If when={canEdit()}>
              <If when={editing()} else={
                <Action size="sm" variant="secondary" compact leadingIcon="edit" label="编辑"
                  disabled={!!p.saving || inlineLoading()} onPress={enterEdit}/>
              }>
                <Action size="sm" variant="ghost" compact label={dirty()?'放弃':'退出编辑'}
                  disabled={!!p.saving || inlineLoading()} onPress={exitEdit}/>
                <Action size="sm" variant="primary" compact label="保存新版"
                  hint={'保存为新版本 ('+keymap.label('mod+s')+')'}
                  disabled={!dirty() || !!p.saving || inlineLoading()}
                  busy={!!p.saving} busyLabel="正在保存"
                  onPress={()=>void saveChanges()}/>
              </If>
            </If>
          </>
        }>
          <Action size="sm" variant="ghost" compact leadingIcon="reuse" label="重试指令"
            disabled={!!p.saving || reviewSaving()}
            onBind={node=>{retryTriggerRef=node;}}
            onPress={()=>void openInlinePrompt({retry:true})}/>
          <Action size="sm" variant="ghost" compact label="全部放弃"
            disabled={!!p.saving || reviewSaving()}
            onPress={discardReview}/>
          <Action size="sm" variant="primary" compact leadingIcon="check" label="全部接受"
            disabled={!!p.saving || reviewSaving()}
            busy={!!p.saving || reviewSaving()}
            busyLabel="正在保存"
            onPress={()=>void acceptAllReview()}/>
        </If>
      </View>
    </View>

    <If when={reviewActive() && !!composedReview()}>
      <View
        testID="canvas-inline-review-bar"
        class="flex-row flex-wrap items-center justify-between gap-2 px-3 py-2"
        style={{
          backgroundColor:color.tintAccentSubtle,
          borderBottomWidth:1,
          borderBottomColor:color.tintAccentBorder
        }}>
        <Text class={`flex-1 ${typeClass.caption} text-foreground`} style={{minWidth:120,numberOfLines:2,textOverflow:'ellipsis'}}>
          {reviewSession()?.summary??''}
        </Text>
        <If when={(composedReview()?.acceptedCount??0)>0 || (composedReview()?.rejectedCount??0)>0}>
          <View class="flex-row items-center gap-2 shrink-0">
            <If when={(composedReview()?.acceptedCount??0)>0}>
              <Text class={`${typeClass.micro} text-success`} style={tabular}>
                {`已接受 ${composedReview()?.acceptedCount??0}`}
              </Text>
            </If>
            <If when={(composedReview()?.rejectedCount??0)>0}>
              <Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>
                {`已放弃 ${composedReview()?.rejectedCount??0}`}
              </Text>
            </If>
          </View>
        </If>
      </View>
    </If>

    <View class="flex-1 p-2" style={{minWidth:0,minHeight:0,paddingBottom:space.sm+(p.bottomInset??0)}}>
      <AppCodeEditor
        class="flex-1"
        style={{minWidth:0,minHeight:0}}
        accessibilityLabel={p.label}
        value={editorValue()}
        language={p.language??undefined}
        readOnly={isEditorReadOnly()}
        lineNumbers={editorLineNumbers()}
        softWrap={false}
        decorations={editorDecorations()}
        blocks={editorBlocks()}
        renderBlock={renderInlineDiffBlock}
        ref={node=>{editorRef=node;}}
        onFocus={()=>editorFocused.set(true)}
        onBlur={()=>editorFocused.set(false)}
        onChange={e=>{
          if(isEditorReadOnly())return;
          draft.set(e.value);
        }}
        onSelectionChange={e=>{
          if(reviewActive())return;
          primarySelection.set(e.selections.at(-1)??null);
        }}/>
    </View>

    <If when={promptOpen()?promptTarget():null}>
      {target=><AppOverlay
        anchor={overlayAnchor() ?? aiTriggerRef ?? retryTriggerRef ?? toolbarRef ?? undefined}
        placement="bottom"
        align="start"
        offset={space.xs}
        margin={space.md}
        width={overlayWidth()}
        onPressOutside={()=>{
          if(!inlineLoading())closePrompt();
        }}
        onCancel={()=>{
          if(!untracked(promptComposing))cancelOrClosePrompt();
        }}>
        <View
          testID="canvas-inline-edit-overlay"
          role="dialog"
          accessibilityLabel="AI 改写"
          class="gap-2"
          style={{padding:space.md}}>
          <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
            <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
              <Glyph name="skill" size={14} tone="lead" animate={false}/>
              <Text role="header" accessibilityLevel={2} class={`${typeClass.label} font-semibold text-foreground shrink-0`} style={{numberOfLines:1}}>
                AI 改写
              </Text>
              <If when={target().filePath}>
                {fp=><Text class="text-muted-foreground" style={{...codeFont,...typeScale.micro,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
                  {fp()}
                </Text>}
              </If>
              <View class="px-2 rounded-md bg-action-soft shrink-0">
                <Text class={`${typeClass.micro} font-medium text-action-soft-foreground`} style={{...codeFont,...tabular}}>
                  {formatLineLabel(target().startLine,target().endLine)}
                </Text>
              </View>
            </View>
            <IconButton size="sm" compact icon="close" label="取消改写" onPress={cancelOrClosePrompt}/>
          </View>

          <View class="flex-row flex-wrap items-center gap-1">
            <Each of={inlineEditConfig().presets} key={item=>item.label}>
              {preset=><Action size="sm" variant="chip" compact
                label={preset().label}
                disabled={inlineLoading()}
                onPress={()=>applyPreset(preset().instruction)}/>}
            </Each>
          </View>

          <AppInput
            ref={node=>{promptInputRef=node;}}
            accessibilityLabel="AI 改写指令"
            value={instruction()}
            placeholder={inlineEditConfig().placeholder}
            autoFocus
            readonly={inlineLoading()}
            submitBehavior="submit"
            onCompositionChange={e=>promptComposing.set(e.composing)}
            onChange={e=>{
              instruction.set(e.value);
              if(inlineError())inlineError.set('');
            }}
            onSubmit={()=>{
              if(!promptComposing())void submitInlineEdit();
            }}/>

          <If when={!!inlineError()}>
            <Text testID="canvas-inline-edit-error" accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>
              {inlineError()}
            </Text>
          </If>

          <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
            <View class="flex-row items-center gap-1" style={{minWidth:0,flexShrink:1}}>
              <If when={inlineLoading()} else={
                <Text class={`${typeClass.micro} text-muted-foreground`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                  Enter 提交 · Esc 取消
                </Text>
              }>
                <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-muted-foreground`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                  正在生成改写，Esc 可取消
                </Text>
              </If>
            </View>
            <View class="flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
              <Action size="sm" variant="ghost" compact
                label={inlineLoading()?'取消生成':'取消'}
                onPress={cancelOrClosePrompt}/>
              <Action size="sm" variant="primary" compact leadingIcon="skill"
                label="应用指令"
                disabled={!instruction().trim() || inlineLoading() || !!p.saving}
                busy={inlineLoading()}
                busyLabel="生成中"
                onPress={()=>void submitInlineEdit()}/>
            </View>
          </View>
        </View>
      </AppOverlay>}
    </If>
  </View>;
}
