import {batch,cleanup,computed,effect,signal,untracked} from 'nsh';
import {errorCode,formatAccessError,isAbortError,type RequestFn} from '../../shared/request';
import type {BoardAuthorKind,BoardPost,BoardPostKind,StoreNoticeTone} from './repoTypes';

export const REPO_MEMORY_ROUTES={
  list:'/memory/list',
  create:'/memory/create',
  update:'/memory/update',
  setStatus:'/memory/set-status',
  pin:'/memory/pin',
  supersede:'/memory/supersede',
  promoteBoardPost:'/memory/promote-board-post',
  exportMarkdown:'/memory/export-markdown'
} as const;

export const MAX_MEMORY_TITLE_CHARS=200;
export const MAX_MEMORY_BODY_CHARS=8_000;
export const MAX_MEMORY_TAGS=16;
export const MAX_MEMORY_TAG_CHARS=64;
export const DEFAULT_MEMORY_LIST_LIMIT=500;

export type RepoMemoryKind='architecture'|'contract'|'decision'|'convention'|'pitfall'|'workflow';
export type RepoMemoryStatus='proposed'|'active'|'superseded'|'archived'|'rejected';
export type RepoMemoryTab='active'|'proposed'|'archived';
export type RepoMemoryCategory='all'|'architecture'|'contract'|'pitfall'|'workflow';
export type RepoMemoryExportScope='active_only'|'active_and_proposed'|'all';

export type RepoMemory={
  id:string;
  root:string;
  kind:RepoMemoryKind;
  status:RepoMemoryStatus;
  title:string;
  body:string;
  tags:string[];
  pinned:boolean;
  sourceSessionId?:string|null;
  sourcePostId?:number|null;
  supersedesId?:string|null;
  authorKind:BoardAuthorKind;
  authorKey:string;
  createdAt:number;
  updatedAt:number;
};

export type RepoMemoryQuery={
  statuses?:RepoMemoryStatus[];
  kinds?:RepoMemoryKind[];
  tag?:string;
  search?:string;
  pinnedOnly?:boolean;
  limit?:number;
};

export type CreateRepoMemoryInput={
  kind:RepoMemoryKind;
  title:string;
  body:string;
  tags?:string[];
  pinned?:boolean;
  status?:RepoMemoryStatus;
  sourceSessionId?:string|null;
  sourcePostId?:number|null;
  supersedesId?:string|null;
  authorKind?:BoardAuthorKind;
  authorKey?:string;
};

export type UpdateRepoMemoryInput={
  kind?:RepoMemoryKind;
  title?:string;
  body?:string;
  tags?:string[];
  pinned?:boolean;
};

export type SupersedeRepoMemoryInput={
  kind?:RepoMemoryKind;
  title:string;
  body:string;
  tags?:string[];
  pinned?:boolean;
  sourceSessionId?:string|null;
  sourcePostId?:number|null;
  authorKind?:BoardAuthorKind;
  authorKey?:string;
};

export type SupersedeRepoMemoryOutcome={
  superseded:RepoMemory;
  replacement:RepoMemory;
};

export type PromoteBoardPostMemoryInput={
  requirement:string;
  postId:number;
  kind?:RepoMemoryKind;
  title?:string;
  body?:string;
  tags?:string[];
  pinned?:boolean;
  status?:RepoMemoryStatus;
  authorKind?:BoardAuthorKind;
  authorKey?:string;
};

export type RepoMemoryExportResponse={
  markdown:string;
};

export type RepoMemoryDraftValues={
  kind:RepoMemoryKind;
  title:string;
  body:string;
  tags:string[];
  pinned:boolean;
  sourceSessionId?:string;
};

export type RetroRuleDraftSource={
  id:string;
  title:string;
  state:string;
  error?:string|null;
  metrics:{
    wallMs:number;
    taskCount:number;
    succeededTasks:number;
    failedTasks:number;
    retryCount:number;
    commandCount:number;
    failedCommandCount:number;
    declinedCommandCount?:number;
    conflictCount:number;
  };
  spans:{
    label:string;
    state:string;
    durationMs:number;
    critical:boolean;
    reason?:string;
    decisions?:string[];
    failure?:{phase?:string|null;firstFailedCase?:string|null;lastObservedState?:string|null};
  }[];
  slowCommands:{owner:string;command:string;durationMs:number}[];
  failedCommands:{owner:string;command:string;durationMs:number;error?:string|null}[];
};

export const REPO_MEMORY_KINDS:readonly RepoMemoryKind[]=[
  'architecture','contract','decision','convention','pitfall','workflow'
];

export const REPO_MEMORY_KIND_LABELS:Record<RepoMemoryKind,string>={
  architecture:'架构',
  contract:'契约',
  decision:'裁决',
  convention:'约定',
  pitfall:'踩坑',
  workflow:'流程'
};

export const REPO_MEMORY_STATUS_LABELS:Record<RepoMemoryStatus,string>={
  proposed:'待审核',
  active:'生效中',
  superseded:'已替代',
  archived:'已归档',
  rejected:'已忽略'
};

export const REPO_MEMORY_TABS:readonly {
  value:RepoMemoryTab;
  label:string;
  compactLabel:string;
  statuses:readonly RepoMemoryStatus[];
}[]=[
  {value:'active',label:'生效中',compactLabel:'生效中',statuses:['active']},
  {value:'proposed',label:'待审核提议',compactLabel:'待审核',statuses:['proposed']},
  {value:'archived',label:'已归档',compactLabel:'已归档',statuses:['archived','superseded','rejected']}
];

export const REPO_MEMORY_CATEGORIES:readonly {
  value:RepoMemoryCategory;
  label:string;
  kinds:readonly RepoMemoryKind[];
}[]=[
  {value:'all',label:'全部',kinds:REPO_MEMORY_KINDS},
  {value:'architecture',label:'架构与裁决',kinds:['architecture','decision']},
  {value:'contract',label:'契约与约定',kinds:['contract','convention']},
  {value:'pitfall',label:'避坑经验',kinds:['pitfall']},
  {value:'workflow',label:'流程与复盘',kinds:['workflow']}
];

const VALID_KINDS=new Set<string>(REPO_MEMORY_KINDS);
const VALID_STATUSES=new Set<string>(['proposed','active','superseded','archived','rejected']);
const VALID_AUTHORS=new Set<string>(['coordinator','worker','user','system']);

const OFFLINE_MUTATE_ERROR='当前处于离线只读状态，联网后可修改仓库记忆';
const READONLY_MUTATE_ERROR='当前处于只读模式，无法修改仓库记忆';

function isTransientOfflineError(err:unknown,offlineNow:boolean):boolean{
  if(offlineNow)return true;
  const code=errorCode(err);
  if(code==='ERR_OFFLINE_UNCACHED' || code==='ERR_SESSION_CLOSED')return true;
  const msg=err instanceof Error && err.message?err.message:String(err??'');
  return !code && msg==='离线只读';
}

export function repoMemoryKindLabel(kind:RepoMemoryKind):string{
  return REPO_MEMORY_KIND_LABELS[kind]??kind;
}

export function repoMemoryKindTone(kind:RepoMemoryKind):StoreNoticeTone{
  switch(kind){
    case 'architecture':
    case 'decision':return 'lead';
    case 'contract':return 'primary';
    case 'pitfall':return 'warning';
    case 'workflow':return 'success';
    default:return 'muted';
  }
}

export function repoMemoryStatusLabel(status:RepoMemoryStatus):string{
  return REPO_MEMORY_STATUS_LABELS[status]??status;
}

export function repoMemoryStatusTone(status:RepoMemoryStatus):StoreNoticeTone{
  switch(status){
    case 'active':return 'success';
    case 'proposed':return 'warning';
    default:return 'muted';
  }
}

export function repoMemoryAuthorLabel(memory:Pick<RepoMemory,'authorKind'|'authorKey'>):string{
  if(memory.authorKind==='user')return '你';
  if(memory.authorKind==='coordinator')return '协调员';
  if(memory.authorKind==='system')return '系统';
  return memory.authorKey || '子任务';
}

export function boardPostKindToMemoryKind(kind:BoardPostKind):RepoMemoryKind{
  switch(kind){
    case 'contract':return 'contract';
    case 'decision':return 'decision';
    case 'blocker':return 'pitfall';
    case 'handoff':
    case 'answer':return 'architecture';
    default:return 'convention';
  }
}

function truncateChars(text:string,maxChars:number):string{
  const chars=Array.from(text);
  if(chars.length<=maxChars)return text;
  if(maxChars<=3)return chars.slice(0,maxChars).join('');
  return chars.slice(0,maxChars-3).join('').trimEnd()+'...';
}

export function deriveMemoryTitleFromBoardPost(post:Pick<BoardPost,'id'|'body'>):string{
  const lines=post.body.split(/\r?\n/);
  for(const raw of lines){
    const cleaned=raw.trim().replace(/^[#\-*>\s\t]+/,'').replace(/\s+/g,' ').trim();
    if(cleaned)return truncateChars(cleaned,80);
  }
  return `公告板记忆 #${post.id}`;
}

export function parseMemoryTagsInput(raw:string):string[]{
  const out:string[]=[];
  const seen=new Set<string>();
  const tokens=raw.split(/[\s,，;；\r\n]+/);
  for(const entry of tokens){
    const stripped=entry.trim().replace(/^#+/,'').replace(/#/g,'');
    if(!stripped)continue;
    const lower=stripped.replace(/[A-Z]/g,ch=>ch.toLowerCase());
    const clipped=Array.from(lower).slice(0,MAX_MEMORY_TAG_CHARS).join('');
    if(!clipped || seen.has(clipped))continue;
    seen.add(clipped);
    out.push(clipped);
    if(out.length>=MAX_MEMORY_TAGS)break;
  }
  return out;
}

export function formatMemoryTagsInput(tags:readonly string[]):string{
  return tags.join(', ');
}

export function matchesMemoryTab(status:RepoMemoryStatus,tab:RepoMemoryTab):boolean{
  if(tab==='active')return status==='active';
  if(tab==='proposed')return status==='proposed';
  return status==='archived' || status==='superseded' || status==='rejected';
}

export function matchesMemoryCategory(kind:RepoMemoryKind,category:RepoMemoryCategory):boolean{
  if(category==='all')return true;
  if(category==='architecture')return kind==='architecture' || kind==='decision';
  if(category==='contract')return kind==='contract' || kind==='convention';
  if(category==='pitfall')return kind==='pitfall';
  return kind==='workflow';
}

export function matchesMemorySearch(item:RepoMemory,query:string):boolean{
  const needle=query.trim().toLowerCase();
  if(!needle)return true;
  if(item.title.toLowerCase().includes(needle))return true;
  if(item.body.toLowerCase().includes(needle))return true;
  if(item.authorKey.toLowerCase().includes(needle))return true;
  if(item.tags.some(tag=>tag.toLowerCase().includes(needle) || ('#'+tag.toLowerCase()).includes(needle)))return true;
  if(item.sourceSessionId && item.sourceSessionId.toLowerCase().includes(needle))return true;
  if(item.sourcePostId!=null && ('#'+item.sourcePostId).includes(needle))return true;
  return false;
}

export function sortRepoMemories(items:readonly RepoMemory[]):RepoMemory[]{
  return items.slice().sort((a,b)=>{
    if(a.pinned!==b.pinned)return a.pinned?-1:1;
    if(a.updatedAt!==b.updatedAt)return b.updatedAt-a.updatedAt;
    if(a.createdAt!==b.createdAt)return b.createdAt-a.createdAt;
    return a.id<b.id?-1:a.id>b.id?1:0;
  });
}

export function normalizeRepoMemory(raw:unknown):RepoMemory|null{
  if(!raw || typeof raw!=='object' || Array.isArray(raw))return null;
  const obj=raw as Record<string,unknown>;
  if(typeof obj.id!=='string' || !obj.id.trim())return null;
  if(typeof obj.root!=='string')return null;
  if(typeof obj.kind!=='string' || !VALID_KINDS.has(obj.kind))return null;
  if(typeof obj.status!=='string' || !VALID_STATUSES.has(obj.status))return null;
  if(typeof obj.title!=='string' || typeof obj.body!=='string')return null;
  const tags=Array.isArray(obj.tags)
    ? obj.tags.filter((item):item is string=>typeof item==='string' && item.trim().length>0)
    : [];
  const authorKind=typeof obj.authorKind==='string' && VALID_AUTHORS.has(obj.authorKind)
    ? obj.authorKind as BoardAuthorKind
    : 'user';
  const authorKey=typeof obj.authorKey==='string'?obj.authorKey:authorKind;
  const sourceSessionId=typeof obj.sourceSessionId==='string' && obj.sourceSessionId.trim()
    ? obj.sourceSessionId
    : null;
  const sourcePostId=typeof obj.sourcePostId==='number' && Number.isFinite(obj.sourcePostId)
    ? Math.trunc(obj.sourcePostId)
    : null;
  const supersedesId=typeof obj.supersedesId==='string' && obj.supersedesId.trim()
    ? obj.supersedesId
    : null;
  const createdAt=typeof obj.createdAt==='number' && Number.isFinite(obj.createdAt)?obj.createdAt:0;
  const updatedAt=typeof obj.updatedAt==='number' && Number.isFinite(obj.updatedAt)?obj.updatedAt:createdAt;
  return {
    id:obj.id,
    root:obj.root,
    kind:obj.kind as RepoMemoryKind,
    status:obj.status as RepoMemoryStatus,
    title:obj.title,
    body:obj.body,
    tags,
    pinned:Boolean(obj.pinned),
    sourceSessionId,
    sourcePostId,
    supersedesId,
    authorKind,
    authorKey,
    createdAt,
    updatedAt
  };
}

export function exportScopeForMemoryTab(tab:RepoMemoryTab):RepoMemoryExportScope{
  if(tab==='active')return 'active_only';
  if(tab==='proposed')return 'active_and_proposed';
  return 'all';
}

export function buildRetroRuleDraft(data:RetroRuleDraftSource):RepoMemoryDraftValues{
  const m=data.metrics;
  const hasFailure=m.failedTasks>0 || m.failedCommandCount>0 || data.state==='failed';
  const hasConflict=m.conflictCount>0;
  const cleanTitle=data.title.replace(/\s+/g,' ').trim() || '会话复盘';
  const title=truncateChars(`复盘规则: ${cleanTitle}`,80);

  const lines:string[]=[
    `- 复盘概览: 任务 ${m.succeededTasks}/${m.taskCount} 成功${m.failedTasks>0?`，${m.failedTasks} 失败`:''}${m.retryCount>0?`，${m.retryCount} 次重试`:''}${hasConflict?`，${m.conflictCount} 次冲突`:''}；命令 ${m.commandCount} 条${m.failedCommandCount>0?`（失败 ${m.failedCommandCount} 条）`:''}`
  ];

  if(data.error && data.error.trim()){
    lines.push(`- 异常摘要: ${truncateChars(data.error.replace(/\s+/g,' ').trim(),200)}`);
  }

  const failureSpans=data.spans.filter(s=>s.state==='failed' || !!s.failure);
  for(const span of failureSpans.slice(0,2)){
    const parts:string[]=[];
    if(span.failure?.phase)parts.push(`阶段 ${span.failure.phase}`);
    if(span.failure?.firstFailedCase)parts.push(`首个失败用例 ${span.failure.firstFailedCase}`);
    if(span.failure?.lastObservedState)parts.push(`最后状态 ${span.failure.lastObservedState}`);
    if(!parts.length && span.reason)parts.push(span.reason);
    lines.push(`- 失败阶段 (${span.label}): ${parts.length?parts.join(' / '):'执行失败'}`);
  }

  for(const cmd of data.failedCommands.slice(0,2)){
    const cmdLine=truncateChars(cmd.command.replace(/\s+/g,' ').trim(),120);
    const errPart=cmd.error?` -> ${truncateChars(cmd.error.replace(/\s+/g,' ').trim(),120)}`:'';
    lines.push(`- 失败命令 (${cmd.owner}): \`${cmdLine}\`${errPart}`);
  }

  const decisions=data.spans.flatMap(s=>s.decisions??[]).map(s=>s.trim()).filter(Boolean);
  for(const decision of decisions.slice(0,2)){
    lines.push(`- 关键决策: ${truncateChars(decision,160)}`);
  }

  if(!failureSpans.length && !data.failedCommands.length && data.slowCommands.length){
    const topSlow=data.slowCommands[0];
    lines.push(`- 耗时热点 (${topSlow.owner}): \`${truncateChars(topSlow.command.replace(/\s+/g,' ').trim(),120)}\``);
  }

  lines.push('- 后续约定: 请补充具体约束条件与预防措施');

  const tags=['retrospective'];
  if(hasFailure)tags.push('failure');
  if(hasConflict)tags.push('conflict');

  return {
    kind:hasFailure || hasConflict?'pitfall':'workflow',
    title,
    body:truncateChars(lines.join('\n'),MAX_MEMORY_BODY_CHARS),
    tags,
    pinned:false,
    sourceSessionId:data.id
  };
}

export type CreateRepoMemoryStoreOptions={
  request:()=>RequestFn;
  root:()=>string;
  scopeKey?:()=>string;
  open?:()=>boolean;
  readOnly?:()=>boolean;
  offline?:()=>boolean;
  notify?:(message:string,tone?:StoreNoticeTone,timeout?:number)=>void;
  onMutated?:(root:string)=>void;
  signal?:AbortSignal;
};

export function createRepoMemoryStore(options:CreateRepoMemoryStoreOptions){
  const isOpen=()=>options.open?Boolean(options.open()):true;
  const isOffline=()=>Boolean(options.offline?.());
  const isReadOnly=()=>Boolean(options.readOnly?.());
  const notify=(message:string,tone?:StoreNoticeTone,timeout?:number)=>options.notify?.(message,tone,timeout);
  const currentScopeKey=computed(()=>{
    const root=options.root();
    if(!root)return '';
    return options.scopeKey?options.scopeKey():root;
  });

  const items=signal<RepoMemory[]>([]);
  const loadedScope=signal('');
  const loading=signal(false);
  const refreshing=signal(false);
  const error=signal('');
  const busyIds=signal<Record<string,string>>({});
  const creating=signal(false);
  const promoting=signal(false);
  const exporting=signal(false);

  const tab=signal<RepoMemoryTab>('active');
  const category=signal<RepoMemoryCategory>('all');
  const search=signal('');
  const pinnedOnly=signal(false);

  let closed=Boolean(options.signal?.aborted);
  let loadSeq=0;
  let loadController:AbortController|null=null;
  const mutationControllers=new Set<AbortController>();
  let lastScope=untracked(currentScopeKey);
  let wasOpen=false;
  let wasOffline=untracked(isOffline);

  const canMutate=computed(()=>Boolean(options.root()) && !isOffline() && !isReadOnly());

  const tabCounts=computed<Record<RepoMemoryTab,number>>(()=>{
    let active=0,proposed=0,archived=0;
    for(const item of items()){
      if(item.status==='active')active++;
      else if(item.status==='proposed')proposed++;
      else archived++;
    }
    return {active,proposed,archived};
  });

  const tabItems=computed(()=>{
    const currentTab=tab();
    return items().filter(item=>matchesMemoryTab(item.status,currentTab));
  });

  const categoryCounts=computed<Record<RepoMemoryCategory,number>>(()=>{
    const list=tabItems();
    let architecture=0,contract=0,pitfall=0,workflow=0;
    for(const item of list){
      if(matchesMemoryCategory(item.kind,'architecture'))architecture++;
      else if(matchesMemoryCategory(item.kind,'contract'))contract++;
      else if(matchesMemoryCategory(item.kind,'pitfall'))pitfall++;
      else workflow++;
    }
    return {all:list.length,architecture,contract,pitfall,workflow};
  });

  const hasPinnedInActive=computed(()=>items().some(item=>item.status==='active' && item.pinned));

  const filteredItems=computed(()=>{
    const list=tabItems();
    const cat=category();
    const query=search();
    const onlyPinned=tab()==='active' && pinnedOnly();
    return list.filter(item=>
      (!onlyPinned || item.pinned)
      && matchesMemoryCategory(item.kind,cat)
      && matchesMemorySearch(item,query)
    );
  });

  const memoryById=computed(()=>{
    const map=new Map<string,RepoMemory>();
    for(const item of items())map.set(item.id,item);
    return map;
  });

  const supersededByMap=computed(()=>{
    const map=new Map<string,RepoMemory>();
    for(const item of items()){
      if(item.supersedesId)map.set(item.supersedesId,item);
    }
    return map;
  });

  const pendingCount=computed(()=>tabCounts().proposed);
  const activeCount=computed(()=>tabCounts().active);

  function abortLoad(){
    if(loadController){
      loadController.abort();
      loadController=null;
    }
  }

  function setItemBusy(id:string,action:string|null){
    busyIds.update(map=>{
      const current=map[id]??null;
      if(current===action)return map;
      const next={...map};
      if(action)next[id]=action;
      else delete next[id];
      return next;
    });
  }

  function upsertMemories(scope:string,updated:RepoMemory[]){
    if(closed || !updated.length || untracked(currentScopeKey)!==scope)return;
    items.update(prev=>{
      const byId=new Map<string,RepoMemory>();
      for(const item of prev)byId.set(item.id,item);
      for(const item of updated)byId.set(item.id,item);
      return sortRepoMemories([...byId.values()]);
    });
  }

  async function load(
    force=false,
    loadOptions?:{silent?:boolean;query?:RepoMemoryQuery}
  ):Promise<RepoMemory[]>{
    if(closed)return untracked(items);
    const root=untracked(options.root);
    const scope=untracked(currentScopeKey);
    if(!root || !scope)return [];
    if(untracked(isOffline)){
      if(!loadOptions?.silent && !untracked(items).length){
        error.set(OFFLINE_MUTATE_ERROR);
      }
      return untracked(items);
    }
    if(!force && !loadOptions?.query && untracked(loadedScope)===scope && !untracked(error)){
      return untracked(items);
    }

    const seq=++loadSeq;
    abortLoad();
    const controller=new AbortController();
    loadController=controller;
    const silent=Boolean(loadOptions?.silent);
    const hasLoadedForScope=untracked(loadedScope)===scope;

    batch(()=>{
      if(!silent && !hasLoadedForScope)loading.set(true);
      refreshing.set(true);
      if(!silent)error.set('');
    });

    try{
      const req=untracked(options.request);
      const query=loadOptions?.query;
      const payload:Record<string,unknown>={
        root,
        limit:query?.limit??DEFAULT_MEMORY_LIST_LIMIT
      };
      if(query?.statuses?.length)payload.statuses=query.statuses;
      if(query?.kinds?.length)payload.kinds=query.kinds;
      if(query?.tag)payload.tag=query.tag;
      if(query?.search)payload.search=query.search;
      if(query?.pinnedOnly)payload.pinnedOnly=true;

      const raw=await req<unknown>(REPO_MEMORY_ROUTES.list,payload,{signal:controller.signal});
      if(closed || seq!==loadSeq || controller.signal.aborted || untracked(currentScopeKey)!==scope){
        return untracked(items);
      }
      if(!Array.isArray(raw))throw new Error('仓库记忆响应无效');
      const normalized=sortRepoMemories(
        raw.map(normalizeRepoMemory).filter((item):item is RepoMemory=>item!==null)
      );
      batch(()=>{
        items.set(normalized);
        loadedScope.set(scope);
        error.set('');
      });
      return normalized;
    }catch(err){
      if(closed || seq!==loadSeq || controller.signal.aborted || isAbortError(err)){
        return untracked(items);
      }
      const msg=isTransientOfflineError(err,untracked(isOffline))
        ? OFFLINE_MUTATE_ERROR
        : (formatAccessError(err,'读取仓库记忆失败') || '读取仓库记忆失败');
      if(!silent || untracked(loadedScope)!==scope){
        error.set(msg);
      }
      return untracked(items);
    }finally{
      if(loadController===controller)loadController=null;
      if(!closed && seq===loadSeq){
        batch(()=>{
          loading.set(false);
          refreshing.set(false);
        });
      }
    }
  }

  function refresh(opts?:{silent?:boolean}):Promise<RepoMemory[]>{
    return load(true,opts);
  }

  function guardMutation():{root:string;scope:string;req:RequestFn}|null{
    if(closed)return null;
    const root=untracked(options.root);
    const scope=untracked(currentScopeKey);
    if(!root || !scope)return null;
    if(untracked(isOffline)){
      notify(OFFLINE_MUTATE_ERROR,'warning');
      return null;
    }
    if(untracked(isReadOnly)){
      notify(READONLY_MUTATE_ERROR,'warning');
      return null;
    }
    return {root,scope,req:untracked(options.request)};
  }

  async function runMutation<T>(fn:(signal:AbortSignal)=>Promise<T>):Promise<T>{
    const controller=new AbortController();
    mutationControllers.add(controller);
    try{
      return await fn(controller.signal);
    }finally{
      mutationControllers.delete(controller);
    }
  }

  async function createMemory(input:CreateRepoMemoryInput):Promise<RepoMemory|null>{
    const ctx=guardMutation();
    if(!ctx || untracked(creating))return null;
    creating.set(true);
    try{
      const raw=await runMutation(sig=>ctx.req<unknown>(REPO_MEMORY_ROUTES.create,{
        root:ctx.root,
        kind:input.kind,
        title:input.title,
        body:input.body,
        ...(input.tags?.length?{tags:input.tags}:{}),
        ...(input.pinned!==undefined?{pinned:input.pinned}:{}),
        ...(input.status?{status:input.status}:{}),
        ...(input.sourceSessionId?{sourceSessionId:input.sourceSessionId}:{}),
        ...(input.sourcePostId!=null?{sourcePostId:input.sourcePostId}:{}),
        ...(input.supersedesId?{supersedesId:input.supersedesId}:{}),
        ...(input.authorKind?{authorKind:input.authorKind}:{}),
        ...(input.authorKey?{authorKey:input.authorKey}:{})
      },{signal:sig}));
      const created=normalizeRepoMemory(raw);
      if(!created)throw new Error('创建仓库记忆响应无效');
      upsertMemories(ctx.scope,[created]);
      options.onMutated?.(ctx.root);
      notify('已保存仓库记忆','success');
      return created;
    }catch(err){
      if(!closed && !isAbortError(err)){
        notify(formatAccessError(err,'创建仓库记忆失败'),'danger');
      }
      return null;
    }finally{
      if(!closed)creating.set(false);
    }
  }

  async function updateMemory(id:string,input:UpdateRepoMemoryInput):Promise<RepoMemory|null>{
    const ctx=guardMutation();
    if(!ctx || !id || untracked(busyIds)[id])return null;
    setItemBusy(id,'update');
    try{
      const raw=await runMutation(sig=>ctx.req<unknown>(REPO_MEMORY_ROUTES.update,{
        root:ctx.root,
        id,
        ...(input.kind!==undefined?{kind:input.kind}:{}),
        ...(input.title!==undefined?{title:input.title}:{}),
        ...(input.body!==undefined?{body:input.body}:{}),
        ...(input.tags!==undefined?{tags:input.tags}:{}),
        ...(input.pinned!==undefined?{pinned:input.pinned}:{})
      },{signal:sig}));
      const updated=normalizeRepoMemory(raw);
      if(!updated)throw new Error('更新仓库记忆响应无效');
      upsertMemories(ctx.scope,[updated]);
      options.onMutated?.(ctx.root);
      notify('已更新仓库记忆','success');
      return updated;
    }catch(err){
      if(!closed && !isAbortError(err)){
        notify(formatAccessError(err,'更新仓库记忆失败'),'danger');
      }
      return null;
    }finally{
      if(!closed)setItemBusy(id,null);
    }
  }

  async function setStatus(
    id:string,
    status:RepoMemoryStatus,
    actionKey='status',
    successMessage?:string
  ):Promise<RepoMemory|null>{
    const ctx=guardMutation();
    if(!ctx || !id || untracked(busyIds)[id])return null;
    setItemBusy(id,actionKey);
    try{
      const raw=await runMutation(sig=>ctx.req<unknown>(REPO_MEMORY_ROUTES.setStatus,{
        root:ctx.root,
        id,
        status
      },{signal:sig}));
      const updated=normalizeRepoMemory(raw);
      if(!updated)throw new Error('更新记忆状态响应无效');
      upsertMemories(ctx.scope,[updated]);
      options.onMutated?.(ctx.root);
      if(successMessage)notify(successMessage,'success');
      return updated;
    }catch(err){
      if(!closed && !isAbortError(err)){
        notify(formatAccessError(err,'更新记忆状态失败'),'danger');
      }
      return null;
    }finally{
      if(!closed)setItemBusy(id,null);
    }
  }

  function acceptProposal(id:string):Promise<RepoMemory|null>{
    return setStatus(id,'active','accept','已采纳为生效记忆');
  }

  function rejectProposal(id:string):Promise<RepoMemory|null>{
    return setStatus(id,'rejected','reject','已忽略该提议');
  }

  function archiveMemory(id:string):Promise<RepoMemory|null>{
    return setStatus(id,'archived','archive','已归档仓库记忆');
  }

  function restoreMemory(id:string):Promise<RepoMemory|null>{
    return setStatus(id,'active','restore','已恢复为生效记忆');
  }

  async function setPinned(id:string,pinned:boolean):Promise<RepoMemory|null>{
    const ctx=guardMutation();
    if(!ctx || !id || untracked(busyIds)[id])return null;
    setItemBusy(id,'pin');
    try{
      const raw=await runMutation(sig=>ctx.req<unknown>(REPO_MEMORY_ROUTES.pin,{
        root:ctx.root,
        id,
        pinned
      },{signal:sig}));
      const updated=normalizeRepoMemory(raw);
      if(!updated)throw new Error('更新置顶状态响应无效');
      upsertMemories(ctx.scope,[updated]);
      options.onMutated?.(ctx.root);
      notify(pinned?'已置顶记忆':'已取消置顶','success');
      return updated;
    }catch(err){
      if(!closed && !isAbortError(err)){
        notify(formatAccessError(err,'更新置顶状态失败'),'danger');
      }
      return null;
    }finally{
      if(!closed)setItemBusy(id,null);
    }
  }

  async function supersedeMemory(
    id:string,
    input:SupersedeRepoMemoryInput
  ):Promise<SupersedeRepoMemoryOutcome|null>{
    const ctx=guardMutation();
    if(!ctx || !id || untracked(busyIds)[id])return null;
    setItemBusy(id,'supersede');
    try{
      const raw=await runMutation(sig=>ctx.req<unknown>(REPO_MEMORY_ROUTES.supersede,{
        root:ctx.root,
        id,
        ...(input.kind!==undefined?{kind:input.kind}:{}),
        title:input.title,
        body:input.body,
        ...(input.tags!==undefined?{tags:input.tags}:{}),
        ...(input.pinned!==undefined?{pinned:input.pinned}:{}),
        ...(input.sourceSessionId?{sourceSessionId:input.sourceSessionId}:{}),
        ...(input.sourcePostId!=null?{sourcePostId:input.sourcePostId}:{}),
        ...(input.authorKind?{authorKind:input.authorKind}:{}),
        ...(input.authorKey?{authorKey:input.authorKey}:{})
      },{signal:sig}));
      const obj=raw && typeof raw==='object' && !Array.isArray(raw)?raw as Record<string,unknown>:null;
      const superseded=normalizeRepoMemory(obj?.superseded);
      const replacement=normalizeRepoMemory(obj?.replacement);
      if(!superseded || !replacement)throw new Error('替代仓库记忆响应无效');
      upsertMemories(ctx.scope,[superseded,replacement]);
      options.onMutated?.(ctx.root);
      notify('已用新记忆替代旧条目','success');
      return {superseded,replacement};
    }catch(err){
      if(!closed && !isAbortError(err)){
        notify(formatAccessError(err,'替代仓库记忆失败'),'danger');
      }
      return null;
    }finally{
      if(!closed)setItemBusy(id,null);
    }
  }

  async function promoteBoardPost(input:PromoteBoardPostMemoryInput):Promise<RepoMemory|null>{
    const ctx=guardMutation();
    if(!ctx || untracked(promoting))return null;
    promoting.set(true);
    try{
      const raw=await runMutation(sig=>ctx.req<unknown>(REPO_MEMORY_ROUTES.promoteBoardPost,{
        root:ctx.root,
        requirement:input.requirement,
        postId:input.postId,
        ...(input.kind!==undefined?{kind:input.kind}:{}),
        ...(input.title!==undefined?{title:input.title}:{}),
        ...(input.body!==undefined?{body:input.body}:{}),
        ...(input.tags?.length?{tags:input.tags}:{}),
        ...(input.pinned!==undefined?{pinned:input.pinned}:{}),
        ...(input.status!==undefined?{status:input.status}:{}),
        ...(input.authorKind!==undefined?{authorKind:input.authorKind}:{}),
        ...(input.authorKey!==undefined?{authorKey:input.authorKey}:{})
      },{signal:sig}));
      const promoted=normalizeRepoMemory(raw);
      if(!promoted)throw new Error('沉淀公告板帖子响应无效');
      upsertMemories(ctx.scope,[promoted]);
      options.onMutated?.(ctx.root);
      notify('已将公告板帖子沉淀为仓库记忆','success');
      return promoted;
    }catch(err){
      if(!closed && !isAbortError(err)){
        notify(formatAccessError(err,'沉淀为仓库记忆失败'),'danger');
      }
      return null;
    }finally{
      if(!closed)promoting.set(false);
    }
  }

  async function exportMarkdown(scope:RepoMemoryExportScope='active_only'):Promise<string|null>{
    if(closed || untracked(exporting))return null;
    const root=untracked(options.root);
    if(!root)return null;
    if(untracked(isOffline)){
      notify(OFFLINE_MUTATE_ERROR,'warning');
      return null;
    }
    exporting.set(true);
    try{
      const req=untracked(options.request);
      const raw=await runMutation(sig=>req<RepoMemoryExportResponse>(
        REPO_MEMORY_ROUTES.exportMarkdown,
        {root,scope},
        {signal:sig}
      ));
      if(!raw || typeof raw.markdown!=='string')throw new Error('导出 Markdown 响应无效');
      return raw.markdown;
    }catch(err){
      if(!closed && !isAbortError(err)){
        notify(formatAccessError(err,'导出仓库记忆失败'),'danger');
      }
      return null;
    }finally{
      if(!closed)exporting.set(false);
    }
  }

  function resetFilters(){
    batch(()=>{
      category.set('all');
      search.set('');
      pinnedOnly.set(false);
    });
  }

  effect(()=>{
    if(closed)return;
    const scope=currentScopeKey();
    const open=isOpen();
    const off=isOffline();
    const scopeChanged=scope!==lastScope;
    const reopened=!wasOpen && open;
    const reconnected=wasOffline && !off;
    wasOpen=open;
    wasOffline=off;
    if(scopeChanged){
      lastScope=scope;
      loadSeq++;
      abortLoad();
      queueMicrotask(()=>{
        if(closed || untracked(currentScopeKey)!==scope)return;
        batch(()=>{
          items.set([]);
          loadedScope.set('');
          loading.set(false);
          refreshing.set(false);
          error.set('');
          busyIds.set({});
          category.set('all');
          search.set('');
          pinnedOnly.set(false);
        });
        if(untracked(isOpen) && !untracked(isOffline) && scope){
          void load(true);
        }
      });
      return;
    }
    if(open && !off && scope){
      const alreadyLoaded=untracked(loadedScope)===scope;
      if(!alreadyLoaded || reopened || reconnected){
        queueMicrotask(()=>{
          if(closed || !untracked(isOpen) || untracked(isOffline) || untracked(currentScopeKey)!==scope)return;
          const loadedNow=untracked(loadedScope)===scope;
          if(!loadedNow && loadController)return;
          void load(true,{silent:loadedNow});
        });
      }
    }
  });

  effect(()=>{
    if(closed)return;
    const req=options.request();
    const unsub=req.subscribe?.(topic=>{
      if(closed || !untracked(isOpen) || untracked(isOffline))return;
      const root=untracked(options.root);
      if(!root)return;
      if(topic!=='*' && topic!==root)return;
      if(loadController)return;
      void load(true,{silent:true});
    });
    return ()=>{unsub?.();};
  });

  function dispose(){
    if(closed)return;
    closed=true;
    loadSeq++;
    abortLoad();
    for(const ctrl of mutationControllers)ctrl.abort();
    mutationControllers.clear();
    options.signal?.removeEventListener('abort',dispose);
  }

  if(!closed && options.signal){
    options.signal.addEventListener('abort',dispose,{once:true});
  }
  cleanup(dispose);

  return {
    items:()=>items(),
    loading:()=>loading(),
    refreshing:()=>refreshing(),
    error:()=>error(),
    creating:()=>creating(),
    promoting:()=>promoting(),
    exporting:()=>exporting(),
    canMutate,
    offline:isOffline,
    readOnly:isReadOnly,
    tab,
    category,
    search,
    pinnedOnly,
    tabCounts,
    tabItems,
    categoryCounts,
    hasPinnedInActive,
    filteredItems,
    memoryById,
    supersededByMap,
    pendingCount,
    activeCount,
    isItemBusy:(id:string)=>Boolean(busyIds()[id]),
    itemBusyAction:(id:string)=>busyIds()[id]??null,
    load,
    refresh,
    createMemory,
    updateMemory,
    setStatus,
    acceptProposal,
    rejectProposal,
    archiveMemory,
    restoreMemory,
    setPinned,
    supersedeMemory,
    promoteBoardPost,
    exportMarkdown,
    resetFilters,
    dispose
  };
}

export type RepoMemoryStore=ReturnType<typeof createRepoMemoryStore>;
