import type {RequestFn} from './request';

export type Provider='codex'|'antigravity';
export type DynamicProvider=Provider;
export type AgentConfig={provider:Provider;model:string|null;effort:string|null};
export type AgentSelection={lead:AgentConfig;worker:AgentConfig|null};

export const defaultAgents:AgentSelection={lead:{provider:'codex',model:null,effort:null},worker:null};

export type AgentOption={id:string;label:string};
export type CodexModel=AgentOption & {efforts:AgentOption[];defaultEffort:string;inputModalities:string[]};
export type CodexCatalog={models:CodexModel[];defaultModel:string|null;configuredEffort:string|null};
export type AgentOptions={models:AgentOption[];efforts:AgentOption[];defaultModel?:string|null;defaultEffort?:string|null;inputModalities?:string[]};
export type AgentCatalog=AgentOptions|CodexCatalog;

function validOptions(list:unknown):boolean{
  return Array.isArray(list) && list.every(item=>typeof item?.id==='string' && item.id.length>0 && typeof item.label==='string');
}

export function isAgentOptions(value:unknown,provider?:string):value is AgentCatalog{
  const catalog=value as AgentCatalog|null;
  if(!catalog || !validOptions(catalog.models))return false;
  if('efforts' in catalog)return provider!=='codex' && validOptions(catalog.efforts);
  return provider!=='antigravity' && catalog.models.length>0
    && (catalog.defaultModel===null || typeof catalog.defaultModel==='string')
    && (catalog.configuredEffort===null || typeof catalog.configuredEffort==='string')
    && catalog.models.every(m=>validOptions(m.efforts) && typeof m.defaultEffort==='string'
      && Array.isArray(m.inputModalities) && m.inputModalities.every(input=>typeof input==='string'));
}

export function agentOptions(request:RequestFn,root:string,provider:DynamicProvider,model:string|null,signal?:AbortSignal,forceRefresh=false){
  const body=provider==='codex'?{root,provider,forceRefresh}:{root,provider,model,forceRefresh};
  return request<AgentCatalog>('/agent-options',body,{signal,forceRefresh});
}

/** Resolves model and reasoning-effort options for the active model within an agent catalog. */
export function modelOptions(catalog:AgentCatalog,model:string|null):AgentOptions{
  if('efforts' in catalog)return catalog;
  const selected=catalog.models.find(m=>m.id===(model??catalog.defaultModel));
  return {
    models:catalog.models,defaultModel:catalog.defaultModel,efforts:selected?.efforts??[],
    defaultEffort:catalog.configuredEffort??selected?.defaultEffort,inputModalities:selected?.inputModalities
  };
}

/** Returns a localized validation message if the selected model or effort is absent from the catalog. */
export function unavailableOption(config:AgentConfig,options:AgentOptions){
  const model=config.model??options.defaultModel;
  if(model && model!=='default' && !options.models.some(m=>m.id===model))
    return `模型 ${model} 不可用，请重选`;
  if(config.effort!==null && config.effort!=='default' && !options.efforts.some(e=>e.id===config.effort))
    return `模型不支持推理强度 ${config.effort}，请重选`;
  return '';
}

export type SessionAgents={lead:AgentConfig;worker:AgentConfig};

export function normalizeAgentConfig(config:AgentConfig):AgentConfig;
export function normalizeAgentConfig(config:AgentConfig|null|undefined):AgentConfig|null;
export function normalizeAgentConfig(config:AgentConfig|null|undefined):AgentConfig|null{
  if(!config)return null;
  return {
    provider:config.provider,
    model:!config.model || config.model==='default'?null:config.model,
    effort:!config.effort || config.effort==='default'?null:config.effort
  };
}

export function storedSelection(stored:SessionAgents):AgentSelection{
  const lead=normalizeAgentConfig(stored.lead),worker=normalizeAgentConfig(stored.worker);
  return {lead,worker:lead.provider===worker.provider && lead.model===worker.model && lead.effort===worker.effort?null:worker};
}

export function effectiveAgents(selection=defaultAgents):SessionAgents{
  return {lead:selection.lead,worker:selection.worker??selection.lead};
}

export function effectiveReviewer(reviewerConfig:AgentConfig|null|undefined,lead?:AgentConfig|null):AgentConfig{
  return normalizeAgentConfig(reviewerConfig??lead??defaultAgents.lead);
}
