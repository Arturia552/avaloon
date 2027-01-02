import {
  getNativeCanvasEngine,
  getNativeCanvasStageEngine,
  type NativeBridgeDispatchAction,
  type NativeBridgeDispatchPlan,
  type NativeBridgeMessageEvalInput,
  type NativeCanvasAutoPresentAction,
  type NativeCanvasAutoPresentCanvas,
  type NativeCanvasAutoPresentDecision,
  type NativeCanvasAutoPresentInput,
  type NativeCanvasDiagnostic,
  type NativeCanvasDiffHunk,
  type NativeCanvasFileDiffStatus,
  type NativeCanvasFileTreeInput,
  type NativeCanvasFileTreeNode,
  type NativeCanvasMainView,
  type NativeCanvasMultiFileDiffEntry,
  type NativeCanvasMultiFileDiffSummary,
  type NativeCanvasStageEngine,
  type NativeCanvasStageStatusInput,
  type NativeCanvasStageStatusKind,
  type NativeCanvasStageStatusModel,
  type NativeCanvasStageStatusTone,
  type NativeCanvasStageViewState,
  type NativeCanvasTheme,
  type NativeCanvasValidationResult,
  type NativeCanvasVirtualFile,
  type NativeComposedInlineDiffReview,
  type NativeInlineDiffBlockLayout,
  type NativeInlineDiffDecision,
  type NativeInlineDiffDecorationRange,
  type NativeMergedCanvasUiState,
  type NativeSanitizedSvg,
  type NativeUtf16Range,
  type NativeWrappedAppSandbox,
  type NativeWrappedHtmlSandbox,
  type NativeWrappedMermaidSandbox
} from './nativeEngines';

export type CanvasKind='markdown'|'code'|'svg'|'chart'|'mermaid'|'html'|'react'|'vue';
export const CANVAS_KINDS:readonly CanvasKind[]=['markdown','code','svg','chart','mermaid','html','react','vue'];
export type CanvasAuthorKind='coordinator'|'native'|'worker'|'user';
export type CanvasTheme=NativeCanvasTheme;
export type CanvasActionKind='pin'|'unpin'|'archive'|'restore_archive'|'restore_version'|'delete';
export type ChartType='bar'|'line'|'area'|'pie'|'sankey'|'treemap';
export type CanvasViewportMode='desktop'|'mobile';
export type CanvasMainView=NativeCanvasMainView;
export type CanvasViewSurface='stage'|'inspector'|'standalone';
export type CanvasBridgePromptMode='queue'|'interrupt';
export type CanvasBridgeToastTone='default'|'success'|'warning'|'danger';
export type CanvasBridgeAckStatus='sent'|'queued'|'saved'|'copied'|'rejected';
export type CanvasAutoPresentAction=NativeCanvasAutoPresentAction;
export type BridgeDispatchAction=NativeBridgeDispatchAction;
export type CanvasStageStatusKind=NativeCanvasStageStatusKind;
export type CanvasStageStatusTone=NativeCanvasStageStatusTone;
export type MergedCanvasUiState=NativeMergedCanvasUiState;
export type CanvasStageViewState=NativeCanvasStageViewState;
export type CanvasAutoPresentCanvas=NativeCanvasAutoPresentCanvas;
export type CanvasAutoPresentInput=NativeCanvasAutoPresentInput;
export type CanvasAutoPresentDecision=NativeCanvasAutoPresentDecision;
export type BridgeMessageEvalInput=NativeBridgeMessageEvalInput;
export type BridgeDispatchPlan=NativeBridgeDispatchPlan;
export type CanvasStageStatusInput=NativeCanvasStageStatusInput;
export type CanvasStageStatusModel=NativeCanvasStageStatusModel;
export type CanvasStageEngineHandle=NativeCanvasStageEngine;
export type CanvasVirtualFile=NativeCanvasVirtualFile;
export type CanvasFileTreeInput=NativeCanvasFileTreeInput;
export type CanvasFileTreeNode=NativeCanvasFileTreeNode;
export type CanvasFileDiffStatus=NativeCanvasFileDiffStatus;
export type CanvasMultiFileDiffEntry=NativeCanvasMultiFileDiffEntry;
export type CanvasMultiFileDiffSummary=NativeCanvasMultiFileDiffSummary;
export type CanvasDiagnostic=NativeCanvasDiagnostic;
export type CanvasValidationResult=NativeCanvasValidationResult;

export const CANVAS_MAX_CONTENT_BYTES=512*1024;
export const CANVAS_MAX_BUNDLE_BYTES=2*1024*1024;
export const CANVAS_MAX_FILES_PER_CANVAS=32;
export const CANVAS_MAX_ACTIVE_PER_SESSION=32;
export const CANVAS_MAX_VERSIONS_PER_CANVAS=32;
export const CANVAS_MAX_WRITES_PER_TURN=6;
export const CHART_DOWNSAMPLE_THRESHOLD=500;
export const CANVAS_POST_MESSAGE_MAX_BYTES=2048;
export const CANVAS_UI_STATE_MAX_BYTES=64*1024;
export const CANVAS_BRIDGE_PROMPT_MAX_BYTES=16*1024;
export const CANVAS_BRIDGE_COOLDOWN_MS=1000;
export const CANVAS_BRIDGE_GESTURE_WINDOW_MS=1500;
export const CANVAS_SANDBOX_HOST='canvas.avaloon.invalid';
export const CANVAS_SANDBOX_ORIGIN='https://canvas.avaloon.invalid/';
export const CANVAS_SANDBOX_CSP="default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' blob: https://esm.sh https://cdn.jsdelivr.net; style-src 'unsafe-inline' https://esm.sh https://cdn.jsdelivr.net; img-src data: blob: https:; font-src data: https:; connect-src https://esm.sh https://cdn.jsdelivr.net; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none';";
export const CANVAS_APP_SANDBOX_CSP=CANVAS_SANDBOX_CSP;
const MERMAID_CDN_ESM_URL='https://cdn.jsdelivr.net/npm/mermaid@11.4.1/dist/mermaid.esm.min.mjs';
export const SANDBOX_CDN_TIMEOUT_MS=12000;

export const CANVAS_ROUTES={
  list:'/canvas/list',
  get:'/canvas/get',
  save:'/canvas/save',
  patch:'/canvas/patch',
  state:'/canvas/state',
  action:'/canvas/action',
  cacheSvg:'/canvas/cache-svg',
  exportRepo:'/canvas/export-repo',
  inlineEdit:'/canvas/inline-edit',
  inlineEditCancel:'/canvas/inline-edit/cancel'
} as const;

export type CanvasFileSummary={
  path:string;
  language:string;
  bytes:number;
  contentSha256:string;
  fileVersion:number;
  isStub?:boolean;
  authorKind:CanvasAuthorKind;
  authorKey:string;
  updatedAt:number;
};

export type CanvasFileDetail=CanvasFileSummary & {
  content:string;
};

export type CanvasSummary={
  id:string;
  requirement:string;
  slug:string;
  title:string;
  kind:CanvasKind;
  language?:string|null;
  entryFile?:string|null;
  fileCount?:number;
  currentVersion:number;
  pinned:boolean;
  archived:boolean;
  createdByKind:CanvasAuthorKind;
  createdByKey:string;
  sourceMessageId?:number|null;
  createdAt:number;
  updatedAt:number;
};

export type CanvasVersionMeta={
  version:number;
  contentSha256:string;
  changeNote?:string|null;
  authorKind:CanvasAuthorKind;
  authorKey:string;
  authorAttempt?:string|null;
  createdAt:number;
};

export type CanvasDetail=CanvasSummary & {
  version:number;
  content:string;
  files?:CanvasFileDetail[];
  renderedSvg?:string|null;
  uiState?:Record<string,unknown>|null;
  versions:CanvasVersionMeta[];
};

export type CanvasBridgeContext={
  canvasId:string;
  slug:string;
  title:string;
  kind:CanvasKind;
  version:number;
  theme:CanvasTheme;
  viewMode:CanvasViewSurface;
  sessionBusy:boolean;
  sessionState:string;
  readOnly:boolean;
  lastReplyExcerpt?:string;
};

export type CanvasBridgeAck={
  ok:boolean;
  status:CanvasBridgeAckStatus;
  reason?:string;
  state?:Record<string,unknown>|null;
};

export type CanvasBridgePromptInput={
  text:string;
  mode?:CanvasBridgePromptMode;
  userActivated:boolean;
};

export type CanvasBridgeActionInput={
  action:string;
  payload?:unknown;
  mode?:CanvasBridgePromptMode;
  userActivated:boolean;
};

export type CanvasBridgeStateSetInput={
  state:Record<string,unknown>|null;
  replace?:boolean;
};

export type CanvasStateRequest={
  root:string;
  requirement:string;
  canvasId:string;
  state?:Record<string,unknown>|null;
  replace?:boolean;
};

export type CanvasStateResponse={
  ok:true;
  canvasId:string;
  uiState:Record<string,unknown>|null;
};

export type CanvasListRequest={
  root:string;
  requirement:string;
  includeArchived?:boolean;
};

export type CanvasListResponse={
  canvases:CanvasSummary[];
};

export type CanvasGetRequest={
  root:string;
  requirement:string;
  canvasId:string;
  version?:number;
  theme?:CanvasTheme;
};

export type CanvasSaveRequest={
  root:string;
  requirement:string;
  slug:string;
  title:string;
  kind:CanvasKind;
  language?:string|null;
  entryFile?:string|null;
  content?:string;
  files?:CanvasVirtualFile[];
  filePath?:string|null;
  expectedFileVersion?:number;
  deleteFile?:boolean;
  changeNote?:string|null;
  expectedVersion?:number;
  sourceMessageId?:number|null;
};

export type InlineDiffDecision=NativeInlineDiffDecision;
export type CanvasDiffHunk=NativeCanvasDiffHunk;
export type InlineDiffBlockPlacement='above';
export type InlineDiffDecorationKind='added'|'deleted_marker';

export type InlineDiffBlockLayout=Omit<NativeInlineDiffBlockLayout,'placement'> & {
  placement:InlineDiffBlockPlacement;
};

export type InlineDiffDecorationRange=Omit<NativeInlineDiffDecorationRange,'kind'> & {
  kind:InlineDiffDecorationKind;
};

export type ComposedInlineDiffReview=Omit<NativeComposedInlineDiffReview,'blocks'|'decorations'> & {
  blocks:InlineDiffBlockLayout[];
  decorations:InlineDiffDecorationRange[];
  error?:string;
};

export type CanvasPatchEdit={
  oldText?:string|null;
  startLine?:number|null;
  endLine?:number|null;
  newText:string;
  replaceAll?:boolean|null;
};

export type CanvasPatchRequest={
  root:string;
  requirement:string;
  canvasId?:string;
  slug?:string;
  expectedVersion?:number;
  filePath?:string|null;
  expectedFileVersion?:number;
  edits:CanvasPatchEdit[];
  title?:string|null;
  language?:string|null;
  changeNote?:string|null;
  sourceMessageId?:number|null;
};

export type CanvasPatchResponse=CanvasDetail & {
  baseVersion:number;
  totalLines:number;
  appliedEdits:number;
  replacementCount:number;
  changed:boolean;
  hunks:CanvasDiffHunk[];
};

export type CanvasInlineEditRequest={
  root:string;
  requirement:string;
  canvasId:string;
  filePath?:string|null;
  startLine:number;
  endLine:number;
  instruction:string;
  version?:number;
  content?:string;
  requestId?:string;
};

export type CanvasInlineEditResponse={
  canvasId:string;
  baseVersion:number;
  summary:string;
  proposedContent:string;
  edits:CanvasPatchEdit[];
  hunks:CanvasDiffHunk[];
  unchanged:boolean;
};

export type CanvasInlineEditCancelRequest={
  root:string;
  requirement:string;
  canvasId?:string;
  requestId?:string;
};

export type CanvasInlineEditCancelResponse={
  cancelled:boolean;
};

export type CanvasActionRequest={
  root:string;
  requirement:string;
  canvasId:string;
  action:CanvasActionKind;
  version?:number;
};

export type CanvasActionResponse={
  ok:true;
  canvas?:CanvasSummary|null;
};

export type CanvasCacheSvgRequest={
  root:string;
  requirement:string;
  canvasId:string;
  version:number;
  theme:CanvasTheme;
  svg:string;
};

export type CanvasCacheSvgResponse={
  ok:true;
  svg:string;
};

export type CanvasExportRepoRequest={
  root:string;
  requirement:string;
  canvasId:string;
  version?:number;
  filePath?:string|null;
  exportAll?:boolean;
  relativePath:string;
  overwrite?:boolean;
};

export type CanvasExportRepoResponse={
  ok:true;
  canvasId:string;
  version:number;
  relativePath:string;
  path:string;
  bytes:number;
  fileCount?:number;
  exportedFiles?:string[];
};

export type SanitizedSvg=NativeSanitizedSvg;
export type WrappedHtmlSandbox=NativeWrappedHtmlSandbox;
export type WrappedMermaidSandbox=NativeWrappedMermaidSandbox;
export type WrappedAppSandbox=NativeWrappedAppSandbox;
export type Utf16Range=NativeUtf16Range;

export type NormalizedSankeyLink={
  source:number;
  target:number;
  value:number;
};

export type NormalizedChartSpec={
  chartType:ChartType;
  title?:string;
  subtitle?:string;
  xField?:string;
  yField?:string;
  seriesField?:string;
  valueField?:string;
  labelField?:string;
  idField?:string;
  parentField?:string;
  xScaleType:'linear'|'band'|'point'|'none';
  xDomain?:[number,number];
  yDomain?:[number,number];
  xCategories:string[];
  seriesNames:string[];
  data:Record<string,unknown>[];
  links:NormalizedSankeyLink[];
  options:Record<string,unknown>;
  downsampled:boolean;
  originalPointCount:number;
  renderedPointCount:number;
  droppedRows:number;
  warnings:string[];
};

export type PreparedChartSpec={
  ok:boolean;
  error?:string;
  spec?:NormalizedChartSpec;
};

export type SandboxPostMessage=
  | {type:'ready'}
  | {type:'resize';height:number}
  | {type:'runtime_error';message:string;line?:number;col?:number}
  | {type:'link_click';href:string}
  | {type:'mermaid_svg';svg:string}
  | {type:'avaloon_prompt';requestId:string;text:string;mode?:CanvasBridgePromptMode;userActivated:boolean}
  | {type:'avaloon_fill_draft';text:string}
  | {type:'avaloon_action';requestId:string;action:string;payload?:unknown;mode?:CanvasBridgePromptMode;userActivated:boolean}
  | {type:'avaloon_toast';message:string;tone?:CanvasBridgeToastTone}
  | {type:'avaloon_copy';requestId:string;text:string}
  | {type:'avaloon_state_set';requestId:string;state:Record<string,unknown>|null;replace?:boolean};

export type SandboxHostMessage=
  | {type:'avaloon_theme';theme:CanvasTheme}
  | {type:'avaloon_context';context:CanvasBridgeContext}
  | {type:'avaloon_state_sync';state:Record<string,unknown>|null}
  | ({type:'avaloon_bridge_ack';requestId:string} & CanvasBridgeAck);

export type SandboxCanvasProps={
  kind:'html'|'mermaid'|'react'|'vue';
  canvasId:string;
  slug:string;
  title:string;
  version:number;
  content:string;
  entryFile?:string|null;
  files?:CanvasVirtualFile[]|null;
  pendingPaths?:string[]|null;
  renderedSvg?:string|null;
  uiState?:Record<string,unknown>|null;
  theme:CanvasTheme;
  viewport?:CanvasViewportMode;
  viewSurface?:CanvasViewSurface;
  bridgeContext?:CanvasBridgeContext|null;
  stageEngine?:CanvasStageEngineHandle|null;
  reloadKey?:number;
  onRuntimeError?:(message:string,line?:number,col?:number)=>void;
  onLinkClick?:(href:string)=>void;
  onMermaidSvg?:(svg:string)=>void;
  onSwitchToSource?:()=>void;
  onBridgePrompt?:(input:CanvasBridgePromptInput)=>Promise<CanvasBridgeAck>|CanvasBridgeAck;
  onBridgeFillDraft?:(text:string)=>void;
  onBridgeAction?:(input:CanvasBridgeActionInput)=>Promise<CanvasBridgeAck>|CanvasBridgeAck;
  onBridgeToast?:(message:string,tone?:CanvasBridgeToastTone)=>void;
  onBridgeCopy?:(text:string)=>Promise<CanvasBridgeAck>|CanvasBridgeAck;
  onBridgeStateSet?:(input:CanvasBridgeStateSetInput)=>Promise<CanvasBridgeAck>|CanvasBridgeAck;
};

export function isCanvasKind(value:unknown):value is CanvasKind{
  return typeof value==='string' && (CANVAS_KINDS as readonly string[]).includes(value);
}

export function isWebSandboxKind(kind:CanvasKind):kind is 'html'|'mermaid'|'react'|'vue'{
  return kind==='html' || kind==='mermaid' || kind==='react' || kind==='vue';
}

export function supportsViewportSwitch(kind:CanvasKind):kind is 'html'|'react'|'vue'{
  return kind==='html' || kind==='react' || kind==='vue';
}

export function supportsMultiFileCanvas(kind:CanvasKind):kind is 'html'|'react'|'vue'{
  return kind==='html' || kind==='react' || kind==='vue';
}

export function canvasKindLabel(kind:CanvasKind):string{
  switch(kind){
    case 'markdown':return '文档';
    case 'code':return '代码';
    case 'svg':return 'SVG';
    case 'chart':return '图表';
    case 'mermaid':return 'Mermaid';
    case 'html':return 'HTML';
    case 'react':return 'React';
    case 'vue':return 'Vue';
  }
}

const utf8ByteEncoder=typeof TextEncoder==='function'?new TextEncoder():null;

function utf8ByteLength(value:string):number{
  if(utf8ByteEncoder)return utf8ByteEncoder.encode(value).length;
  let bytes=0;
  for(let i=0;i<value.length;i++){
    const code=value.charCodeAt(i);
    if(code<0x80)bytes+=1;
    else if(code<0x800)bytes+=2;
    else if(code>=0xd800 && code<=0xdbff && i+1<value.length){
      const next=value.charCodeAt(i+1);
      if(next>=0xdc00 && next<=0xdfff){i++;bytes+=4;}
      else bytes+=3;
    }else bytes+=3;
  }
  return bytes;
}

function isPlainJsonObject(value:unknown):value is Record<string,unknown>{
  return !!value && typeof value==='object' && !Array.isArray(value);
}

function parseBridgeRequestId(value:unknown):string|null{
  if(typeof value!=='string')return null;
  const trimmed=value.trim();
  if(!trimmed || trimmed.length>128)return null;
  return trimmed;
}

function parseBridgePromptMode(value:unknown):CanvasBridgePromptMode|undefined|null{
  if(value===undefined)return undefined;
  if(value==='queue' || value==='interrupt')return value;
  return null;
}

function parseBridgeToastTone(value:unknown):CanvasBridgeToastTone|undefined|null{
  if(value===undefined)return undefined;
  if(value==='default' || value==='success' || value==='warning' || value==='danger')return value;
  return null;
}

export function parseSandboxPostMessage(raw:string):SandboxPostMessage|null{
  if(!raw || typeof raw!=='string')return null;
  const native=getNativeCanvasEngine();
  if(native && typeof native.parseSandboxPostMessage==='function'){
    const parsed=native.parseSandboxPostMessage(raw);
    return parsed && typeof parsed==='object'?(parsed as SandboxPostMessage):null;
  }
  return parseSandboxPostMessageFallback(raw);
}

function parseSandboxPostMessageFallback(raw:string):SandboxPostMessage|null{
  if(!raw || typeof raw!=='string')return null;
  let parsed:unknown;
  try{parsed=JSON.parse(raw);}catch{return null;}
  if(!parsed || typeof parsed!=='object' || Array.isArray(parsed))return null;
  const obj=parsed as Record<string,unknown>;
  switch(obj.type){
    case 'ready':
      return {type:'ready'};
    case 'resize':{
      const h=obj.height;
      if(typeof h!=='number' || !Number.isFinite(h) || h<=0 || h>100_000)return null;
      return {type:'resize',height:Math.round(h)};
    }
    case 'runtime_error':{
      if(typeof obj.message!=='string' || !obj.message.trim())return null;
      const msg=obj.message.slice(0,CANVAS_POST_MESSAGE_MAX_BYTES);
      const line=typeof obj.line==='number' && Number.isFinite(obj.line) && obj.line>0?Math.trunc(obj.line):undefined;
      const col=typeof obj.col==='number' && Number.isFinite(obj.col) && obj.col>0?Math.trunc(obj.col):undefined;
      return {type:'runtime_error',message:msg,...(line!==undefined?{line}:{}),...(col!==undefined?{col}:{})};
    }
    case 'link_click':{
      if(typeof obj.href!=='string' || !obj.href.trim())return null;
      return {type:'link_click',href:obj.href.trim().slice(0,CANVAS_POST_MESSAGE_MAX_BYTES)};
    }
    case 'mermaid_svg':{
      if(typeof obj.svg!=='string' || !obj.svg.trim() || obj.svg.length>CANVAS_MAX_CONTENT_BYTES)return null;
      return {type:'mermaid_svg',svg:obj.svg};
    }
    case 'avaloon_prompt':{
      const requestId=parseBridgeRequestId(obj.requestId);
      if(!requestId || typeof obj.text!=='string' || !obj.text.trim())return null;
      if(utf8ByteLength(obj.text)>CANVAS_BRIDGE_PROMPT_MAX_BYTES)return null;
      const mode=parseBridgePromptMode(obj.mode);
      if(mode===null || typeof obj.userActivated!=='boolean')return null;
      return {
        type:'avaloon_prompt',
        requestId,
        text:obj.text,
        ...(mode!==undefined?{mode}:{}),
        userActivated:obj.userActivated
      };
    }
    case 'avaloon_fill_draft':{
      if(typeof obj.text!=='string' || !obj.text.trim())return null;
      if(utf8ByteLength(obj.text)>CANVAS_BRIDGE_PROMPT_MAX_BYTES)return null;
      return {type:'avaloon_fill_draft',text:obj.text};
    }
    case 'avaloon_action':{
      const requestId=parseBridgeRequestId(obj.requestId);
      if(!requestId || typeof obj.action!=='string' || !obj.action.trim())return null;
      const action=obj.action.trim();
      const mode=parseBridgePromptMode(obj.mode);
      if(mode===null || typeof obj.userActivated!=='boolean')return null;
      const hasPayload=Object.prototype.hasOwnProperty.call(obj,'payload') && obj.payload!==undefined;
      let totalBytes=utf8ByteLength(action);
      if(hasPayload){
        let serialized:string;
        try{serialized=JSON.stringify(obj.payload);}catch{return null;}
        if(typeof serialized!=='string')return null;
        totalBytes+=utf8ByteLength(serialized);
      }
      if(totalBytes>CANVAS_BRIDGE_PROMPT_MAX_BYTES)return null;
      return {
        type:'avaloon_action',
        requestId,
        action,
        ...(hasPayload?{payload:obj.payload}:{}),
        ...(mode!==undefined?{mode}:{}),
        userActivated:obj.userActivated
      };
    }
    case 'avaloon_toast':{
      if(typeof obj.message!=='string' || !obj.message.trim())return null;
      const message=obj.message.trim();
      if(utf8ByteLength(message)>CANVAS_POST_MESSAGE_MAX_BYTES)return null;
      const tone=parseBridgeToastTone(obj.tone);
      if(tone===null)return null;
      return {type:'avaloon_toast',message,...(tone!==undefined?{tone}:{})};
    }
    case 'avaloon_copy':{
      const requestId=parseBridgeRequestId(obj.requestId);
      if(!requestId || typeof obj.text!=='string' || !obj.text.length)return null;
      if(utf8ByteLength(obj.text)>CANVAS_BRIDGE_PROMPT_MAX_BYTES)return null;
      return {type:'avaloon_copy',requestId,text:obj.text};
    }
    case 'avaloon_state_set':{
      const requestId=parseBridgeRequestId(obj.requestId);
      if(!requestId)return null;
      if(obj.replace!==undefined && typeof obj.replace!=='boolean')return null;
      if(obj.state!==null && !isPlainJsonObject(obj.state))return null;
      if(obj.state!==null){
        let serialized:string;
        try{serialized=JSON.stringify(obj.state);}catch{return null;}
        if(typeof serialized!=='string' || utf8ByteLength(serialized)>CANVAS_UI_STATE_MAX_BYTES)return null;
      }
      return {
        type:'avaloon_state_set',
        requestId,
        state:obj.state===null?null:obj.state,
        ...(obj.replace!==undefined?{replace:obj.replace}:{})
      };
    }
    default:
      return null;
  }
}

const MAX_WARNINGS=32;
const MAX_MATCHES=2000;

function pushWarn(warnings:string[],msg:string){
  if(warnings.length<MAX_WARNINGS && !warnings.includes(msg))warnings.push(msg);
}

function decodeEntities(raw:string):string{
  if(!raw.includes('&'))return raw;
  return raw.replace(/&#x([0-9a-fA-F]{1,8});?|&#([0-9]{1,8});?|&(amp|lt|gt|quot|apos|colon|tab|newline);/gi,(m:string,hex?:string,dec?:string,named?:string)=>{
    if(hex){
      const cp=parseInt(hex,16);
      return Number.isFinite(cp) && cp>=0 && cp<=0x10ffff?String.fromCodePoint(cp):m;
    }
    if(dec){
      const cp=parseInt(dec,10);
      return Number.isFinite(cp) && cp>=0 && cp<=0x10ffff?String.fromCodePoint(cp):m;
    }
    switch(String(named).toLowerCase()){
      case 'amp':return '&';
      case 'lt':return '<';
      case 'gt':return '>';
      case 'quot':return '"';
      case 'apos':return "'";
      case 'colon':return ':';
      case 'tab':return '\t';
      case 'newline':return '\n';
      default:return m;
    }
  });
}

function schemeProbe(value:string):string{
  return decodeEntities(value).replace(/[\u0000-\u0020\s]+/g,'').toLowerCase();
}

function safeFragmentHref(value:string):boolean{
  const trimmed=decodeEntities(value).trim();
  return trimmed.startsWith('#') && trimmed.length>1 && !trimmed.includes(':') && !trimmed.includes('//') && !trimmed.includes('\\');
}

function safeRasterDataUrl(value:string):boolean{
  const p=schemeProbe(value);
  return p.startsWith('data:image/png;base64,')
    || p.startsWith('data:image/jpeg;base64,')
    || p.startsWith('data:image/jpg;base64,')
    || p.startsWith('data:image/gif;base64,')
    || p.startsWith('data:image/webp;base64,');
}

function escapeXmlAttr(raw:string):string{
  return raw.replace(/&/g,'&amp;').replace(/"/g,'&quot;').replace(/</g,'&lt;').replace(/>/g,'&gt;');
}

function sanitizeSvgCssFallback(css:string,warnings:string[]):string{
  const noComments=css.replace(/\/\*[\s\S]*?\*\//g,'');
  const urlClean=noComments.replace(/url\(([^)]*)\)/gi,(m:string,inner:string)=>{
    const cleaned=String(inner).trim().replace(/^['"]|['"]$/g,'');
    if(safeFragmentHref(cleaned))return m;
    pushWarn(warnings,'已移除 SVG 样式中的外部或非局部 url() 引用');
    return 'none';
  });
  const kept:string[]=[];
  for(const part of urlClean.split(';')){
    const probe=schemeProbe(part);
    if(probe.includes('@import') || probe.includes('expression(') || probe.includes('javascript:')
      || probe.includes('vbscript:') || probe.includes('behavior:') || probe.includes('-moz-binding')){
      pushWarn(warnings,'已移除 SVG 样式中的不安全规则');
      continue;
    }
    kept.push(part);
  }
  return kept.join(';').replace(/<\//g,'<\\/');
}

const SVG_BLOCKED_TAGS=new Set([
  'script','foreignobject','iframe','object','embed','applet','audio','video','canvas',
  'form','input','button','textarea','select','link','meta','base','animate',
  'animatemotion','animatetransform','set','handler','listener','feimage'
]);

const SVG_ALLOWED_TAGS=new Set([
  'svg','g','defs','symbol','switch','a','title','desc','path','rect','circle','ellipse',
  'line','polyline','polygon','marker','clippath','mask','pattern','lineargradient',
  'radialgradient','stop','use','text','tspan','textpath','image','filter',
  'fegaussianblur','feoffset','feblend','fecolormatrix','fecomponenttransfer','fefuncr',
  'fefuncg','fefuncb','fefunca','fecomposite','fedropshadow','feflood','femerge',
  'femergenode','femorphology','fespecularlighting','fediffuselighting','fepointlight',
  'fedistantlight','fespotlight','feturbulence','fedisplacementmap','feconvolvematrix'
]);

const SVG_ALLOWED_ATTRS=new Set([
  'id','class','role','tabindex','lang','xml:space','xmlns','xmlns:xlink','viewbox',
  'preserveaspectratio','width','height','x','y','x1','y1','x2','y2','cx','cy','r','rx','ry',
  'fx','fy','fr','d','points','pathlength','transform','transform-origin','fill','fill-opacity',
  'fill-rule','stroke','stroke-opacity','stroke-width','stroke-linecap','stroke-linejoin',
  'stroke-miterlimit','stroke-dasharray','stroke-dashoffset','opacity','color','display',
  'visibility','overflow','paint-order','vector-effect','shape-rendering','text-rendering',
  'image-rendering','color-interpolation','color-interpolation-filters','font-family',
  'font-size','font-weight','font-style','font-variant','text-anchor','text-decoration',
  'dominant-baseline','alignment-baseline','baseline-shift','letter-spacing','word-spacing',
  'dx','dy','rotate','textlength','lengthadjust','startoffset','method','spacing','offset',
  'stop-color','stop-opacity','gradientunits','gradienttransform','spreadmethod','patternunits',
  'patterncontentunits','patterntransform','clip-path','clip-rule','clippathunits','mask',
  'maskunits','maskcontentunits','marker','marker-start','marker-mid','marker-end',
  'markerwidth','markerheight','markerunits','refx','refy','orient','filter','filterunits',
  'primitiveunits','stddeviation','in','in2','result','mode','type','values','operator',
  'k1','k2','k3','k4','radius','scale','edgemode','flood-color','flood-opacity',
  'lighting-color','style','href','xlink:href','version','focusable'
]);

function sanitizeSvgFallback(raw:string):SanitizedSvg{
  const warnings:string[]=[];
  let out='';
  const skipStack:string[]=[];
  let inStyle=false;
  let styleBuf='';
  let i=0;
  const n=raw.length;

  while(i<n){
    if(raw[i]!=='<'){
      const next=raw.indexOf('<',i);
      const end=next===-1?n:next;
      const text=raw.slice(i,end);
      if(inStyle)styleBuf+=text;
      else if(!skipStack.length)out+=text.replace(/>/g,'&gt;');
      i=end;
      continue;
    }
    if(raw.startsWith('<!--',i)){
      const end=raw.indexOf('-->',i+4);
      i=end===-1?n:end+3;
      continue;
    }
    if(raw.startsWith('<![CDATA[',i)){
      const end=raw.indexOf(']]>',i+9);
      const cdata=raw.slice(i+9,end===-1?n:end);
      if(inStyle)styleBuf+=cdata;
      else if(!skipStack.length)out+=cdata.replace(/</g,'&lt;').replace(/>/g,'&gt;');
      i=end===-1?n:end+3;
      continue;
    }
    if(raw.startsWith('<?',i)){
      const end=raw.indexOf('?>',i+2);
      i=end===-1?n:end+2;
      continue;
    }
    if(raw.startsWith('<!',i)){
      pushWarn(warnings,'已移除 SVG DOCTYPE/实体声明');
      let j=i+2,depth=0,q='';
      while(j<n){
        const ch=raw[j];
        if(q){if(ch===q)q='';}
        else if(ch==='"' || ch==="'")q=ch;
        else if(ch==='[')depth++;
        else if(ch===']' && depth>0)depth--;
        else if(ch==='>' && depth===0){j++;break;}
        j++;
      }
      i=j;
      continue;
    }
    const tag=parseTag(raw,i);
    if(!tag){
      if(!skipStack.length && !inStyle)out+='&lt;';
      i++;
      continue;
    }
    const lower=tag.name.toLowerCase();
    i=tag.end;
    if(inStyle){
      if(tag.closing && lower==='style'){
        const cleaned=sanitizeSvgCssFallback(styleBuf,warnings);
        styleBuf='';
        inStyle=false;
        if(cleaned.trim())out+=`<style>${cleaned}</style>`;
      }
      continue;
    }
    if(skipStack.length){
      if(tag.closing){
        const idx=skipStack.lastIndexOf(lower);
        if(idx>=0)skipStack.length=idx;
      }else if(!tag.selfClosing && skipStack[skipStack.length-1]===lower){
        skipStack.push(lower);
      }
      continue;
    }
    if(SVG_BLOCKED_TAGS.has(lower)){
      pushWarn(warnings,`已移除不安全的 SVG 标签 <${lower}>`);
      if(!tag.closing && !tag.selfClosing)skipStack.push(lower);
      continue;
    }
    if(lower==='style'){
      if(!tag.closing && !tag.selfClosing){inStyle=true;styleBuf='';}
      continue;
    }
    if(!SVG_ALLOWED_TAGS.has(lower)){
      pushWarn(warnings,`已过滤不支持的 SVG 标签 <${lower}>`);
      continue;
    }
    if(tag.closing){
      out+=`</${tag.name}>`;
      continue;
    }
    let attrsOut='';
    let hasXmlns=false;
    for(const [attrName,attrVal] of tag.attrs){
      const al=attrName.toLowerCase();
      if(al.startsWith('on') && al.length>2){
        pushWarn(warnings,'已移除 SVG 事件处理器属性');
        continue;
      }
      if(al==='srcdoc' || al==='formaction' || al==='ping' || al==='dynsrc' || al==='lowsrc'){
        pushWarn(warnings,`已移除不安全的 SVG 属性 ${al}`);
        continue;
      }
      if(!SVG_ALLOWED_ATTRS.has(al) && !al.startsWith('aria-') && !al.startsWith('data-'))continue;
      const val=attrVal??'';
      if(al==='xmlns'){
        if(val.trim()==='http://www.w3.org/2000/svg'){
          hasXmlns=true;
          attrsOut+=` ${attrName}="http://www.w3.org/2000/svg"`;
        }else pushWarn(warnings,'已移除非标准 SVG xmlns 属性');
        continue;
      }
      if(al==='xmlns:xlink'){
        if(val.trim()==='http://www.w3.org/1999/xlink'){
          attrsOut+=` ${attrName}="http://www.w3.org/1999/xlink"`;
        }else pushWarn(warnings,'已移除非标准 SVG xmlns:xlink 属性');
        continue;
      }
      if(al==='href' || al==='xlink:href'){
        const ok=lower==='image'
          ? safeRasterDataUrl(val)
          : ['use','textpath','lineargradient','radialgradient','pattern','filter','a'].includes(lower) && safeFragmentHref(val);
        if(ok)attrsOut+=` ${attrName}="${escapeXmlAttr(decodeEntities(val).trim())}"`;
        else pushWarn(warnings,'已移除不安全的 SVG 外部或脚本引用');
        continue;
      }
      if(al==='style'){
        const cleaned=sanitizeSvgCssFallback(decodeEntities(val),warnings).trim();
        if(cleaned)attrsOut+=` ${attrName}="${escapeXmlAttr(cleaned)}"`;
        continue;
      }
      const probe=schemeProbe(val);
      if(probe.includes('javascript:') || probe.includes('vbscript:') || probe.includes('expression(')){
        pushWarn(warnings,'已移除 SVG 属性中的脚本表达式');
        continue;
      }
      const finalVal=probe.includes('url(')
        ? sanitizeSvgCssFallback(decodeEntities(val),warnings)
        : decodeEntities(val);
      attrsOut+=` ${attrName}="${escapeXmlAttr(finalVal)}"`;
    }
    if(lower==='svg' && !hasXmlns)attrsOut+=' xmlns="http://www.w3.org/2000/svg"';
    out+=`<${tag.name}${attrsOut}${tag.selfClosing?'/>':'>'}`;
  }
  return {svg:out.trim(),warnings};
}

type ParsedTag={name:string;closing:boolean;selfClosing:boolean;attrs:[string,string|undefined][];end:number};

function parseTag(raw:string,start:number):ParsedTag|null{
  if(raw[start]!=='<')return null;
  let i=start+1;
  const closing=raw[i]==='/';
  if(closing)i++;
  const nameStart=i;
  while(i<raw.length && /[A-Za-z0-9_.:-]/.test(raw[i]))i++;
  if(i===nameStart)return null;
  const name=raw.slice(nameStart,i);
  const attrs:[string,string|undefined][]=[];
  let selfClosing=false;
  while(i<raw.length){
    while(i<raw.length && /\s/.test(raw[i]))i++;
    if(i>=raw.length)break;
    if(raw[i]==='>')return {name,closing,selfClosing,attrs,end:i+1};
    if(raw[i]==='/' && raw[i+1]==='>'){selfClosing=true;return {name,closing,selfClosing,attrs,end:i+2};}
    const aStart=i;
    while(i<raw.length && !/[\s=>/]/.test(raw[i]))i++;
    if(i===aStart){i++;continue;}
    const attrName=raw.slice(aStart,i);
    while(i<raw.length && /\s/.test(raw[i]))i++;
    let attrVal:string|undefined;
    if(raw[i]==='='){
      i++;
      while(i<raw.length && /\s/.test(raw[i]))i++;
      if(raw[i]==='"' || raw[i]==="'"){
        const q=raw[i++];
        const vStart=i;
        while(i<raw.length && raw[i]!==q)i++;
        attrVal=raw.slice(vStart,i);
        if(i<raw.length)i++;
      }else{
        const vStart=i;
        while(i<raw.length && !/[\s>]/.test(raw[i]) && !(raw[i]==='/' && raw[i+1]==='>'))i++;
        attrVal=raw.slice(vStart,i);
      }
    }
    attrs.push([attrName,attrVal]);
  }
  return null;
}

function jsonForScriptTag(value:unknown):string{
  return JSON.stringify(value)
    .replace(/</g,'\\u003c')
    .replace(/>/g,'\\u003e')
    .replace(/&/g,'\\u0026')
    .replace(/\u2028/g,'\\u2028')
    .replace(/\u2029/g,'\\u2029');
}

const SANDBOX_STORAGE_ISOLATION_SCRIPT=`<script>(function(){`
  +`function makeMemStorage(){var m=new Map();var api={`
  +`get length(){return m.size;},`
  +`key:function(i){var n=Number(i);if(!isFinite(n)||n<0)return null;n=Math.trunc(n);var k=Array.from(m.keys());return n<k.length?k[n]:null;},`
  +`getItem:function(k){var s=String(k);return m.has(s)?m.get(s):null;},`
  +`setItem:function(k,v){m.set(String(k),String(v));},`
  +`removeItem:function(k){m.delete(String(k));},`
  +`clear:function(){m.clear();}`
  +`};`
  +`if(typeof Proxy!=='function')return api;`
  +`return new Proxy(api,{`
  +`get:function(t,p,r){if(typeof p==='symbol'||p in t)return Reflect.get(t,p,r);var s=String(p);return m.has(s)?m.get(s):undefined;},`
  +`set:function(t,p,v){if(typeof p==='symbol'||p in t)return false;m.set(String(p),String(v));return true;},`
  +`deleteProperty:function(t,p){if(typeof p==='symbol'||p in t)return false;m.delete(String(p));return true;},`
  +`has:function(t,p){return (p in t)||(typeof p!=='symbol'&&m.has(String(p)));},`
  +`ownKeys:function(){return Array.from(m.keys());},`
  +`getOwnPropertyDescriptor:function(t,p){if(typeof p!=='symbol'&&m.has(String(p)))return {configurable:true,enumerable:true,writable:true,value:m.get(String(p))};return Reflect.getOwnPropertyDescriptor(t,p);}`
  +`});}`
  +`var ls=makeMemStorage(),ss=makeMemStorage();`
  +`try{Object.defineProperty(window,'localStorage',{configurable:true,enumerable:true,get:function(){return ls;}});}catch(_){}`
  +`try{Object.defineProperty(window,'sessionStorage',{configurable:true,enumerable:true,get:function(){return ss;}});}catch(_){}`
  +`try{Object.defineProperty(window,'indexedDB',{configurable:true,enumerable:true,get:function(){return undefined;}});}catch(_){}`
  +`try{Object.defineProperty(window,'caches',{configurable:true,enumerable:true,get:function(){return undefined;}});}catch(_){}`
  +`try{Object.defineProperty(document,'cookie',{configurable:true,enumerable:true,get:function(){return '';},set:function(){}});}catch(_){}`
  +`})();</script>`;

const SANDBOX_BRIDGE_ACK_TIMEOUT_MS=15000;

function htmlPreamble(theme:CanvasTheme,mobileStage:boolean):string{
  const dark=theme==='dark';
  const bg=dark?'#141514':'#f6f5f1';
  const fg=dark?'#ecebe6':'#1e201f';
  const muted=dark?'#9a9e9a':'#5a605d';
  const border=dark?'#2c302e':'#e3e2db';
  const padding=mobileStage?'':'padding:16px;';
  return `<meta charset="utf-8">`
    +`<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">`
    +`<meta http-equiv="Content-Security-Policy" content="${CANVAS_SANDBOX_CSP}">`
    +SANDBOX_STORAGE_ISOLATION_SCRIPT
    +`<style>:where(html,body){color-scheme:${theme};background:${bg};color:${fg};margin:0;${padding}font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;box-sizing:border-box;}:where(*,*::before,*::after){box-sizing:inherit;}:where(hr){border:0;border-top:1px solid ${border};}:where(small){color:${muted};}</style>`
    +`<script>(function(){var sent=0,lastErr=0,lastH=-1,resizeTimer=0;`
    +`var PROMPT_MAX=${CANVAS_BRIDGE_PROMPT_MAX_BYTES},STATE_MAX=${CANVAS_UI_STATE_MAX_BYTES},MSG_MAX=${CANVAS_POST_MESSAGE_MAX_BYTES},GESTURE_MS=${CANVAS_BRIDGE_GESTURE_WINDOW_MS},ACK_TIMEOUT_MS=${SANDBOX_BRIDGE_ACK_TIMEOUT_MS};`
    +`var INIT_KIND='html',INIT_THEME='${theme}';`
    +`var te=typeof TextEncoder==='function'?new TextEncoder():null;`
    +`function canPost(){return !!(window.nsh&&typeof window.nsh.postMessage==='function');}`
    +`function post(o){try{if(canPost())window.nsh.postMessage(JSON.stringify(o));}catch(_){}}`
    +`function trunc(s){s=String(s==null?'':s);return s.length>1800?s.slice(0,1800):s;}`
    +`function utf8Bytes(s){if(te)return te.encode(s).length;var n=0;for(var i=0;i<s.length;i++){var c=s.charCodeAt(i);if(c<128)n+=1;else if(c<2048)n+=2;else if(c>=0xd800&&c<=0xdbff&&i+1<s.length){var nx=s.charCodeAt(i+1);if(nx>=0xdc00&&nx<=0xdfff){i++;n+=4;}else n+=3;}else n+=3;}return n;}`
    +`function truncUtf8(s,maxB){s=String(s==null?'':s);if(utf8Bytes(s)<=maxB)return s;var out='',used=0;for(var i=0;i<s.length;i++){var c=s.charCodeAt(i),ch=s.charAt(i),step=1;if(c>=0xd800&&c<=0xdbff&&i+1<s.length){var nx=s.charCodeAt(i+1);if(nx>=0xdc00&&nx<=0xdfff){ch+=s.charAt(++i);step=4;}else step=3;}else if(c>=2048)step=3;else if(c>=128)step=2;if(used+step>maxB)break;out+=ch;used+=step;}return out;}`
    +`function isPlainObj(v){return !!v&&typeof v==='object'&&!Array.isArray(v)&&Object.prototype.toString.call(v)==='[object Object]';}`
    +`function cloneJson(v){if(v===null||v===undefined)return null;return JSON.parse(JSON.stringify(v));}`
    +`function emitErr(msg,line,col){var now=Date.now();if(sent>=20)return;if(sent>=5&&now-lastErr<100)return;sent++;lastErr=now;var p={type:'runtime_error',message:trunc(msg)};if(typeof line==='number'&&isFinite(line)&&line>0)p.line=Math.trunc(line);if(typeof col==='number'&&isFinite(col)&&col>0)p.col=Math.trunc(col);post(p);}`
    +`function reportHeight(){var h=Math.max(document.documentElement?document.documentElement.scrollHeight:0,document.body?document.body.scrollHeight:0);if(h>0&&h!==lastH){lastH=h;post({type:'resize',height:h});}}`
    +`function watchResize(){reportHeight();if(typeof ResizeObserver==='function'&&document.body){try{new ResizeObserver(function(){if(resizeTimer)clearTimeout(resizeTimer);resizeTimer=setTimeout(reportHeight,80);}).observe(document.body);}catch(_){}}}`
    +`window.addEventListener('error',function(e){emitErr(e&&(e.message||(e.error&&e.error.message))||'Script error',e&&e.lineno,e&&e.colno);});`
    +`window.addEventListener('unhandledrejection',function(e){var r=e&&e.reason;emitErr(r&&r.message?r.message:String(r||'Unhandled promise rejection'));});`
    +`var origErr=console&&console.error?console.error.bind(console):null;`
    +`if(console){console.error=function(){try{var parts=[];for(var i=0;i<arguments.length;i++)parts.push(typeof arguments[i]==='string'?arguments[i]:String(arguments[i]));emitErr(parts.join(' '));}catch(_){}if(origErr)origErr.apply(console,arguments);};}`
    +`document.addEventListener('click',function(e){var el=e.target;while(el&&el.tagName!=='A')el=el.parentElement;if(!el)return;var href=el.getAttribute('href');if(!href||href.charAt(0)==='#')return;e.preventDefault();post({type:'link_click',href:trunc(href)});},true);`
    +`var lastGestureAt=0;`
    +`function markGesture(e){if(e&&e.isTrusted===true)lastGestureAt=Date.now();}`
    +`var gestureEvents=['pointerdown','click','keydown','submit'];for(var gi=0;gi<gestureEvents.length;gi++){window.addEventListener(gestureEvents[gi],markGesture,true);}`
    +`function isUserActivated(){var dt=Date.now()-lastGestureAt;var recent=lastGestureAt>0&&dt>=0&&dt<=GESTURE_MS;var ua=false;try{ua=!!(navigator&&navigator.userActivation&&navigator.userActivation.isActive);}catch(_){}return recent||ua;}`
    +`var bridgeContext={canvasId:'',slug:'',title:'',kind:INIT_KIND,version:0,theme:INIT_THEME,viewMode:'inspector',sessionBusy:false,sessionState:'idle',readOnly:false};`
    +`var bridgeState=null,bridgeStateJson='null',ctxListeners=[],stateListeners=[],reqSeq=0,pending=Object.create(null);`
    +`function copyContext(){var c={canvasId:bridgeContext.canvasId,slug:bridgeContext.slug,title:bridgeContext.title,kind:bridgeContext.kind,version:bridgeContext.version,theme:bridgeContext.theme,viewMode:bridgeContext.viewMode,sessionBusy:bridgeContext.sessionBusy,sessionState:bridgeContext.sessionState,readOnly:bridgeContext.readOnly};if(typeof bridgeContext.lastReplyExcerpt==='string')c.lastReplyExcerpt=bridgeContext.lastReplyExcerpt;return c;}`
    +`function notifyContext(){var snap=ctxListeners.slice();for(var i=0;i<snap.length;i++){try{snap[i](copyContext());}catch(err){emitErr(err&&err.message?err.message:String(err));}}}`
    +`function notifyState(){var snap=stateListeners.slice();for(var i=0;i<snap.length;i++){try{snap[i](bridgeState===null?null:cloneJson(bridgeState));}catch(err){emitErr(err&&err.message?err.message:String(err));}}}`
    +`function setLocalState(next){var clean=next===null?null:cloneJson(next);var nextJson=clean===null?'null':JSON.stringify(clean);if(nextJson===bridgeStateJson)return;bridgeState=clean;bridgeStateJson=nextJson;notifyState();}`
    +`function sendWithAck(msg,extra){if(!canPost())return Promise.resolve({ok:false,status:'rejected',reason:'宿主桥接不可用'});var id='av_'+(++reqSeq)+'_'+Date.now().toString(36);msg.requestId=id;return new Promise(function(resolve){var entry={resolve:resolve,isStateSet:!!(extra&&extra.isStateSet),nextState:extra?extra.nextState:undefined,timer:0};entry.timer=setTimeout(function(){if(!pending[id])return;delete pending[id];resolve({ok:false,status:'rejected',reason:'宿主响应超时'});},ACK_TIMEOUT_MS);pending[id]=entry;post(msg);});}`
    +`function applyTheme(t){var dark=t==='dark';document.documentElement.classList.toggle('dark',dark);document.documentElement.setAttribute('data-avaloon-theme',dark?'dark':'light');document.documentElement.style.colorScheme=dark?'dark':'light';}`
    +`var avaloonApi=Object.freeze({`
    +`sendPrompt:function(text,opts){if(typeof text!=='string'||!text.trim())return Promise.resolve({ok:false,status:'rejected',reason:'提示词不能为空'});if(utf8Bytes(text)>PROMPT_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'提示词超过 16 KiB 上限'});var msg={type:'avaloon_prompt',text:text,userActivated:isUserActivated()};if(opts&&(opts.mode==='queue'||opts.mode==='interrupt'))msg.mode=opts.mode;return sendWithAck(msg);},`
    +`fillDraft:function(text){if(typeof text!=='string'||!text.trim())return {ok:false,reason:'草稿内容不能为空'};if(utf8Bytes(text)>PROMPT_MAX)return {ok:false,reason:'草稿内容超过 16 KiB 上限'};if(bridgeContext.readOnly)return {ok:false,reason:'当前会话为只读模式'};if(!canPost())return {ok:false,reason:'宿主桥接不可用'};post({type:'avaloon_fill_draft',text:text});return {ok:true};},`
    +`emitAction:function(action,payload,opts){if(typeof action!=='string'||!action.trim())return Promise.resolve({ok:false,status:'rejected',reason:'动作名称不能为空'});var act=action.trim(),actBytes=utf8Bytes(act);if(actBytes>PROMPT_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'动作载荷超过 16 KiB 上限'});var msg={type:'avaloon_action',action:act,userActivated:isUserActivated()};if(arguments.length>=2&&payload!==undefined){var pj;try{pj=JSON.stringify(payload);}catch(_){return Promise.resolve({ok:false,status:'rejected',reason:'动作载荷不可序列化'});}if(pj===undefined)return Promise.resolve({ok:false,status:'rejected',reason:'动作载荷不可序列化'});if(actBytes+utf8Bytes(pj)>PROMPT_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'动作载荷超过 16 KiB 上限'});msg.payload=JSON.parse(pj);}if(opts&&(opts.mode==='queue'||opts.mode==='interrupt'))msg.mode=opts.mode;return sendWithAck(msg);},`
    +`getContext:function(){return copyContext();},`
    +`onContextChange:function(cb){if(typeof cb!=='function')return function(){};if(ctxListeners.indexOf(cb)<0)ctxListeners.push(cb);return function(){var idx=ctxListeners.indexOf(cb);if(idx>=0)ctxListeners.splice(idx,1);};},`
    +`toast:function(message,tone){if(typeof message!=='string'||!message.trim())return;var text=truncUtf8(message.trim(),MSG_MAX);if(!text)return;var msg={type:'avaloon_toast',message:text};if(tone==='default'||tone==='success'||tone==='warning'||tone==='danger')msg.tone=tone;post(msg);},`
    +`copyText:function(text){if(typeof text!=='string'||!text.length)return Promise.resolve({ok:false,status:'rejected',reason:'复制内容不能为空'});if(utf8Bytes(text)>PROMPT_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'复制内容超过 16 KiB 上限'});return sendWithAck({type:'avaloon_copy',text:text});},`
    +`getState:function(){return bridgeState===null?null:cloneJson(bridgeState);},`
    +`setState:function(next,opts){var replace=!!(opts&&opts.replace===true);var payloadState=null,previewState=null;if(next!==null){if(!isPlainObj(next))return Promise.resolve({ok:false,status:'rejected',reason:'画布状态必须为 JSON 对象或 null'});var sj;try{sj=JSON.stringify(next);}catch(_){return Promise.resolve({ok:false,status:'rejected',reason:'画布状态不可序列化'});}if(typeof sj!=='string')return Promise.resolve({ok:false,status:'rejected',reason:'画布状态不可序列化'});if(utf8Bytes(sj)>STATE_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'画布状态超过 64 KiB 上限'});payloadState=JSON.parse(sj);if(!isPlainObj(payloadState))return Promise.resolve({ok:false,status:'rejected',reason:'画布状态必须为 JSON 对象或 null'});previewState=(replace||!isPlainObj(bridgeState))?cloneJson(payloadState):Object.assign(cloneJson(bridgeState),payloadState);if(utf8Bytes(JSON.stringify(previewState))>STATE_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'合并后画布状态超过 64 KiB 上限'});}var msg={type:'avaloon_state_set',state:payloadState};if(replace)msg.replace=true;return sendWithAck(msg,{isStateSet:true,nextState:previewState});},`
    +`onStateChange:function(cb){if(typeof cb!=='function')return function(){};if(stateListeners.indexOf(cb)<0)stateListeners.push(cb);return function(){var idx=stateListeners.indexOf(cb);if(idx>=0)stateListeners.splice(idx,1);};}`
    +`});`
    +`try{Object.defineProperty(window,'avaloon',{value:avaloonApi,writable:false,configurable:false,enumerable:true});}catch(_){try{window.avaloon=avaloonApi;}catch(_){}}`
    +`window.addEventListener('message',function(e){var d=e&&e.data;if(typeof d==='string'){try{d=JSON.parse(d);}catch(_){return;}}if(!d||typeof d!=='object')return;if(d.type==='avaloon_theme'&&(d.theme==='dark'||d.theme==='light')){applyTheme(d.theme);if(bridgeContext.theme!==d.theme){bridgeContext.theme=d.theme;notifyContext();}return;}if(d.type==='avaloon_context'&&isPlainObj(d.context)){var c=d.context;var nextCtx={canvasId:typeof c.canvasId==='string'?c.canvasId:bridgeContext.canvasId,slug:typeof c.slug==='string'?c.slug:bridgeContext.slug,title:typeof c.title==='string'?c.title:bridgeContext.title,kind:typeof c.kind==='string'?c.kind:bridgeContext.kind,version:typeof c.version==='number'&&isFinite(c.version)?c.version:bridgeContext.version,theme:(c.theme==='dark'||c.theme==='light')?c.theme:bridgeContext.theme,viewMode:(c.viewMode==='stage'||c.viewMode==='inspector'||c.viewMode==='standalone')?c.viewMode:bridgeContext.viewMode,sessionBusy:!!c.sessionBusy,sessionState:typeof c.sessionState==='string'?c.sessionState:bridgeContext.sessionState,readOnly:!!c.readOnly};if(typeof c.lastReplyExcerpt==='string')nextCtx.lastReplyExcerpt=c.lastReplyExcerpt;var changed=JSON.stringify(nextCtx)!==JSON.stringify(bridgeContext);bridgeContext=nextCtx;if(changed)notifyContext();return;}if(d.type==='avaloon_state_sync'){if(d.state===null||isPlainObj(d.state))setLocalState(d.state);return;}if(d.type==='avaloon_bridge_ack'&&typeof d.requestId==='string'){var entry=pending[d.requestId];if(!entry)return;delete pending[d.requestId];clearTimeout(entry.timer);var ack={ok:!!d.ok,status:typeof d.status==='string'?d.status:(d.ok?'sent':'rejected')};if(typeof d.reason==='string'&&d.reason)ack.reason=d.reason;var hasState=d.state===null||isPlainObj(d.state);if(hasState)ack.state=cloneJson(d.state);if(entry.isStateSet&&ack.ok){setLocalState(hasState?ack.state:entry.nextState);}entry.resolve(ack);}});`
    +`if(document.documentElement){if(INIT_THEME==='dark')document.documentElement.classList.add('dark');document.documentElement.setAttribute('data-avaloon-theme',INIT_THEME);}`
    +`function onReady(){post({type:'ready'});watchResize();}`
    +`if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',onReady);else onReady();`
    +`window.addEventListener('load',reportHeight);})();</script>`;
}

function findRawTextClose(raw:string,start:number,closeTag:string):number{
  const lower=raw.toLowerCase();
  const needle=closeTag.toLowerCase();
  let pos=start;
  while(pos<raw.length){
    const hit=lower.indexOf(needle,pos);
    if(hit===-1)return raw.length;
    const after=raw[hit+needle.length];
    if(!after || after==='>' || /\s/.test(after)){
      const gt=raw.indexOf('>',hit+needle.length);
      return gt===-1?raw.length:gt+1;
    }
    pos=hit+needle.length;
  }
  return raw.length;
}

function wrapHtmlSandboxFallback(raw:string,theme:CanvasTheme,mobileStage:boolean):WrappedHtmlSandbox{
  const warnings:string[]=[];
  let cleaned='';
  let headInsert=-1;
  let htmlInsert=-1;
  let i=0;
  const n=raw.length;

  while(i<n){
    if(raw[i]!=='<'){
      const next=raw.indexOf('<',i);
      const end=next===-1?n:next;
      cleaned+=raw.slice(i,end);
      i=end;
      continue;
    }
    if(raw.startsWith('<!--',i)){
      const end=raw.indexOf('-->',i+4);
      const stop=end===-1?n:end+3;
      cleaned+=raw.slice(i,stop);
      i=stop;
      continue;
    }
    if(raw.startsWith('<!',i) || raw.startsWith('<?',i)){
      const end=raw.indexOf('>',i+2);
      const stop=end===-1?n:end+1;
      cleaned+=raw.slice(i,stop);
      i=stop;
      continue;
    }
    const tag=parseTag(raw,i);
    if(!tag){cleaned+='<';i++;continue;}
    const lower=tag.name.toLowerCase();
    const rawSlice=raw.slice(i,tag.end);
    i=tag.end;
    if(!tag.closing && lower==='base'){
      pushWarn(warnings,'已移除 HTML 中的 <base> 标签');
      continue;
    }
    if(!tag.closing && lower==='meta'){
      const blocked=tag.attrs.some(([k,v])=>{
        if(k.toLowerCase()!=='http-equiv')return false;
        const eq=decodeEntities(v??'').trim().toLowerCase();
        return eq==='refresh' || eq==='content-security-policy' || eq==='content-security-policy-report-only' || eq==='set-cookie';
      });
      if(blocked){
        pushWarn(warnings,'已移除 HTML 中受限的 <meta http-equiv> 指令');
        continue;
      }
    }
    cleaned+=rawSlice;
    if(!tag.closing && !tag.selfClosing){
      if(lower==='head' && headInsert<0)headInsert=cleaned.length;
      else if(lower==='html' && htmlInsert<0)htmlInsert=cleaned.length;
      else if(lower==='script'){
        const end=findRawTextClose(raw,i,'</script');
        cleaned+=raw.slice(i,end);
        i=end;
      }else if(lower==='style'){
        const end=findRawTextClose(raw,i,'</style');
        cleaned+=raw.slice(i,end);
        i=end;
      }
    }
  }

  const preamble=htmlPreamble(theme,mobileStage);
  let html:string;
  if(headInsert>=0)html=cleaned.slice(0,headInsert)+preamble+cleaned.slice(headInsert);
  else if(htmlInsert>=0)html=cleaned.slice(0,htmlInsert)+`<head>${preamble}</head>`+cleaned.slice(htmlInsert);
  else{
    const darkClass=theme==='dark'?' class="dark"':'';
    html=`<!doctype html><html lang="zh-CN"${darkClass} data-avaloon-theme="${theme}"><head>${preamble}</head><body>${cleaned}</body></html>`;
  }
  return {html,warnings};
}

function wrapMermaidSandboxFallback(source:string,theme:CanvasTheme):WrappedMermaidSandbox{
  const dark=theme==='dark';
  const bg=dark?'#1f2221':'#ffffff';
  const fg=dark?'#ecebe6':'#1e201f';
  const errBg=dark?'#2d1c1b':'#fdf2f1';
  const errFg=dark?'#e28479':'#a83b32';
  const config={
    startOnLoad:false,
    securityLevel:'strict',
    theme:dark?'dark':'base',
    themeVariables:dark
      ? {primaryColor:'#1d3133',primaryTextColor:'#ecebe6',primaryBorderColor:'#72b7bb',lineColor:'#9a9e9a',secondaryColor:'#262a28',tertiaryColor:'#191b1a',background:'#1f2221',mainBkg:'#1f2221',fontFamily:'system-ui, -apple-system, Segoe UI, Roboto, sans-serif'}
      : {primaryColor:'#e3efef',primaryTextColor:'#1e201f',primaryBorderColor:'#2f6b70',lineColor:'#5a605d',secondaryColor:'#f0efe9',tertiaryColor:'#f6f5f1',background:'#ffffff',mainBkg:'#ffffff',fontFamily:'system-ui, -apple-system, Segoe UI, Roboto, sans-serif'}
  };
  const html=`<!doctype html><html lang="zh-CN"><head>`
    +`<meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">`
    +`<meta http-equiv="Content-Security-Policy" content="${CANVAS_APP_SANDBOX_CSP}">`
    +SANDBOX_STORAGE_ISOLATION_SCRIPT
    +`<style>html,body{color-scheme:${theme};background:${bg};color:${fg};margin:0;padding:16px;font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;}#diagram{display:flex;justify-content:center;align-items:flex-start;min-height:48px;overflow:auto;}#diagram svg{max-width:100%;height:auto;}#error{display:none;padding:12px;border-radius:8px;background:${errBg};color:${errFg};font-size:13px;white-space:pre-wrap;word-break:break-word;}</style>`
    +`</head><body><div id="diagram"></div><pre id="error"></pre>`
    +`<script type="module">const source=${jsonForScriptTag(source)};const config=${jsonForScriptTag(config)};const cdnUrl=${jsonForScriptTag(MERMAID_CDN_ESM_URL)};const timeoutMs=${SANDBOX_CDN_TIMEOUT_MS};`
    +`let loadTimer=0;`
    +`function clearLoadTimer(){if(loadTimer){clearTimeout(loadTimer);loadTimer=0;}}`
    +`function post(o){try{if(window.nsh&&typeof window.nsh.postMessage==='function')window.nsh.postMessage(JSON.stringify(o));}catch(_){}}`
    +`function fail(msg){clearLoadTimer();var text=String(msg||'Mermaid 渲染失败');if(text.length>1800)text=text.slice(0,1800);var el=document.getElementById('error');if(el){el.textContent=text;el.style.display='block';}post({type:'runtime_error',message:text});}`
    +`window.addEventListener('error',function(e){fail(e&&(e.message||(e.error&&e.error.message))||'Mermaid 运行错误');});`
    +`window.addEventListener('unhandledrejection',function(e){var r=e&&e.reason;fail(r&&r.message?r.message:String(r||'Mermaid 异步错误'));});`
    +`function importWithTimeout(url){return Promise.race([import(url).catch(function(err){var detail=err&&err.message?err.message:String(err||'网络不可达');throw new Error('Mermaid 运行时加载失败（需访问 cdn.jsdelivr.net，弱网或离线环境可切换源码查看）：'+detail);}),new Promise(function(_,reject){loadTimer=setTimeout(function(){reject(new Error('Mermaid 运行时加载超时（12 秒），当前可能处于弱网或离线环境，请检查 cdn.jsdelivr.net 连接后重试或切换源码查看'));},timeoutMs);})]);}`
    +`async function run(){try{const mod=await importWithTimeout(cdnUrl);clearLoadTimer();const lib=mod&&(mod.default||mod);if(!lib||typeof lib.render!=='function'){fail('Mermaid 运行时未加载');return;}lib.initialize(config);const result=await lib.render('avaloon-mermaid-diagram',source);const svg=typeof result==='string'?result:(result&&typeof result.svg==='string'?result.svg:'');if(!svg){fail('Mermaid 未生成有效 SVG');return;}const host=document.getElementById('diagram');if(host)host.innerHTML=svg;post({type:'mermaid_svg',svg:svg});post({type:'ready'});const h=Math.max(document.documentElement?document.documentElement.scrollHeight:0,document.body?document.body.scrollHeight:0);if(h>0)post({type:'resize',height:h});}catch(err){fail(err&&err.message?err.message:String(err));}}`
    +`run();</script></body></html>`;
  return {html};
}

function finiteNumber(v:unknown):number|null{
  if(typeof v==='number')return Number.isFinite(v)?v:null;
  if(typeof v==='string' && v.trim()){
    const n=Number(v.trim());
    return Number.isFinite(n)?n:null;
  }
  return null;
}

function nonEmptyLabel(v:unknown):string|null{
  if(typeof v==='string'){const t=v.trim();return t||null;}
  if(typeof v==='number' && Number.isFinite(v))return String(v);
  if(typeof v==='boolean')return String(v);
  return null;
}

function padDomain(minV:number,maxV:number,anchorZero:boolean):[number,number]{
  let lo=minV,hi=maxV;
  if(anchorZero){if(lo>0)lo=0;if(hi<0)hi=0;}
  if(Math.abs(hi-lo)<1e-12){
    const pad=lo===0?1:Math.abs(lo)*0.1;
    return [lo-pad,hi+pad];
  }
  return [lo,hi];
}

function downsampleLttb<T>(points:[number,number,T][],threshold:number):T[]{
  if(points.length<=threshold || threshold<3)return points.map(p=>p[2]);
  const out:T[]=[points[0][2]];
  const bucket=(points.length-2)/(threshold-2);
  let a=0;
  for(let i=0;i<threshold-2;i++){
    const avgStart=Math.floor((i+1)*bucket)+1;
    const avgEnd=Math.min(Math.floor((i+2)*bucket)+1,points.length);
    let avgX=0,avgY=0,cnt=0;
    for(let j=avgStart;j<avgEnd;j++){avgX+=points[j][0];avgY+=points[j][1];cnt++;}
    if(cnt>0){avgX/=cnt;avgY/=cnt;}else{avgX=points[points.length-1][0];avgY=points[points.length-1][1];}
    const rStart=Math.floor(i*bucket)+1;
    const rEnd=Math.min(Math.floor((i+1)*bucket)+1,points.length-1);
    const ax=points[a][0],ay=points[a][1];
    let bestArea=-1,bestIdx=Math.min(rStart,points.length-1);
    for(let j=rStart;j<rEnd;j++){
      const area=Math.abs((ax-avgX)*(points[j][1]-ay)-(ax-points[j][0])*(avgY-ay))*0.5;
      if(area>bestArea){bestArea=area;bestIdx=j;}
    }
    out.push(points[bestIdx][2]);
    a=bestIdx;
  }
  out.push(points[points.length-1][2]);
  return out;
}

function downsampleStride<T>(items:T[],threshold:number):T[]{
  if(items.length<=threshold || threshold<2)return items.slice();
  const out:T[]=[];
  const last=items.length-1;
  const step=last/(threshold-1);
  for(let i=0;i<threshold;i++){
    const idx=i+1===threshold?last:Math.min(Math.round(i*step),last);
    out.push(items[idx]);
  }
  return out;
}

function hasSankeyCycle(nodeCount:number,links:NormalizedSankeyLink[]):boolean{
  const indeg=new Array<number>(nodeCount).fill(0);
  const adj:number[][]=Array.from({length:nodeCount},()=>[]);
  for(const l of links){
    if(l.source===l.target)return true;
    adj[l.source].push(l.target);
    indeg[l.target]++;
  }
  const q:number[]=[];
  for(let i=0;i<nodeCount;i++)if(indeg[i]===0)q.push(i);
  let visited=0;
  for(let head=0;head<q.length;head++){
    const u=q[head];
    visited++;
    for(const v of adj[u]){
      if(--indeg[v]===0)q.push(v);
    }
  }
  return visited!==nodeCount;
}

function prepareChartSpecFallback(rawJson:string):PreparedChartSpec{
  const trimmed=rawJson.trim();
  if(!trimmed)return {ok:false,error:'图表 JSON 内容为空'};
  let parsed:unknown;
  try{parsed=JSON.parse(trimmed);}catch(e){return {ok:false,error:`图表 JSON 解析失败: ${e instanceof Error?e.message:String(e)}`};}
  if(!parsed || typeof parsed!=='object' || Array.isArray(parsed))return {ok:false,error:'图表规范顶层必须为 JSON 对象'};
  const obj=parsed as Record<string,unknown>;
  const rawType=nonEmptyLabel(obj.chartType)??nonEmptyLabel(obj.type);
  if(!rawType)return {ok:false,error:'缺少图表类型字段 chartType'};
  const chartType=rawType.toLowerCase() as ChartType;
  if(!['bar','line','area','pie','sankey','treemap'].includes(chartType))return {ok:false,error:`不支持的图表类型: ${rawType}`};
  if(!Array.isArray(obj.data))return {ok:false,error:'缺少数据数组字段 data'};

  const options=obj.options && typeof obj.options==='object' && !Array.isArray(obj.options)
    ? obj.options as Record<string,unknown>
    : {};
  const base:NormalizedChartSpec={
    chartType,
    ...(nonEmptyLabel(obj.title)?{title:nonEmptyLabel(obj.title)!}:{}),
    ...(nonEmptyLabel(obj.subtitle)?{subtitle:nonEmptyLabel(obj.subtitle)!}:{}),
    xScaleType:'none',
    xCategories:[],
    seriesNames:[],
    data:[],
    links:[],
    options,
    downsampled:false,
    originalPointCount:0,
    renderedPointCount:0,
    droppedRows:0,
    warnings:[]
  };

  if(chartType==='bar' || chartType==='line' || chartType==='area'){
    const xField=nonEmptyLabel(obj.xField)??'x';
    const yField=nonEmptyLabel(obj.yField)??nonEmptyLabel(obj.valueField)??'y';
    const seriesField=nonEmptyLabel(obj.seriesField)??undefined;
    const cleaned:{orig:number;xNum:number|null;yVal:number;series:string;row:Record<string,unknown>}[]=[];
    let allXNum=true;
    for(const item of obj.data){
      if(!item || typeof item!=='object' || Array.isArray(item)){base.droppedRows++;continue;}
      const row={...(item as Record<string,unknown>)};
      const yVal=finiteNumber(row[yField]);
      const xLabel=nonEmptyLabel(row[xField]);
      if(yVal===null || xLabel===null){base.droppedRows++;continue;}
      const xNum=finiteNumber(row[xField]);
      if(xNum===null)allXNum=false;
      row[yField]=yVal;
      if(xNum!==null && chartType!=='bar')row[xField]=xNum;
      cleaned.push({orig:cleaned.length,xNum,yVal,series:seriesField?(nonEmptyLabel(row[seriesField])??''):'',row});
    }
    if(!cleaned.length)return {ok:false,error:`图表缺少有效数据行（需包含字段 ${xField} 与数值字段 ${yField}）`};
    const useLinear=allXNum && chartType!=='bar';
    base.originalPointCount=cleaned.length;
    const groups=new Map<string,typeof cleaned>();
    for(const entry of cleaned){
      const arr=groups.get(entry.series);
      if(arr)arr.push(entry);else groups.set(entry.series,[entry]);
    }
    const kept:typeof cleaned=[];
    for(const [seriesName,pts] of groups){
      if(seriesField && seriesName)base.seriesNames.push(seriesName);
      if(pts.length>CHART_DOWNSAMPLE_THRESHOLD){
        base.downsampled=true;
        if(useLinear){
          kept.push(...downsampleLttb(pts.map((p,idx)=>[p.xNum??idx,p.yVal,p] as [number,number,typeof p]),CHART_DOWNSAMPLE_THRESHOLD));
        }else{
          kept.push(...downsampleStride(pts,CHART_DOWNSAMPLE_THRESHOLD));
        }
      }else kept.push(...pts);
    }
    kept.sort((a,b)=>a.orig-b.orig);
    let minX=Infinity,maxX=-Infinity,minY=Infinity,maxY=-Infinity;
    const seenCats=new Set<string>();
    for(const p of kept){
      minY=Math.min(minY,p.yVal);maxY=Math.max(maxY,p.yVal);
      if(useLinear && p.xNum!==null){minX=Math.min(minX,p.xNum);maxX=Math.max(maxX,p.xNum);}
      else{
        const c=nonEmptyLabel(p.row[xField]);
        if(c && !seenCats.has(c)){seenCats.add(c);base.xCategories.push(c);}
      }
    }
    base.xField=xField;base.yField=yField;
    if(seriesField)base.seriesField=seriesField;
    base.xScaleType=useLinear?'linear':(chartType==='bar'?'band':'point');
    if(useLinear)base.xDomain=padDomain(minX,maxX,false);
    base.yDomain=padDomain(minY,maxY,chartType==='bar' || chartType==='area');
    base.data=kept.map(p=>p.row);
    base.renderedPointCount=base.data.length;
    if(base.downsampled)base.warnings.push(`单序列超过 ${CHART_DOWNSAMPLE_THRESHOLD} 点，已自动降采样为 ${base.renderedPointCount} 点展示`);
    if(base.droppedRows>0)base.warnings.push(`已忽略 ${base.droppedRows} 条无效或非有限数值记录`);
    return {ok:true,spec:base};
  }

  if(chartType==='pie'){
    const labelField=nonEmptyLabel(obj.labelField)??nonEmptyLabel(obj.xField)??nonEmptyLabel(obj.seriesField)??'label';
    const valueField=nonEmptyLabel(obj.valueField)??nonEmptyLabel(obj.yField)??'value';
    for(const item of obj.data){
      if(!item || typeof item!=='object' || Array.isArray(item)){base.droppedRows++;continue;}
      const row={...(item as Record<string,unknown>)};
      const label=nonEmptyLabel(row[labelField]);
      const val=finiteNumber(row[valueField]);
      if(!label || val===null || val<=0){base.droppedRows++;continue;}
      row[labelField]=label;row[valueField]=val;
      base.seriesNames.push(label);
      base.data.push(row);
    }
    if(!base.data.length)return {ok:false,error:`饼图缺少有效正数数据行（需包含 ${labelField} 与正数值字段 ${valueField}）`};
    base.labelField=labelField;base.valueField=valueField;
    base.originalPointCount=base.data.length;base.renderedPointCount=base.data.length;
    if(base.droppedRows>0)base.warnings.push(`已忽略 ${base.droppedRows} 条无效或非正数值扇区`);
    return {ok:true,spec:base};
  }

  if(chartType==='sankey'){
    const labelField=nonEmptyLabel(obj.labelField)??nonEmptyLabel(obj.idField)??'name';
    const sourceField=nonEmptyLabel(obj.sourceField)??'source';
    const targetField=nonEmptyLabel(obj.targetField)??'target';
    const valueField=nonEmptyLabel(obj.valueField)??'value';
    const nodeIndex=new Map<string,number>();
    if(Array.isArray(obj.links)){
      for(const item of obj.data){
        if(!item || typeof item!=='object' || Array.isArray(item)){base.droppedRows++;continue;}
        const row={...(item as Record<string,unknown>)};
        const name=nonEmptyLabel(row[labelField])??nonEmptyLabel(row.id);
        if(!name){base.droppedRows++;continue;}
        const idx=base.data.length;
        if(!nodeIndex.has(name))nodeIndex.set(name,idx);
        const idVal=nonEmptyLabel(row.id);
        if(idVal && !nodeIndex.has(idVal))nodeIndex.set(idVal,idx);
        row[labelField]=name;
        base.data.push(row);
      }
      const resolve=(raw:unknown):number|null=>{
        if(typeof raw==='number' && Number.isInteger(raw) && raw>=0 && raw<base.data.length)return raw;
        if(typeof raw==='string')return nodeIndex.get(raw.trim())??null;
        return null;
      };
      for(const item of obj.links){
        if(!item || typeof item!=='object' || Array.isArray(item)){base.droppedRows++;continue;}
        const row=item as Record<string,unknown>;
        const s=resolve(row[sourceField]),t=resolve(row[targetField]),v=finiteNumber(row[valueField]);
        if(s===null || t===null || v===null || v<=0){base.droppedRows++;continue;}
        base.links.push({source:s,target:t,value:v});
      }
    }else{
      for(const item of obj.data){
        if(!item || typeof item!=='object' || Array.isArray(item)){base.droppedRows++;continue;}
        const row=item as Record<string,unknown>;
        const sName=nonEmptyLabel(row[sourceField]),tName=nonEmptyLabel(row[targetField]),v=finiteNumber(row[valueField]);
        if(!sName || !tName || v===null || v<=0){base.droppedRows++;continue;}
        let s=nodeIndex.get(sName);
        if(s===undefined){s=base.data.length;nodeIndex.set(sName,s);base.data.push({[labelField]:sName});}
        let t=nodeIndex.get(tName);
        if(t===undefined){t=base.data.length;nodeIndex.set(tName,t);base.data.push({[labelField]:tName});}
        base.links.push({source:s,target:t,value:v});
      }
    }
    if(!base.data.length || !base.links.length)return {ok:false,error:'桑基图缺少有效节点或正流量连线'};
    if(hasSankeyCycle(base.data.length,base.links))return {ok:false,error:'桑基图连线存在环路，无法布局'};
    base.labelField=labelField;base.valueField=valueField;
    base.originalPointCount=base.links.length;base.renderedPointCount=base.links.length;
    if(base.droppedRows>0)base.warnings.push(`已忽略 ${base.droppedRows} 条无效节点或连线记录`);
    return {ok:true,spec:base};
  }

  const idField=nonEmptyLabel(obj.idField)??'id';
  const parentField=nonEmptyLabel(obj.parentField)??'parent';
  const valueField=nonEmptyLabel(obj.valueField)??'value';
  const labelField=nonEmptyLabel(obj.labelField)??idField;
  const seenIds=new Set<string>();
  for(const item of obj.data){
    if(!item || typeof item!=='object' || Array.isArray(item)){base.droppedRows++;continue;}
    const row={...(item as Record<string,unknown>)};
    const id=nonEmptyLabel(row[idField]);
    if(!id || seenIds.has(id)){base.droppedRows++;continue;}
    const val=row[valueField]!==undefined && row[valueField]!==null?finiteNumber(row[valueField]):null;
    if(val!==null && val<0){base.droppedRows++;continue;}
    seenIds.add(id);
    row[idField]=id;
    if(val!==null)row[valueField]=val;
    if(row[labelField]===undefined)row[labelField]=id;
    base.data.push(row);
  }
  if(!base.data.length)return {ok:false,error:`矩形树图缺少有效节点数据（需包含 ${idField} 字段）`};
  base.idField=idField;base.parentField=parentField;base.valueField=valueField;base.labelField=labelField;
  base.originalPointCount=base.data.length;base.renderedPointCount=base.data.length;
  if(base.droppedRows>0)base.warnings.push(`已忽略 ${base.droppedRows} 条无效或重复 ID 的树节点`);
  return {ok:true,spec:base};
}

function findUtf16MatchesFallback(content:string,query:string):Utf16Range[]{
  if(!content || !query)return [];
  const lowerContent=content.toLowerCase();
  const lowerQuery=query.toLowerCase();
  if(!lowerQuery)return [];
  const out:Utf16Range[]=[];
  let pos=0;
  while(pos<=lowerContent.length-lowerQuery.length && out.length<MAX_MATCHES){
    const hit=lowerContent.indexOf(lowerQuery,pos);
    if(hit===-1)break;
    out.push({start:hit,end:hit+lowerQuery.length});
    pos=hit+lowerQuery.length;
  }
  return out;
}

export function sanitizeSvg(raw:string):SanitizedSvg{
  const native=getNativeCanvasEngine();
  if(native)return native.sanitizeSvg(raw);
  return sanitizeSvgFallback(raw);
}

export function wrapHtmlSandbox(raw:string,theme:CanvasTheme='light',mobileStage=false):WrappedHtmlSandbox{
  const native=getNativeCanvasEngine();
  if(native)return native.wrapHtmlSandbox(raw,theme,mobileStage);
  return wrapHtmlSandboxFallback(raw,theme,mobileStage);
}

export function wrapMermaidSandbox(source:string,theme:CanvasTheme='light'):WrappedMermaidSandbox{
  const native=getNativeCanvasEngine();
  if(native)return native.wrapMermaidSandbox(source,theme);
  return wrapMermaidSandboxFallback(source,theme);
}

const APP_SANDBOX_CACHE_LIMIT=16;
const appSandboxCache=new Map<string,WrappedAppSandbox>();

function wrapAppSandbox(kind:'react'|'vue',source:string,theme:CanvasTheme):WrappedAppSandbox{
  const native=getNativeCanvasEngine();
  const wrap=kind==='react'?native?.wrapReactSandbox:native?.wrapVueSandbox;
  if(!native || typeof wrap!=='function'){
    return {ok:false,html:'',error:'原生 OXC 编译引擎未就绪',warnings:[]};
  }
  const sourceKey=typeof native.sha256Hex==='function'
    ? `${source.length}:${native.sha256Hex(source)}`
    : source;
  const key=`${kind}\0${theme}\0${sourceKey}`;
  const cached=appSandboxCache.get(key);
  if(cached){
    appSandboxCache.delete(key);
    appSandboxCache.set(key,cached);
    return cached;
  }
  const raw=wrap.call(native,source,theme);
  const result:WrappedAppSandbox={
    ok:!!raw.ok,
    html:typeof raw.html==='string'?raw.html:'',
    ...(raw.error?{error:raw.error}:{}),
    warnings:Array.isArray(raw.warnings)?raw.warnings:[]
  };
  appSandboxCache.set(key,result);
  if(appSandboxCache.size>APP_SANDBOX_CACHE_LIMIT){
    const oldest=appSandboxCache.keys().next().value;
    if(oldest!==undefined)appSandboxCache.delete(oldest);
  }
  return result;
}

export function wrapReactSandbox(source:string,theme:CanvasTheme='light'):WrappedAppSandbox{
  return wrapAppSandbox('react',source,theme);
}

export function wrapVueSandbox(source:string,theme:CanvasTheme='light'):WrappedAppSandbox{
  return wrapAppSandbox('vue',source,theme);
}

const MULTI_FILE_SANDBOX_CACHE_LIMIT=16;
const multiFileSandboxCache=new Map<string,WrappedAppSandbox>();

function buildBundleCacheKey(
  kind:'react'|'vue'|'html',
  files:readonly CanvasVirtualFile[],
  entryFile:string|null|undefined,
  theme:CanvasTheme,
  mobileStage:boolean,
  pendingPaths:readonly string[]|null|undefined,
  sha256?:(content:string)=>string
):string{
  const payload=JSON.stringify({
    kind,
    theme,
    mobileStage,
    entryFile:entryFile??null,
    pendingPaths:pendingPaths??[],
    files:files.map(f=>[f.path,f.isStub?1:0,sha256?`${f.content.length}:${sha256(f.content)}`:f.content])
  });
  return sha256?`${kind}\0${theme}\0${mobileStage?1:0}\0${sha256(payload)}`:payload;
}

function normalizeWrappedAppResult(raw:NativeWrappedAppSandbox):WrappedAppSandbox{
  return {
    ok:!!raw.ok,
    html:typeof raw.html==='string'?raw.html:'',
    ...(raw.error?{error:raw.error}:{}),
    warnings:Array.isArray(raw.warnings)?raw.warnings:[]
  };
}

function wrapMultiFileSandbox(
  kind:'react'|'vue'|'html',
  files:readonly CanvasVirtualFile[],
  entryFile:string|null|undefined,
  theme:CanvasTheme,
  mobileStage:boolean,
  pendingPaths?:readonly string[]|null
):WrappedAppSandbox{
  const native=getNativeCanvasEngine();
  if(!native){
    return {ok:false,html:'',error:'原生画布编译引擎未就绪',warnings:[]};
  }
  const cacheKey=buildBundleCacheKey(
    kind,
    files,
    entryFile,
    theme,
    mobileStage,
    pendingPaths,
    typeof native.sha256Hex==='function'?content=>native.sha256Hex!(content):undefined
  );
  const cached=multiFileSandboxCache.get(cacheKey);
  if(cached){
    multiFileSandboxCache.delete(cacheKey);
    multiFileSandboxCache.set(cacheKey,cached);
    return cached;
  }
  const fileList=files.map(f=>({path:f.path,content:f.content,isStub:!!f.isStub}));
  const pending=pendingPaths?[...pendingPaths]:null;
  let raw:NativeWrappedAppSandbox;
  if(kind==='react'){
    if(typeof native.wrapReactSandboxFiles!=='function'){
      return {ok:false,html:'',error:'原生 React 多文件编译引擎未就绪',warnings:[]};
    }
    raw=native.wrapReactSandboxFiles(fileList,entryFile??null,theme,pending);
  }else if(kind==='vue'){
    if(typeof native.wrapVueSandboxFiles!=='function'){
      return {ok:false,html:'',error:'原生 Vue 多文件编译引擎未就绪',warnings:[]};
    }
    raw=native.wrapVueSandboxFiles(fileList,entryFile??null,theme,pending);
  }else{
    if(typeof native.wrapHtmlSandboxFiles!=='function'){
      return {ok:false,html:'',error:'原生 HTML 多文件编译引擎未就绪',warnings:[]};
    }
    raw=native.wrapHtmlSandboxFiles(fileList,entryFile??null,theme,mobileStage,pending);
  }
  const result=normalizeWrappedAppResult(raw);
  multiFileSandboxCache.set(cacheKey,result);
  if(multiFileSandboxCache.size>MULTI_FILE_SANDBOX_CACHE_LIMIT){
    const oldest=multiFileSandboxCache.keys().next().value;
    if(oldest!==undefined)multiFileSandboxCache.delete(oldest);
  }
  return result;
}

export function wrapReactSandboxFiles(
  files:readonly CanvasVirtualFile[],
  entryFile?:string|null,
  theme:CanvasTheme='light',
  pendingPaths?:readonly string[]|null
):WrappedAppSandbox{
  return wrapMultiFileSandbox('react',files,entryFile,theme,false,pendingPaths);
}

export function wrapVueSandboxFiles(
  files:readonly CanvasVirtualFile[],
  entryFile?:string|null,
  theme:CanvasTheme='light',
  pendingPaths?:readonly string[]|null
):WrappedAppSandbox{
  return wrapMultiFileSandbox('vue',files,entryFile,theme,false,pendingPaths);
}

export function wrapHtmlSandboxFiles(
  files:readonly CanvasVirtualFile[],
  entryFile?:string|null,
  theme:CanvasTheme='light',
  mobileStage=false,
  pendingPaths?:readonly string[]|null
):WrappedAppSandbox{
  return wrapMultiFileSandbox('html',files,entryFile,theme,mobileStage,pendingPaths);
}

export function validateCanvasSingleFile(
  kind:CanvasKind,
  path:string,
  content:string,
  entryFile?:string|null
):CanvasValidationResult{
  const native=getNativeCanvasEngine();
  if(!native || typeof native.validateCanvasSingleFile!=='function'){
    return {
      ok:false,
      error:'原生画布校验引擎未就绪',
      diagnostics:[{filePath:path,message:'原生画布校验引擎未就绪'}],
      warnings:[]
    };
  }
  return native.validateCanvasSingleFile(kind,path,content,entryFile??null);
}

export function validateCanvasBundle(
  kind:CanvasKind,
  files:readonly CanvasVirtualFile[],
  entryFile?:string|null,
  pendingPaths?:readonly string[]|null
):CanvasValidationResult{
  const native=getNativeCanvasEngine();
  if(!native || typeof native.validateCanvasBundle!=='function'){
    return {
      ok:false,
      error:'原生画布校验引擎未就绪',
      diagnostics:[{message:'原生画布校验引擎未就绪'}],
      warnings:[]
    };
  }
  const fileList=files.map(f=>({path:f.path,content:f.content,isStub:!!f.isStub}));
  return native.validateCanvasBundle(kind,fileList,entryFile??null,pendingPaths?[...pendingPaths]:null);
}

export function inferCanvasFileLanguage(path:string):string{
  const native=getNativeCanvasEngine();
  if(native && typeof native.inferCanvasFileLanguage==='function'){
    return native.inferCanvasFileLanguage(path);
  }
  return 'text';
}

export function buildCanvasFileTree(
  files:readonly CanvasFileTreeInput[],
  entryFile?:string|null
):CanvasFileTreeNode[]{
  const native=getNativeCanvasEngine();
  if(native && typeof native.buildCanvasFileTree==='function'){
    const list=files.map(f=>({
      path:f.path,
      bytes:f.bytes??0,
      isStub:!!f.isStub,
      ...(f.language!==undefined?{language:f.language}:{})
    }));
    const res=native.buildCanvasFileTree(list,entryFile??null);
    return Array.isArray(res)?res:[];
  }
  return [];
}

export function computeMultifileDiffSummary(
  baseFiles:readonly CanvasVirtualFile[],
  targetFiles:readonly CanvasVirtualFile[],
  entryFile?:string|null
):CanvasMultiFileDiffSummary{
  const native=getNativeCanvasEngine();
  if(native && typeof native.computeMultifileDiffSummary==='function'){
    const base=baseFiles.map(f=>({path:f.path,content:f.content,isStub:!!f.isStub}));
    const target=targetFiles.map(f=>({path:f.path,content:f.content,isStub:!!f.isStub}));
    return native.computeMultifileDiffSummary(base,target,entryFile??null);
  }
  return {
    changed:false,
    changedFiles:0,
    addedFiles:0,
    modifiedFiles:0,
    deletedFiles:0,
    unchangedFiles:0,
    totalAddedLines:0,
    totalRemovedLines:0,
    entries:[]
  };
}

export function prepareChartSpec(rawJson:string):PreparedChartSpec{
  const native=getNativeCanvasEngine();
  if(native){
    const res=native.prepareChartSpec(rawJson);
    return {
      ok:!!res.ok && !!res.spec,
      ...(res.error?{error:res.error}:{}),
      ...(res.spec?{spec:res.spec as NormalizedChartSpec}:{})
    };
  }
  return prepareChartSpecFallback(rawJson);
}

export function findUtf16Matches(content:string,query:string):Utf16Range[]{
  if(!content || !query)return [];
  const native=getNativeCanvasEngine();
  if(native)return native.findUtf16Matches(content,query);
  return findUtf16MatchesFallback(content,query);
}

export function createCanvasStageEngine():CanvasStageEngineHandle|null{
  const Ctor=getNativeCanvasStageEngine();
  return Ctor?new Ctor():null;
}

export function mergeCanvasUiState(
  current:Record<string,unknown>|null|undefined,
  patch:Record<string,unknown>|null,
  replace=false
):MergedCanvasUiState{
  const native=getNativeCanvasEngine();
  if(native && typeof native.mergeCanvasUiState==='function'){
    return native.mergeCanvasUiState(current??null,patch,replace);
  }
  if(patch===null)return {ok:true,state:null};
  if(!isPlainJsonObject(patch))return {ok:false,error:'画布状态必须为 JSON 对象或 null',state:null};
  const next=replace || !isPlainJsonObject(current)?{...patch}:{...current,...patch};
  try{
    if(utf8ByteLength(JSON.stringify(next))>CANVAS_UI_STATE_MAX_BYTES){
      return {ok:false,error:'画布状态超过 64 KiB 上限',state:null};
    }
  }catch{
    return {ok:false,error:'画布状态不可序列化',state:null};
  }
  return {ok:true,state:next};
}

export function formatBridgePromptText(slug:string,version:number,text:string):string{
  const native=getNativeCanvasEngine();
  if(native && typeof native.formatBridgePromptText==='function'){
    return native.formatBridgePromptText(slug,version,text);
  }
  const label=slug.trim() || 'canvas';
  const ver=Math.max(1,Math.trunc(version || 1));
  const body=text.trim();
  return body?`[画布 ${label} v${ver}]\n${body}`:`[画布 ${label} v${ver}]`;
}

export function formatBridgeActionText(
  slug:string,
  version:number,
  action:string,
  payload?:unknown
):string{
  const native=getNativeCanvasEngine();
  if(native && typeof native.formatBridgeActionText==='function'){
    return native.formatBridgeActionText(slug,version,action,payload);
  }
  const label=slug.trim() || 'canvas';
  const ver=Math.max(1,Math.trunc(version || 1));
  const header=`[画布交互 ${label} v${ver} · ${action.trim()}]`;
  if(payload===undefined || payload===null)return header;
  if(typeof payload==='string'){
    const body=payload.trim();
    return body?`${header}\n${body}`:header;
  }
  try{
    return `${header}\n\`\`\`json\n${JSON.stringify(payload,null,2)}\n\`\`\``;
  }catch{
    return header;
  }
}

export function formatBridgeThemeMessage(theme:CanvasTheme):string{
  const native=getNativeCanvasEngine();
  if(native && typeof native.formatBridgeThemeMessage==='function'){
    return native.formatBridgeThemeMessage(theme);
  }
  return JSON.stringify({type:'avaloon_theme',theme});
}

export function formatBridgeContextMessage(context:CanvasBridgeContext):string{
  const native=getNativeCanvasEngine();
  if(native && typeof native.formatBridgeContextMessage==='function'){
    return native.formatBridgeContextMessage(context);
  }
  return JSON.stringify({type:'avaloon_context',context});
}

export function formatBridgeStateSyncMessage(state:Record<string,unknown>|null|undefined):string{
  const native=getNativeCanvasEngine();
  if(native && typeof native.formatBridgeStateSyncMessage==='function'){
    return native.formatBridgeStateSyncMessage(state??null);
  }
  return JSON.stringify({type:'avaloon_state_sync',state:isPlainJsonObject(state)?state:null});
}

export function formatBridgeAckMessage(requestId:string,ack:CanvasBridgeAck):string{
  const native=getNativeCanvasEngine();
  if(native && typeof native.formatBridgeAckMessage==='function'){
    return native.formatBridgeAckMessage(requestId,ack);
  }
  return JSON.stringify({type:'avaloon_bridge_ack',requestId,...ack});
}

export function deriveCanvasStageStatus(input:CanvasStageStatusInput):CanvasStageStatusModel{
  const native=getNativeCanvasEngine();
  if(native && typeof native.deriveStageStatus==='function'){
    return native.deriveStageStatus(input);
  }
  return {kind:'hidden',tone:'muted',label:'',canStop:false,dismissible:false};
}

export function computeLineDiffHunks(base:string,proposed:string):CanvasDiffHunk[]{
  const native=getNativeCanvasEngine();
  const compute=native?.computeLineDiffHunks;
  if(!native || typeof compute!=='function')return [];
  const res=compute.call(native,base,proposed);
  return Array.isArray(res)?res:[];
}

export function composeInlineDiffReview(
  baseContent:string,
  hunks:CanvasDiffHunk[],
  decisions:InlineDiffDecision[],
  maxPreviewLines?:number
):ComposedInlineDiffReview{
  const native=getNativeCanvasEngine();
  const compose=native?.composeInlineDiffReview;
  if(!native || typeof compose!=='function'){
    return {
      displayText:baseContent,
      hasChanges:false,
      pendingCount:0,
      acceptedCount:0,
      rejectedCount:0,
      blocks:[],
      decorations:[],
      error:'原生画布审阅引擎未就绪'
    };
  }
  const raw=compose.call(native,baseContent,hunks,decisions,maxPreviewLines??null);
  return {
    displayText:typeof raw.displayText==='string'?raw.displayText:baseContent,
    hasChanges:!!raw.hasChanges,
    pendingCount:typeof raw.pendingCount==='number'?raw.pendingCount:0,
    acceptedCount:typeof raw.acceptedCount==='number'?raw.acceptedCount:0,
    rejectedCount:typeof raw.rejectedCount==='number'?raw.rejectedCount:0,
    blocks:Array.isArray(raw.blocks)
      ? raw.blocks.map(block=>({
        ...block,
        placement:'above' as const
      }))
      : [],
    decorations:Array.isArray(raw.decorations)
      ? raw.decorations.map(dec=>({
        ...dec,
        kind:(dec.kind==='deleted_marker'?'deleted_marker':'added') as InlineDiffDecorationKind
      }))
      : []
  };
}

function countCanvasLines(content:string):number{
  if(!content.length)return 0;
  let count=1;
  for(let i=content.indexOf('\n');i>=0;i=content.indexOf('\n',i+1))count++;
  return count;
}

export function buildInlineDiffLineNumbers(
  baseContent:string,
  hunks:readonly CanvasDiffHunk[],
  decisions:readonly InlineDiffDecision[]
):string[]{
  const baseTotal=countCanvasLines(baseContent);
  const labels:string[]=[];
  let baseCursor=0;

  for(let idx=0;idx<hunks.length;idx++){
    const hunk=hunks[idx];
    const decision:InlineDiffDecision=decisions[idx]??'pending';
    const baseStart=Number.isFinite(hunk.baseStartLine)?Math.max(0,Math.trunc(hunk.baseStartLine)):0;
    const baseEnd=Number.isFinite(hunk.baseEndLine)?Math.max(0,Math.trunc(hunk.baseEndLine)):0;
    const rawStart=Math.min(Math.max(0,baseStart-1),baseTotal);
    const rawEnd=baseEnd<baseStart
      ? rawStart
      : Math.max(rawStart,Math.min(baseEnd,baseTotal));
    const hunkBaseStart=Math.max(rawStart,baseCursor);
    const hunkBaseEnd=Math.max(rawEnd,hunkBaseStart);

    for(let lineIdx=baseCursor;lineIdx<hunkBaseStart;lineIdx++){
      labels.push(String(lineIdx+1));
    }

    if(decision==='pending'){
      for(let i=0;i<hunk.addedLines.length;i++){
        labels.push(`+${labels.length+1}`);
      }
    }else if(decision==='accepted'){
      for(let i=0;i<hunk.addedLines.length;i++){
        labels.push(String(labels.length+1));
      }
    }else{
      const restoredStart=baseStart>0?baseStart:hunkBaseStart+1;
      for(let i=0;i<hunk.removedLines.length;i++){
        labels.push(String(restoredStart+i));
      }
    }

    baseCursor=hunkBaseEnd;
  }

  for(let lineIdx=baseCursor;lineIdx<baseTotal;lineIdx++){
    labels.push(String(lineIdx+1));
  }

  return labels;
}
