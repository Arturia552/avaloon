import {normalizeRepoPath,stripShellWrapper} from './inspectorShared';
import type {SemanticTone} from '../../shared/ui';
import type {TaskAutoReview,TaskCommand} from '../store/repoTypes';

export type OperationCategory='file'|'tool'|'command';
export type OperationStateKey='running'|'success'|'no_match'|'cancelled'|'declined'|'failed';
export type OperationFilterMode='attention'|'all';

export interface OperationStateMeta{
  readonly label:string;
  readonly tone:SemanticTone;
}

export const commandStates:Record<OperationStateKey,OperationStateMeta>={
  running:{label:'运行中',tone:'primary'},
  success:{label:'成功',tone:'success'},
  no_match:{label:'无匹配',tone:'muted'},
  cancelled:{label:'已取消',tone:'muted'},
  declined:{label:'已拒绝',tone:'warning'},
  failed:{label:'失败',tone:'danger'}
};

export const DEFAULT_OPERATION_WINDOW=12;

const MAX_COMPACT_TWO_SEGMENT_LENGTH=44;

export const CATEGORY_GROUP_LABELS:Record<OperationCategory,string>={
  file:'文件操作',
  tool:'工具调用',
  command:'命令执行'
};

const CATEGORY_SUMMARY_LABELS:Record<OperationCategory,string>={
  file:'文件',
  tool:'工具',
  command:'命令'
};

const KNOWN_MULTI_SEGMENT_MCP_SERVERS=['avaloon_board'] as const;

const KNOWN_FILE_EXTENSIONS=new Set([
  'ts','tsx','js','jsx','mjs','cjs','rs','json','md','toml','yaml','yml','css','scss','less','html','htm',
  'xml','txt','sh','bash','zsh','ps1','bat','cmd','py','go','java','kt','swift','c','cc','cpp','h','hpp',
  'cs','rb','php','sql','graphql','gql','vue','svelte','astro','lock','svg','png','jpg','jpeg','webp','gif',
  'ico','pdf','env','ini','cfg','conf','proto','wgsl','gradle','plist','xcodeproj','xcscheme'
]);

const KNOWN_SINGLE_TOOLS=new Set([
  'read_file','write_file','edit_file','view_file','list_dir','list_directory','grep_search','find_by_name',
  'search_web','search_code','apply_patch','run_command','manage_task','invoke_subagent','define_subagent',
  'manage_subagents','send_message','schedule','ask_question','update_steps','run_workflow','list_resources',
  'read_resource','board_read','board_post','board_sleep','context_search','context_read','memory_read',
  'memory_propose','web_search','shell','terminal'
]);

export interface OperationAutoReviewMeta{
  escalated:boolean;
  badge:string;
  detail:string;
}

export interface NormalizedTaskOperation{
  command:TaskCommand;
  key:string;
  category:OperationCategory;
  state:OperationStateKey;
  title:string;
  detailText:string;
  raw:string;
  hasExpandableDetail:boolean;
  hasOutput:boolean;
  duration?:number;
  error?:string;
  autoReview:OperationAutoReviewMeta|null;
  isIssue:boolean;
  isRunning:boolean;
  needsAttention:boolean;
  collapsible:boolean;
}

export interface OperationSingleEntry{
  kind:'item';
  key:string;
  item:NormalizedTaskOperation;
}

export interface OperationGroupEntry{
  kind:'group';
  key:string;
  category:OperationCategory;
  label:string;
  count:number;
  state:OperationStateKey;
  autoReview:OperationAutoReviewMeta|null;
  isIssue:boolean;
  isRunning:boolean;
  needsAttention:boolean;
  hasError:boolean;
  totalDuration?:number;
  items:NormalizedTaskOperation[];
}

export type OperationDisplayEntry=OperationSingleEntry|OperationGroupEntry;

export interface OperationCategoryCounts{
  file:number;
  tool:number;
  command:number;
}

export interface TaskOperationSummary{
  totalCount:number;
  issueCount:number;
  runningCount:number;
  attentionCount:number;
  routineCount:number;
  counts:OperationCategoryCounts;
  breakdownText:string;
  hasFilterToggle:boolean;
  defaultFilter:OperationFilterMode;
  attentionFilterLabel:string;
  items:NormalizedTaskOperation[];
  attentionEntries:OperationDisplayEntry[];
  allEntries:OperationDisplayEntry[];
}

export interface OperationWindowResult{
  entries:OperationDisplayEntry[];
  totalEntries:number;
  hiddenCount:number;
  hiddenAttentionCount:number;
  truncated:boolean;
}

export function resolveOperationState(cmd:TaskCommand):OperationStateKey{
  if(cmd.outcome)return cmd.outcome;
  if(cmd.running)return 'running';
  if(cmd.failed)return 'failed';
  return 'success';
}

export function operationStateMeta(
  item:Pick<NormalizedTaskOperation,'state'|'autoReview'> & Partial<Pick<NormalizedTaskOperation,'isIssue'|'error'>>
):OperationStateMeta{
  if(item.autoReview?.escalated && item.state==='success'){
    return {label:'审查拦截',tone:'danger'};
  }
  if(item.state==='success' && (item.isIssue || !!item.error)){
    return {label:'异常',tone:'danger'};
  }
  return commandStates[item.state];
}

export function parseAutoReviewMeta(review:TaskAutoReview|undefined):OperationAutoReviewMeta|null{
  if(!review)return null;
  const status=review.status?.trim().toLowerCase();
  const escalated=review.escalated===true
    || status==='escalated'
    || status==='blocked'
    || status==='denied'
    || status==='rejected';
  const approved=!escalated && (
    review.escalated===false
    || status==='approved'
    || status==='auto_approved'
    || status==='auto-approved'
    || status==='allow'
    || status==='allowed'
  );
  const trigger=review.trigger?.trim()||'';
  const reason=review.reason?.trim()||'';
  if(!escalated && !approved && !trigger && !reason)return null;
  const parts:string[]=[];
  if(trigger)parts.push(trigger);
  if(reason && reason!==trigger)parts.push(reason);
  return {
    escalated,
    badge:escalated?'自动审查拦截':'自动放行',
    detail:parts.join(' · ')
  };
}

function unquote(value:string):string{
  const trimmed=value.trim();
  if(trimmed.length>=2){
    const first=trimmed[0],last=trimmed[trimmed.length-1];
    if((first==='"' && last==='"') || (first==="'" && last==="'")){
      return trimmed.slice(1,-1).trim();
    }
  }
  return trimmed;
}

function splitPathSuffix(input:string):{path:string;suffix:string}{
  const parenMatch=input.match(/^(.+?)(\s+\(\d+(?:-\d+)?\))$/);
  if(parenMatch)return {path:parenMatch[1].trim(),suffix:parenMatch[2]};
  const hashMatch=input.match(/^(.+?)(#L\d+(?:-L?\d+)?)$/i);
  if(hashMatch)return {path:hashMatch[1].trim(),suffix:hashMatch[2]};
  const colonMatch=input.match(/^(.+?)(:\d+(?:-\d+)?)$/);
  if(colonMatch && !/^[a-zA-Z]$/.test(colonMatch[1])){
    return {path:colonMatch[1].trim(),suffix:colonMatch[2]};
  }
  return {path:input,suffix:''};
}

function looksLikePath(value:string):boolean{
  const clean=unquote(value);
  if(!clean)return false;
  if(/^\/?[a-zA-Z]:[\\/]/.test(clean))return true;
  if(clean.includes('/') || clean.includes('\\'))return true;
  const dot=clean.lastIndexOf('.');
  if(dot>0 && dot<clean.length-1){
    const ext=clean.slice(dot+1).toLowerCase();
    if(KNOWN_FILE_EXTENSIONS.has(ext))return true;
  }
  return false;
}

export function formatCompactFilePath(rawPath:string):{display:string;normalizedPath:string}{
  const trimmed=unquote(rawPath.trim());
  if(!trimmed)return {display:'',normalizedPath:''};
  const {path:pathOnly,suffix}=splitPathSuffix(trimmed);
  const cleanedPath=unquote(pathOnly).replace(/[\\/]+$/,'');
  const normalizedPath=normalizeRepoPath(cleanedPath || pathOnly);
  if(!normalizedPath)return {display:trimmed,normalizedPath:trimmed};

  // Strip leading Windows drive or POSIX root before picking compact tail segments.
  const withoutRoot=normalizedPath
    .replace(/^[a-zA-Z]:\/+/,'')
    .replace(/^\/+/,'');
  const segments=withoutRoot.split('/').filter(Boolean);
  if(segments.length===0){
    return {display:normalizedPath+suffix,normalizedPath:normalizedPath+suffix};
  }
  if(segments.length===1){
    return {display:segments[0]+suffix,normalizedPath:normalizedPath+suffix};
  }
  const fileName=segments[segments.length-1];
  const parent=segments[segments.length-2];
  const twoSegments=parent+'/'+fileName;
  const compact=twoSegments.length<=MAX_COMPACT_TWO_SEGMENT_LENGTH?twoSegments:fileName;
  return {
    display:compact+suffix,
    normalizedPath:normalizedPath+suffix
  };
}

export function simplifyToolName(rawTool:string):string{
  let name=rawTool.trim();
  if(!name)return '';
  name=name.replace(/^(?:default_api:|functions\.|tools\.)/i,'');

  const doubleMcp=name.match(/^mcp__([^_]+(?:_[^_]+)*)__(.+)$/i);
  if(doubleMcp){
    const server=doubleMcp[1];
    const tool=doubleMcp[2];
    if(server.toLowerCase()==='avaloon_board' || tool.toLowerCase().startsWith(server.toLowerCase()+'_')){
      return tool;
    }
    return server+':'+tool;
  }

  if(/^mcp_/i.test(name)){
    const body=name.slice(4);
    for(const server of KNOWN_MULTI_SEGMENT_MCP_SERVERS){
      const prefix=server+'_';
      if(body.toLowerCase().startsWith(prefix) && body.length>prefix.length){
        return body.slice(prefix.length);
      }
    }
    const idx=body.indexOf('_');
    if(idx>0 && idx<body.length-1){
      const server=body.slice(0,idx);
      const tool=body.slice(idx+1);
      if(tool.toLowerCase().startsWith(server.toLowerCase()+'_')){
        return tool;
      }
      return server+':'+tool;
    }
    return body;
  }

  const dotted=name.match(/^([a-zA-Z0-9_-]+)\.([a-zA-Z0-9_-]+)$/);
  if(dotted){
    const [,server,tool]=dotted;
    if(!KNOWN_FILE_EXTENSIONS.has(tool.toLowerCase())){
      if(server.toLowerCase()==='avaloon_board')return tool;
      return server+':'+tool;
    }
  }

  return name;
}

function isToolIdentifier(token:string):boolean{
  if(!token || /[\\/]/.test(token))return false;
  const lower=token.toLowerCase();
  if(lower.startsWith('mcp_') || lower.startsWith('default_api:'))return true;
  if(KNOWN_SINGLE_TOOLS.has(lower))return true;
  const dotted=token.match(/^([a-zA-Z0-9_-]+)\.([a-zA-Z0-9_-]+)$/);
  if(dotted && !KNOWN_FILE_EXTENSIONS.has(dotted[2].toLowerCase()))return true;
  return /^[a-z][a-z0-9]*(?:_[a-z0-9]+)+$/i.test(token);
}

function classifyAndFormatOperation(cmd:TaskCommand):{
  category:OperationCategory;
  title:string;
  detailText:string;
  raw:string;
}{
  const raw=cmd.raw||cmd.label||'';
  const collapsed=raw.replace(/\s+/g,' ').trim();
  if(!collapsed){
    return {category:'command',title:'未命名操作',detailText:'',raw};
  }

  // 1. Explicit File / file-verb prefix, e.g. "File /D:/rust/.worktrees/..."
  const filePrefix=collapsed.match(/^(?:File|(?:Read|View|Edit|Write|Create|Delete)(?:\s+file)?)\s+(.+)$/i);
  if(filePrefix){
    const candidate=filePrefix[1].trim();
    const explicitFile=/^File\s+/i.test(collapsed) || /\s+file\s+/i.test(collapsed);
    if(explicitFile || looksLikePath(candidate)){
      const formatted=formatCompactFilePath(candidate);
      return {
        category:'file',
        title:formatted.display || candidate,
        detailText:formatted.normalizedPath || candidate,
        raw
      };
    }
  }

  // 2. Standalone Windows/worktree path without shell arguments
  if(/^\/?[a-zA-Z]:[\\/]\S+$/.test(collapsed) || /(?:^|\/)\.worktrees\/[^/]+\/[^/]+\/\S+$/i.test(collapsed.replace(/\\/g,'/'))){
    const formatted=formatCompactFilePath(collapsed);
    return {
      category:'file',
      title:formatted.display || collapsed,
      detailText:formatted.normalizedPath || collapsed,
      raw
    };
  }

  // 3. Explicit "Run <tool>" or "Run mcp_..." prefix
  const runMatch=collapsed.match(/^Run\s+(\S+)(?:\s+([\s\S]+))?$/i);
  if(runMatch){
    const toolToken=runMatch[1];
    const rest=runMatch[2]?.trim()||'';
    if(!rest || isToolIdentifier(toolToken)){
      const shortTool=simplifyToolName(toolToken);
      if(rest){
        const argText=looksLikePath(rest)?formatCompactFilePath(rest).display:rest;
        return {
          category:'tool',
          title:shortTool+' '+argText,
          detailText:collapsed,
          raw
        };
      }
      return {
        category:'tool',
        title:shortTool || toolToken,
        detailText:collapsed,
        raw
      };
    }
  }

  // 4. Codex subagent call label
  if(collapsed.startsWith('子代理 ')){
    return {
      category:'tool',
      title:collapsed,
      detailText:collapsed,
      raw
    };
  }

  // 5. Bare tool invocation (e.g. "avaloon_board.board_read", "mcp_avaloon_board_board_read", "grep_search")
  const bareToolMatch=collapsed.match(/^(\S+)(?:\s+([\s\S]+))?$/);
  if(bareToolMatch){
    const token=bareToolMatch[1];
    const rest=bareToolMatch[2]?.trim()||'';
    const lower=token.toLowerCase();
    const allowArgs=lower.startsWith('mcp_') || lower.startsWith('default_api:') || KNOWN_SINGLE_TOOLS.has(lower);
    if((!rest && isToolIdentifier(token)) || (!!rest && allowArgs)){
      const shortTool=simplifyToolName(token);
      if(rest){
        const argText=looksLikePath(rest)?formatCompactFilePath(rest).display:rest;
        return {
          category:'tool',
          title:shortTool+' '+argText,
          detailText:collapsed,
          raw
        };
      }
      return {
        category:'tool',
        title:shortTool || token,
        detailText:collapsed,
        raw
      };
    }
  }

  // 6. Shell command (strip pwsh/cmd/bash wrapper)
  const stripped=stripShellWrapper(collapsed) || cmd.label.trim() || collapsed;
  return {
    category:'command',
    title:stripped,
    detailText:stripped,
    raw
  };
}

export function normalizeTaskOperation(cmd:TaskCommand):NormalizedTaskOperation{
  const state=resolveOperationState(cmd);
  const autoReview=parseAutoReviewMeta(cmd.autoReview);
  const error=cmd.error?.trim()||undefined;
  const hasOutput=!!cmd.output?.trim();
  const isRunning=state==='running';
  const isIssue=state==='failed'
    || state==='declined'
    || !!cmd.failed
    || !!autoReview?.escalated
    || !!error;
  const needsAttention=isIssue || isRunning;
  const collapsible=!needsAttention && state==='success';
  const {category,title,detailText,raw}=classifyAndFormatOperation(cmd);
  const hasExpandableDetail=raw!==title || detailText!==title || title.length>36 || (!!autoReview && !autoReview.escalated);

  return {
    command:cmd,
    key:cmd.key,
    category,
    state,
    title,
    detailText,
    raw,
    hasExpandableDetail,
    hasOutput,
    duration:cmd.duration,
    error,
    autoReview,
    isIssue,
    isRunning,
    needsAttention,
    collapsible
  };
}

function createOperationGroup(items:NormalizedTaskOperation[]):OperationGroupEntry{
  const first=items[0];
  const category=first.category;
  let durationSum=0;
  let hasDuration=false;
  let isIssue=false;
  let isRunning=false;
  let needsAttention=false;
  let hasEscalatedReview=false;
  let hasError=false;

  for(const item of items){
    if(item.duration!=null && Number.isFinite(item.duration)){
      durationSum+=item.duration;
      hasDuration=true;
    }
    if(item.isIssue)isIssue=true;
    if(item.isRunning)isRunning=true;
    if(item.needsAttention)needsAttention=true;
    if(item.autoReview?.escalated)hasEscalatedReview=true;
    if(item.error)hasError=true;
  }

  const single=items.length===1?first:undefined;
  const state:OperationStateKey=single
    ? single.state
    : isIssue
      ? 'failed'
      : isRunning
        ? 'running'
        : 'success';
  const autoReview=single
    ? single.autoReview
    : hasEscalatedReview
      ? (items.find(item=>item.autoReview?.escalated)?.autoReview??null)
      : null;

  return {
    kind:'group',
    // Keep the group key stable as newer operations join at the front.
    key:'group:'+category+':'+items[items.length-1].key,
    category,
    label:items.length===1
      ? CATEGORY_GROUP_LABELS[category]
      : CATEGORY_GROUP_LABELS[category]+' x'+items.length,
    count:items.length,
    state,
    autoReview,
    isIssue,
    isRunning,
    needsAttention,
    hasError,
    totalDuration:hasDuration?durationSum:undefined,
    items
  };
}

export function foldTaskOperations(items:readonly NormalizedTaskOperation[]):OperationDisplayEntry[]{
  const entries:OperationDisplayEntry[]=[];
  let buffer:NormalizedTaskOperation[]=[];

  const flush=()=>{
    if(buffer.length===0)return;
    if(buffer.length===1 && buffer[0].category!=='command'){
      const single=buffer[0];
      entries.push({kind:'item',key:'item:'+single.key,item:single});
    }else{
      entries.push(createOperationGroup(buffer));
    }
    buffer=[];
  };

  for(const item of items){
    if(!item.collapsible){
      flush();
      if(item.category==='command'){
        entries.push(createOperationGroup([item]));
      }else{
        entries.push({kind:'item',key:'item:'+item.key,item});
      }
      continue;
    }
    if(buffer.length>0 && buffer[0].category!==item.category){
      flush();
    }
    buffer.push(item);
  }
  flush();
  return entries;
}

export function formatCategoryBreakdown(counts:OperationCategoryCounts):string{
  const parts:string[]=[];
  if(counts.file>0)parts.push(CATEGORY_SUMMARY_LABELS.file+' '+counts.file);
  if(counts.tool>0)parts.push(CATEGORY_SUMMARY_LABELS.tool+' '+counts.tool);
  if(counts.command>0)parts.push(CATEGORY_SUMMARY_LABELS.command+' '+counts.command);
  return parts.join(' · ');
}

export function summarizeTaskOperations(commands:readonly TaskCommand[]):TaskOperationSummary{
  const items:NormalizedTaskOperation[]=[];
  const attentionEntries:OperationDisplayEntry[]=[];
  const counts:OperationCategoryCounts={file:0,tool:0,command:0};
  let issueCount=0;
  let runningCount=0;

  for(let i=commands.length-1;i>=0;i--){
    const item=normalizeTaskOperation(commands[i]);
    items.push(item);
    counts[item.category]+=1;
    if(item.isIssue)issueCount+=1;
    if(item.isRunning)runningCount+=1;
    if(item.needsAttention){
      attentionEntries.push(
        item.category==='command'
          ? createOperationGroup([item])
          : {kind:'item',key:'item:'+item.key,item}
      );
    }
  }

  const totalCount=items.length;
  const attentionCount=attentionEntries.length;
  const routineCount=totalCount-attentionCount;
  const hasFilterToggle=attentionCount>0 && routineCount>0;
  const defaultFilter:OperationFilterMode=hasFilterToggle && issueCount>0?'attention':'all';
  const attentionFilterLabel=runningCount>0?'需关注':'仅异常';

  return {
    totalCount,
    issueCount,
    runningCount,
    attentionCount,
    routineCount,
    counts,
    breakdownText:formatCategoryBreakdown(counts),
    hasFilterToggle,
    defaultFilter,
    attentionFilterLabel,
    items,
    attentionEntries,
    allEntries:foldTaskOperations(items)
  };
}

export function sliceOperationEntries(
  entries:readonly OperationDisplayEntry[],
  expandedAll:boolean,
  limit:number=DEFAULT_OPERATION_WINDOW
):OperationWindowResult{
  const safeLimit=Math.max(1,Math.floor(limit));
  if(expandedAll || entries.length<=safeLimit){
    return {
      entries:[...entries],
      totalEntries:entries.length,
      hiddenCount:0,
      hiddenAttentionCount:0,
      truncated:false
    };
  }
  const visible=entries.slice(0,safeLimit);
  const hidden=entries.slice(safeLimit);
  let hiddenCount=0;
  let hiddenAttentionCount=0;
  for(const entry of hidden){
    if(entry.kind==='item'){
      hiddenCount+=1;
      if(entry.item.needsAttention)hiddenAttentionCount+=1;
    }else{
      hiddenCount+=entry.count;
      for(const item of entry.items){
        if(item.needsAttention)hiddenAttentionCount+=1;
      }
    }
  }
  return {
    entries:visible,
    totalEntries:entries.length,
    hiddenCount,
    hiddenAttentionCount,
    truncated:true
  };
}
