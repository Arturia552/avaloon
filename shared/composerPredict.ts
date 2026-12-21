import {normalizeAgentConfig,type AgentConfig,type Provider} from './agents';

export const COMPOSER_PREDICT_CONFIG_TOPIC='composer-predict-config';

export const COMPOSER_PREDICT_ROUTES={
  predict:'/composer/predict',
  cancel:'/composer/predict/cancel',
  config:'/composer/predict/config',
  setConfig:'/composer/predict/configure'
} as const;

export type ComposerPredictRoute=(typeof COMPOSER_PREDICT_ROUTES)[keyof typeof COMPOSER_PREDICT_ROUTES];

export type ComposerPredictConfig={
  enabled:boolean;
  model:AgentConfig|null;
};

export type ComposerPredictConfigPatch=Partial<ComposerPredictConfig>;
export type ComposerPredictConfigResponse=ComposerPredictConfig;
export type SetComposerPredictConfigRequest=ComposerPredictConfigPatch;

export const DEFAULT_COMPOSER_PREDICT_CONFIG:ComposerPredictConfig={
  enabled:true,
  model:null
};

export type ComposerPredictRequest={
  root:string;
  requirement:string;
  requestId:string;
  fingerprint:string;
};

export type ComposerPredictResponse={
  suggestion:string|null;
  fingerprint?:string;
  requestId?:string;
  skipped?:boolean;
  reason?:string;
  cached?:boolean;
};

export type ComposerPredictCancelRequest={
  root:string;
  requirement:string;
  requestId?:string;
};

export type ComposerPredictCancelResponse={
  ok?:boolean;
  cancelled?:boolean;
};

export type ComposerPredictMessageSummary={
  id?:number|null;
  role:string;
  content?:string;
  analysisState?:'queued'|'running'|null;
  targetTaskId?:string|null;
  deliveryStatus?:'coordinatorReceived'|'agentReceived'|'queuedForNextRun'|null;
  correction?:{result?:{status?:string}|null}|null;
};

export type ComposerPredictRequirementSummary={
  id:string;
  rev?:number;
  state:string;
  executionState?:string;
  readOnly?:boolean;
  stopping?:boolean;
  plan?:string|null;
  error?:string|null;
  candidate?:string|null;
  candidateRun?:string|null;
  handoffToPc?:string|null;
  question?:unknown|null;
  candidateReview?:{
    version?:string;
    status?:'running'|'succeeded'|'failed';
    findings?:readonly unknown[];
    submission?:{status?:'pending'|'submitted'|'failed'}|null;
  }|null;
};

export type PredictionEligibilityInput={
  enabled:boolean;
  root:string;
  requirement:string;
  selectedRequirement?:ComposerPredictRequirementSummary|null;
  messages:readonly ComposerPredictMessageSummary[];
  draftText:string;
  attachmentsCount?:number;
  codeRefsCount?:number;
  selectedOptionsCount?:number;
  hasDraftTask?:boolean;
  hasActiveQuestion?:boolean;
  composing?:boolean;
  busy?:boolean;
  discussing?:boolean;
  picking?:boolean;
  pasting?:boolean;
  readOnly?:boolean;
  disconnected?:boolean;
  pickerOpen?:boolean;
};

export type PredictionFingerprintInput={
  machineId?:string;
  root:string;
  requirement:string;
  selectedRequirement?:ComposerPredictRequirementSummary|null;
  messages:readonly ComposerPredictMessageSummary[];
  model?:AgentConfig|null;
};

const INELIGIBLE_REQUIREMENT_STATES=new Set([
  'planning',
  'running',
  'pausing',
  'building',
  'delivering',
  'delivery_interrupted',
  'waiting',
  'queued',
  'deleting',
  'handing_off',
  'handed_off',
  'merged',
  'applied'
]);

function isRecord(value:unknown):value is Record<string,unknown>{
  return !!value && typeof value==='object' && !Array.isArray(value);
}

function isProvider(value:unknown):value is Provider{
  return value==='codex' || value==='antigravity';
}

function normalizeOptionalString(value:unknown):string|null{
  if(typeof value!=='string')return null;
  const trimmed=value.trim();
  return trimmed?trimmed:null;
}

function hashText(text:string):string{
  let hash=0x811c9dc5;
  for(let i=0;i<text.length;i++){
    hash^=text.charCodeAt(i);
    hash=Math.imul(hash,0x01000193);
  }
  return `${text.length}:${(hash>>>0).toString(16)}`;
}

export function normalizeComposerPredictModel(raw:unknown):AgentConfig|null{
  if(raw===null || raw===undefined)return null;
  if(!isRecord(raw) || !isProvider(raw.provider))return null;
  return normalizeAgentConfig({
    provider:raw.provider,
    model:normalizeOptionalString(raw.model),
    effort:normalizeOptionalString(raw.effort)
  });
}

export function normalizeComposerPredictConfig(raw:unknown):ComposerPredictConfig|null{
  if(!isRecord(raw))return null;
  const source=isRecord(raw.config)?raw.config:raw;
  if(typeof source.enabled!=='boolean')return null;
  if(source.model===null || source.model===undefined){
    return {enabled:source.enabled,model:null};
  }
  const model=normalizeComposerPredictModel(source.model);
  if(!model)return null;
  return {enabled:source.enabled,model};
}

export function sameComposerPredictConfig(a:ComposerPredictConfig,b:ComposerPredictConfig):boolean{
  if(a.enabled!==b.enabled)return false;
  if(a.model===null && b.model===null)return true;
  if(!a.model || !b.model)return false;
  return a.model.provider===b.model.provider
    && a.model.model===b.model.model
    && a.model.effort===b.model.effort;
}

export function normalizeComposerPredictSuggestion(raw:unknown):string|null{
  if(typeof raw==='string'){
    const text=raw.replace(/\r\n/g,'\n').trim();
    return text?text:null;
  }
  if(!isRecord(raw) || raw.skipped===true)return null;
  if(typeof raw.suggestion!=='string')return null;
  const text=raw.suggestion.replace(/\r\n/g,'\n').trim();
  return text?text:null;
}

export function isPredictionEligible(input:PredictionEligibilityInput):boolean{
  if(!input.enabled)return false;
  if(
    input.disconnected
    || input.readOnly
    || input.busy
    || input.discussing
    || input.composing
    || input.picking
    || input.pasting
    || input.pickerOpen
  ){
    return false;
  }
  if(!input.root.trim() || !input.requirement.trim())return false;
  if(input.draftText.length>0)return false;
  if((input.attachmentsCount??0)>0)return false;
  if((input.codeRefsCount??0)>0)return false;
  if((input.selectedOptionsCount??0)>0)return false;
  if(input.hasDraftTask)return false;

  const req=input.selectedRequirement;
  if(!req || req.id!==input.requirement)return false;
  if(req.stopping || req.handoffToPc)return false;

  const hasQuestion=input.hasActiveQuestion!==undefined
    ? input.hasActiveQuestion
    : Boolean(req.question);
  if(hasQuestion)return false;

  if(req.candidateRun)return false;
  if(req.candidateReview?.status==='running')return false;
  if(req.candidateReview?.submission?.status==='pending')return false;
  if(INELIGIBLE_REQUIREMENT_STATES.has(req.state))return false;
  if(req.executionState && INELIGIBLE_REQUIREMENT_STATES.has(req.executionState))return false;

  if(input.messages.length===0)return false;
  for(let i=input.messages.length-1;i>=0;i--){
    const msg=input.messages[i];
    if(msg.analysisState==='queued' || msg.analysisState==='running')return false;
    if(msg.correction && !msg.correction.result)return false;
    if(msg.targetTaskId && msg.deliveryStatus && msg.deliveryStatus!=='agentReceived')return false;
  }

  const last=input.messages[input.messages.length-1];
  if(last.role==='user' && last.id==null)return false;
  if(last.role==='user' && req.state==='draft' && !req.error && !req.candidate && !req.plan){
    return false;
  }

  return true;
}

export function buildPredictionFingerprint(input:PredictionFingerprintInput):string{
  const req=input.selectedRequirement;
  const review=req?.candidateReview;
  const lastMsg=input.messages.length>0?input.messages[input.messages.length-1]:null;
  let lastReply:ComposerPredictMessageSummary|null=null;
  for(let i=input.messages.length-1;i>=0;i--){
    if(input.messages[i].role!=='user'){
      lastReply=input.messages[i];
      break;
    }
  }
  const model=normalizeComposerPredictModel(input.model);

  return 'v1:'+JSON.stringify([
    input.machineId?.trim() || 'local',
    input.root.trim(),
    input.requirement.trim(),
    req?.rev??null,
    req?.state??'',
    req?.executionState??'',
    Boolean(req?.readOnly),
    req?.candidate??'',
    req?.plan?hashText(req.plan):'',
    req?.error?hashText(req.error):'',
    review
      ? [
          review.version??'',
          review.status??'',
          Array.isArray(review.findings)?review.findings.length:null,
          review.submission?.status??''
        ]
      : null,
    input.messages.length,
    lastMsg
      ? [
          lastMsg.id??null,
          lastMsg.role,
          lastMsg.analysisState??null,
          lastMsg.deliveryStatus??null,
          lastMsg.content?hashText(lastMsg.content):''
        ]
      : null,
    lastReply
      ? [
          lastReply.id??null,
          lastReply.role,
          lastReply.content?hashText(lastReply.content):''
        ]
      : null,
    model?[model.provider,model.model,model.effort]:null
  ]);
}
