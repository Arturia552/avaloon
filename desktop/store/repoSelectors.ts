import {isImageFilename} from '../../shared/chat';
import {errorCode,formatAccessError} from '../../shared/request';
import {isTaskWorkspace,taskWorkspace,type TaskSpec} from '../../shared/tasks';
import type {
  BoardAuthorKind,BoardPost,BoardPostAttachment,BoardPostKind,BuildStep,BuildView,CanvasBuildView,ConflictDeliveryPolicy,DeliveryError,ParsedDeliveryError,RepoInfo,RepoMessage,
  RepoMessageAttachment,RepoSnapshot,Requirement,StoreNoticeTone,TaskRow,WorkspaceChangeEntry,WorkspaceChangeStatus
} from './repoTypes';

export const reqStateLabels:Record<string,string>={
  draft:'讨论中',planning:'分析中',ready:'待确认计划',running:'执行中',building:'正在处理候选',
  delivering:'正在交付',delivery_interrupted:'交付中断，需核对工作区',integration_conflict:'整合冲突待处理',artifact_ready:'待审查合并',failed:'需处理',paused:'已暂停',stopped:'已停止',deleting:'清理中',merged:'已合并',applied:'已应用到工作区',completed:'已完成',
  handing_off:'迁移中',handed_off:'已迁移'
};

export const repoGroups=['待你决定','进行中','排队','最近'] as const;

export function repoBasename(root:string){
  return root.split(/[\\/]/).filter(Boolean).at(-1) || '本地仓库';
}

export function parsePlanTasks(plan:string|null|undefined):TaskSpec[]{
  if(!plan)return [];
  try{return (JSON.parse(plan) as {tasks?:TaskSpec[]}).tasks??[];}
  catch{return [];}
}

export function getTaskSpec(task:TaskRow):TaskSpec{
  if(task.spec){
    return isTaskWorkspace(task.spec.workspace)
      ? task.spec
      : {...task.spec,workspace:taskWorkspace(task.spec.workspace)};
  }
  try{
    const parsed=JSON.parse(task.definition) as Partial<TaskSpec>;
    return {
      key:parsed.key||task.plan_key,
      title:parsed.title||'未命名任务',
      delivery:parsed.delivery??'',
      dependsOn:Array.isArray(parsed.dependsOn)?parsed.dependsOn:[],
      paths:Array.isArray(parsed.paths)?parsed.paths:[],
      reusePaths:Array.isArray(parsed.reusePaths)?parsed.reusePaths:[],
      ...(parsed.reuseAttempt!==undefined?{reuseAttempt:parsed.reuseAttempt}:{}),
      ...(Array.isArray(parsed.skills)?{skills:parsed.skills}:{}),
      ...(typeof parsed.canvasSlug==='string' || parsed.canvasSlug===null?{canvasSlug:parsed.canvasSlug}:{}),
      workspace:taskWorkspace(parsed.workspace)
    };
  }catch{
    return {key:task.plan_key,title:'未命名任务',delivery:'',dependsOn:[],paths:[],reusePaths:[],workspace:'worktree'};
  }
}

export function getPlanTasks(req:Pick<Requirement,'plan'|'planTasks'>|null|undefined):TaskSpec[]{
  if(!req)return [];
  if(Array.isArray(req.planTasks))return req.planTasks;
  return parsePlanTasks(req.plan);
}

export function hasDiscussionPlan(req:Pick<Requirement,'plan'|'discussionPlan'>|null|undefined):boolean{
  if(!req)return false;
  if(typeof req.discussionPlan==='boolean')return req.discussionPlan;
  if(!req.plan)return false;
  try{return !!JSON.parse(req.plan)?.discussion;}
  catch{return false;}
}

const emptyAttachments:RepoMessageAttachment[]=[];
const parsedAttachmentCache=new WeakMap<Pick<RepoMessage,'attachments'|'parsedAttachments'>,{raw:string;value:RepoMessageAttachment[]}>();

export function getMessageAttachments(msg:Pick<RepoMessage,'attachments'|'parsedAttachments'>|null|undefined):RepoMessageAttachment[]{
  if(!msg)return emptyAttachments;
  if(Array.isArray(msg.parsedAttachments))return msg.parsedAttachments.length?msg.parsedAttachments:emptyAttachments;
  const raw=msg.attachments;
  if(!raw || raw==='[]')return emptyAttachments;
  const cached=parsedAttachmentCache.get(msg);
  if(cached && cached.raw===raw)return cached.value;
  let value:RepoMessageAttachment[]=emptyAttachments;
  try{
    const parsed=JSON.parse(raw);
    if(Array.isArray(parsed)){
      const filtered=parsed.filter((x):x is RepoMessageAttachment=>typeof x?.path==='string' && typeof x?.name==='string');
      if(filtered.length)value=filtered;
    }
  }catch{
    value=emptyAttachments;
  }
  parsedAttachmentCache.set(msg,{raw,value});
  return value;
}

export function requirementGroup(state:string):(typeof repoGroups)[number]{
  if(['ready','artifact_ready','failed','inspect','paused','integration_conflict','delivery_interrupted'].includes(state))return '待你决定';
  if(isRequirementActive(state))return '进行中';
  if(['waiting','queued'].includes(state))return '排队';
  return '最近';
}

export function isRequirementActive(state:string|undefined):boolean{
  return ['planning','running','building'].includes(state??'');
}

export function requirementStateLabel(req:Pick<Requirement,'state'>|null|undefined){
  if(!req)return '';
  return reqStateLabels[req.state] || req.state;
}

export function isTaskComplete(state:string){
  return state==='artifact_ready';
}

export function isTaskSleeping(state:string|undefined):boolean{
  return state==='sleeping';
}

export function isTaskActive(state:string|undefined):boolean{
  return state==='running' || state==='waiting' || state==='sleeping';
}

export type TaskAction='stop-task'|'wake-task'|'retry'|'new-task-session';
export function isTaskAction(action:string):action is TaskAction{
  return action==='stop-task' || action==='wake-task' || action==='retry' || action==='new-task-session';
}

export function canWakeSleepingTask(
  task:Pick<TaskRow,'enabled'|'state'>|null|undefined,
  req:Pick<Requirement,'state'|'executionState'|'handoffToPc'>|null|undefined
):boolean{
  if(!task || !task.enabled || task.state!=='sleeping')return false;
  if(!req || isRequirementHandedOff(req))return false;
  const exec=req.executionState??req.state;
  return exec!=='merged' && exec!=='applied';
}

function directTaskReady(
  task:TaskRow|null|undefined,
  req:Pick<Requirement,'state'|'executionState'|'handoffToPc'>|null|undefined
):boolean{
  if(!canCommitDirectTask(task) || !req || isRequirementHandedOff(req))return false;
  const exec=req.executionState??req.state;
  return !['merged','applied','building','delivering','delivery_interrupted','deleting','handing_off','handed_off'].includes(exec);
}

export function directTaskPaths(task:TaskRow){
  const paths=task.view?.directSafety?.paths;
  return paths?.length?paths:task.view?.changedFiles.map(file=>file.repoPath || file.path)??[];
}

export function canRollbackDirectTask(
  task:TaskRow|null|undefined,
  req:Pick<Requirement,'state'|'executionState'|'handoffToPc'>|null|undefined
):boolean{
  return !!task?.view?.directSafety?.canRollback && directTaskReady(task,req) && directTaskPaths(task).length>0;
}

export function canPromoteDirectTask(
  task:TaskRow|null|undefined,
  req:Pick<Requirement,'state'|'executionState'|'handoffToPc'>|null|undefined
):boolean{
  const safety=task?.view?.directSafety;
  return !!safety?.canPromote && !safety.promoted && directTaskReady(task,req)
    && (req?.executionState??req?.state)!=='running' && req?.state!=='planning' && req?.state!=='ready';
}

export function canCommitDirectTask(task:TaskRow|null|undefined){
  const safety=task?.view?.directSafety;
  return !!task?.enabled && !!task.current_attempt && isTaskComplete(task.state)
    && !!safety && !safety.rolledBack && safety.changedCount>0;
}

function enabledTasksForRequirement(req:Requirement,tasks:readonly TaskRow[]):TaskRow[]{
  return tasks.filter(t=>t.requirement===req.id && !!t.enabled);
}

function allEnabledTasksComplete(req:Requirement,tasks:readonly TaskRow[]){
  const enabled=enabledTasksForRequirement(req,tasks);
  return enabled.length>0 && enabled.every(t=>isTaskComplete(t.state));
}

export function canResumeRequirement(req:Requirement|undefined,tasks:readonly TaskRow[]=[]){
  if(!req || req.question?.mergeCandidate || req.canResume===false)return false;
  if(req.state!=='paused' && req.state!=='stopped')return false;
  return req.canResume??!tasks.some(t=>t.requirement===req.id && t.enabled && t.state==='resume_failed');
}

export function taskSummary(task:TaskRow,timeline:()=>RepoSnapshot['timeline']|undefined){
  return task.view?.summary??timeline()?.findLast(row=>row.task===task.id && row.requirement===task.requirement
    && (!task.current_attempt || row.attempt===task.current_attempt)
    && row.event.kind==='summary' && !!row.event.text)?.event.text?.trim()??'';
}

export const DELIVERY_CONFLICT_CODE='ERR_DELIVERY_CONFLICT';
export const DELIVERY_CONFLICT_MARKER='[ERR_DELIVERY_CONFLICT] ';
export const DIRECT_ROLLBACK_CONFLICT_CODE='ERR_DIRECT_ROLLBACK_CONFLICT';
export const DIRECT_ROLLBACK_CONFLICT_MARKER='[ERR_DIRECT_ROLLBACK_CONFLICT] ';

export type DirectRollbackConflict={
  code:string;
  conflicts:string[];
  detail:string;
};

type StructuredDeliveryPayload={
  code?:string;
  conflicts?:string[];
  detail?:string;
};

const deliveryConflictHint='主仓库工作区未改动。请先提交、搁置 (git stash) 或还原冲突文件的本地改动，再重试。';

function dedupeConflictPaths(list:readonly unknown[]):string[]{
  const seen=new Set<string>();
  const out:string[]=[];
  for(const item of list){
    if(typeof item!=='string')continue;
    const path=item.trim();
    if(path && !seen.has(path)){
      seen.add(path);
      out.push(path);
    }
  }
  return out;
}

function parseStructuredConflictJson(text:string,expectedCode:string):StructuredDeliveryPayload|null{
  try{
    const parsed=JSON.parse(text) as {code?:unknown;conflicts?:unknown;detail?:unknown};
    if(!parsed || typeof parsed!=='object' || Array.isArray(parsed))return null;
    const hasCode=parsed.code===expectedCode;
    const hasConflicts=Array.isArray(parsed.conflicts);
    if(!hasCode && !hasConflicts)return null;
    return {
      code:expectedCode,
      ...(hasConflicts?{conflicts:dedupeConflictPaths(parsed.conflicts as unknown[])}:{}),
      ...(typeof parsed.detail==='string'?{detail:parsed.detail.trim()}:{})
    };
  }catch{
    return null;
  }
}

function parseStructuredConflictFromText(
  raw:string,
  expectedCode:string,
  marker:string
):StructuredDeliveryPayload|null{
  const clean=raw.replace(/^Error:\s*/,'').trim();
  if(!clean)return null;
  if(clean.startsWith('{')){
    const parsed=parseStructuredConflictJson(clean,expectedCode);
    if(parsed)return parsed;
  }
  for(const line of clean.split(/\r?\n/)){
    const trimmed=line.trim();
    if(trimmed.startsWith(marker)){
      const parsed=parseStructuredConflictJson(trimmed.slice(marker.length).trim(),expectedCode);
      if(parsed)return parsed;
    }
  }
  return null;
}

function stripStructuredConflictMarker(clean:string):string{
  return clean
    .split(/\r?\n/)
    .filter(line=>!line.trim().startsWith(DELIVERY_CONFLICT_MARKER))
    .join('\n')
    .trim();
}

export function extractStructuredDeliveryConflict(
  error:unknown,
  raw?:string
):StructuredDeliveryPayload|null{
  const obj=error && typeof error==='object'?error as {code?:unknown;conflicts?:unknown;detail?:unknown}:null;
  const code=errorCode(error);
  const directConflicts=obj && Array.isArray(obj.conflicts)?dedupeConflictPaths(obj.conflicts):undefined;
  const directDetail=obj && typeof obj.detail==='string'?obj.detail.trim():undefined;
  const text=raw??(error!==undefined?formatAccessError(error):'');
  const embedded=text?parseStructuredConflictFromText(text,DELIVERY_CONFLICT_CODE,DELIVERY_CONFLICT_MARKER):null;

  const resolvedCode=code || embedded?.code;
  const isConflict=resolvedCode===DELIVERY_CONFLICT_CODE || embedded!==null
    || (resolvedCode===undefined && directConflicts!==undefined);
  if(!isConflict)return null;
  return {
    code:DELIVERY_CONFLICT_CODE,
    ...(directConflicts!==undefined
      ? {conflicts:directConflicts}
      : embedded?.conflicts!==undefined
        ? {conflicts:embedded.conflicts}
        : {}),
    ...(directDetail!==undefined
      ? {detail:directDetail}
      : embedded?.detail!==undefined
        ? {detail:embedded.detail}
        : {})
  };
}

export function extractDirectRollbackConflict(
  error:unknown,
  raw?:string
):DirectRollbackConflict|null{
  const text=raw??(error!==undefined?formatAccessError(error):'');
  const parsed=text?parseStructuredConflictFromText(text,DIRECT_ROLLBACK_CONFLICT_CODE,DIRECT_ROLLBACK_CONFLICT_MARKER):null;
  if(parsed){
    return {
      code:DIRECT_ROLLBACK_CONFLICT_CODE,
      conflicts:parsed.conflicts??[],
      detail:parsed.detail??''
    };
  }
  if(errorCode(error)===DIRECT_ROLLBACK_CONFLICT_CODE){
    const obj=error && typeof error==='object'?error as {conflicts?:unknown;detail?:unknown}:null;
    const clean=text.replace(/^Error:\s*/,'').trim();
    return {
      code:DIRECT_ROLLBACK_CONFLICT_CODE,
      conflicts:obj && Array.isArray(obj.conflicts)?dedupeConflictPaths(obj.conflicts):[],
      detail:obj && typeof obj.detail==='string'?obj.detail.trim():clean
    };
  }
  return null;
}

export function createDeliveryError(
  requirement:string,
  action:string,
  error:unknown,
  raw?:string
):DeliveryError{
  const text=raw??formatAccessError(error);
  const code=errorCode(error);
  const structured=extractStructuredDeliveryConflict(error,text);
  const resolvedCode=structured?.code??code;
  return {
    requirement,
    action,
    raw:text,
    ...(resolvedCode?{code:resolvedCode}:{}),
    ...(structured?.conflicts!==undefined?{conflicts:structured.conflicts}:{}),
    ...(structured?.detail!==undefined?{detail:structured.detail}:{})
  };
}

export function parseDeliveryError(
  action:string,
  raw:string,
  structured?:Pick<DeliveryError,'code'|'conflicts'|'detail'>
):ParsedDeliveryError{
  const clean=raw.replace(/^Error:\s*/,'').trim();
  const actionLabel=action==='simplify'?'简化候选':action==='test-and-merge'?'验证并合并':action==='skip-test-and-merge'?'跳过验证并合并':action==='merge'?'合并到分支':action==='rebase'?'基于最新提交重建':'处理冲突';
  const info=extractStructuredDeliveryConflict(structured,clean);
  if(info){
    const conflicts=info.conflicts??[];
    const title=conflicts.length>0
      ? `${actionLabel}失败：${conflicts.length} 个文件与本地改动冲突`
      : `${actionLabel}失败：补丁与当前本地改动冲突`;
    return {
      title,
      conflicts,
      hint:deliveryConflictHint,
      detail:info.detail!==undefined?info.detail:stripStructuredConflictMarker(clean)
    };
  }
  const conflicts:string[]=[];
  const seen=new Set<string>();
  const add=(p:string)=>{
    const path=p.trim().replace(/^['"]|['"]$/g,'');
    if(path && !seen.has(path)){seen.add(path);conflicts.push(path);}
  };
  for(const line of clean.split(/\r?\n/)){
    const m1=line.match(/Applied patch to ['"](.+?)['"] with conflicts/i);
    if(m1){add(m1[1]);continue;}
    const m2=line.match(/^U\s+(.+)$/);
    if(m2){add(m2[1]);continue;}
    const m3=line.match(/^error:\s+patch failed:\s+(.+?):\d+/i);
    if(m3){add(m3[1]);continue;}
    const m4=line.match(/^error:\s+(.+?):\s+(?:patch does not apply|already exists in working directory|does not exist in index)/i);
    if(m4){add(m4[1]);continue;}
  }
  const lines=clean.split(/\r?\n/).map(s=>s.trim()).filter(Boolean);
  const first=lines[0]||clean;
  const isShort=lines.length===1 && first.length<=96;
  return {
    title:isShort?`${actionLabel}失败：${first}`:`${actionLabel}失败`,
    conflicts,
    hint:action==='merge'?'请确认主仓库位于目标分支最新提交，且无未提交改动，再重试。':'',
    detail:isShort?'':clean
  };
}

export function isRequirementHandedOff(req:Pick<Requirement,'state'|'handoffToPc'>|null|undefined):boolean{
  return !!req && (req.state==='handed_off' || req.state==='handing_off' || !!req.handoffToPc);
}

export function reviewBlocksMerge(req:Requirement|undefined){
  const review=req?.candidateReview;
  return review?.status==='running' || review?.submission?.status==='pending';
}

export function canSimplifyCandidate(req:Requirement|undefined){
  return !!req?.candidate
    && !isRequirementHandedOff(req)
    && req.state==='artifact_ready'
    && (req.executionState??req.state)==='artifact_ready'
    && !req.plan
    && !req.question
    && req.candidateReview?.submission?.status!=='pending';
}

export function canReviewCandidate(req:Requirement|undefined){
  return !!req?.candidate
    && !isRequirementHandedOff(req)
    && req.state==='artifact_ready'
    && (req.executionState??req.state)==='artifact_ready'
    && !req.plan
    && !req.question
    && req.candidateReview?.status!=='running'
    && req.candidateReview?.submission?.status!=='pending';
}

export function visibleCandidateReview(req:Requirement|undefined){
  if(!req?.candidateReview)return null;
  const review=req.candidateReview;
  const exec=req.executionState??req.state;
  if(review.status==='running' && exec==='building')return null;
  if(review.status==='failed'){
    if(exec==='building' || exec==='delivering')return null;
    const error=review.error?.trim();
    if(error==='候选审查已停止' || error==='候选审查已取消')return null;
  }
  return review;
}

export function shouldDemoteCandidateDelivery(req:Requirement|undefined,selectionVisible:boolean):boolean{
  const review=req?.candidateReview;
  if(!review)return false;
  if(reviewBlocksMerge(req) || review.submission?.status==='failed')return true;
  return selectionVisible && review.status==='succeeded' && review.findings.length>0 && !review.submission;
}

export function candidateReviewLabel(review:NonNullable<Requirement['candidateReview']>){
  if(review.status==='running')return '候选审查中';
  if(review.status==='failed')return '候选审查失败';
  return review.findings.length?'AI 审查给出 '+review.findings.length+' 项建议':'审查完成，未发现问题';
}

export function conflictDeliveryPolicyOf(req:Pick<Requirement,'conflictDeliveryPolicy'>|null|undefined):ConflictDeliveryPolicy{
  return req?.conflictDeliveryPolicy==='auto'?'auto':'manual';
}

export function skipModuleVerificationOf(
  req:Pick<Requirement,'skipModuleVerification'|'skipVerification'>|null|undefined
):boolean{
  return Boolean(req?.skipModuleVerification??req?.skipVerification);
}

export function skipFullVerificationOf(
  req:Pick<Requirement,'skipFullVerification'|'skipVerification'>|null|undefined
):boolean{
  return Boolean(req?.skipFullVerification??req?.skipVerification);
}

const PLACEHOLDER_SESSION_GOALS=new Set(['新仓库会话','未命名会话']);
const PORCELAIN_PREFIX_RE=/^[ MTADRCU?!]{2} /;

function normalizeWorkspacePath(raw:string):string{
  return raw.trim().replace(/\\/g,'/').replace(/^\.\//,'');
}

function trimTrailingSlashes(path:string):string{
  return path.replace(/\/+$/,'');
}

function workspacePathMatchesScope(filePath:string,scopePath:string):boolean{
  const file=trimTrailingSlashes(normalizeWorkspacePath(filePath));
  const scope=trimTrailingSlashes(normalizeWorkspacePath(scopePath));
  if(!file)return false;
  if(!scope || scope==='.')return true;
  return file===scope || file.startsWith(scope+'/') || scope.startsWith(file+'/');
}

function normalizeWorkspaceChangeStatus(raw:string):WorkspaceChangeStatus{
  const trimmed=raw.trim();
  if(!trimmed)return 'M';
  if(raw==='??' || trimmed==='?')return '?';
  if(raw.includes('U') || raw==='AA' || raw==='DD')return 'U';
  if(raw.includes('R'))return 'R';
  if(raw.includes('C'))return 'C';
  if(raw.includes('A'))return 'A';
  if(raw.includes('D'))return 'D';
  return 'M';
}

export function parseWorkspaceChanges(repo:RepoInfo|null|undefined):WorkspaceChangeEntry[]{
  if(!repo)return [];
  const entries:WorkspaceChangeEntry[]=[];
  const seen=new Set<string>();
  const pushEntry=(entry:WorkspaceChangeEntry)=>{
    const path=entry.path.replace(/\\/g,'/').trim();
    if(!path || seen.has(path))return;
    seen.add(path);
    const orig=entry.origPath?entry.origPath.replace(/\\/g,'/').trim():null;
    entries.push({
      status:normalizeWorkspaceChangeStatus(entry.status),
      ...(entry.staged!==undefined?{staged:entry.staged}:{}),
      ...(entry.unstaged!==undefined?{unstaged:entry.unstaged}:{}),
      path,
      origPath:orig || null
    });
  };

  if(Array.isArray(repo.changeEntries) && (repo.changeEntries.length>0 || repo.changes.length===0)){
    for(const item of repo.changeEntries){
      if(!item || typeof item.path!=='string')continue;
      pushEntry({
        status:normalizeWorkspaceChangeStatus(typeof item.status==='string'?item.status:'M'),
        ...(typeof item.staged==='boolean'?{staged:item.staged}:{}),
        ...(typeof item.unstaged==='boolean'?{unstaged:item.unstaged}:{}),
        path:item.path,
        origPath:typeof item.origPath==='string'?item.origPath:null
      });
    }
    return entries;
  }

  const rawList=Array.isArray(repo.changes)?repo.changes:[];
  for(let i=0;i<rawList.length;i++){
    const raw=rawList[i];
    if(typeof raw!=='string' || !raw)continue;
    if(raw.length>=4 && PORCELAIN_PREFIX_RE.test(raw)){
      const xy=raw.slice(0,2);
      const rest=raw.slice(3).replace(/\\/g,'/').trim();
      if(!rest)continue;
      let path=rest;
      let origPath:string|null=null;
      if(xy.includes('R') || xy.includes('C')){
        const arrow=rest.indexOf(' -> ');
        if(arrow>0){
          origPath=rest.slice(0,arrow).trim() || null;
          path=rest.slice(arrow+4).trim();
        }else if(i+1<rawList.length && typeof rawList[i+1]==='string' && rawList[i+1] && !PORCELAIN_PREFIX_RE.test(rawList[i+1])){
          origPath=rawList[++i].replace(/\\/g,'/').trim() || null;
        }
      }
      const untracked=xy==='??';
      pushEntry({
        status:normalizeWorkspaceChangeStatus(xy),
        staged:!untracked && xy[0]!==' ' && xy[0]!=='!',
        unstaged:untracked || (xy[1]!==' ' && xy[1]!=='!'),
        path,
        origPath
      });
    }else{
      pushEntry({status:'M',staged:false,unstaged:true,path:raw,origPath:null});
    }
  }
  return entries;
}

export function matchWorkspacePaths(
  entries:readonly WorkspaceChangeEntry[],
  scopePaths:readonly string[]
):string[]{
  const scopes=scopePaths.map(normalizeWorkspacePath).filter(Boolean);
  if(!entries.length || !scopes.length)return [];
  const matched:string[]=[];
  for(const entry of entries){
    const hit=scopes.some(scope=>
      workspacePathMatchesScope(entry.path,scope)
      || (!!entry.origPath && workspacePathMatchesScope(entry.origPath,scope))
    );
    if(hit)matched.push(entry.path);
  }
  return matched;
}

export function taskWorkspaceEntries(entries:readonly WorkspaceChangeEntry[],paths:readonly string[]){
  const scope=new Set(paths.map(normalizeWorkspacePath).filter(Boolean));
  const matched:WorkspaceChangeEntry[]=[];
  for(const entry of entries){
    if(entry.status==='?' && entry.path.endsWith('/')){
      // Git groups untracked files by directory. Keep only concrete task paths.
      for(const path of scope){
        if(path.startsWith(entry.path) && !path.endsWith('/'))matched.push({...entry,path});
      }
    }else if(scope.has(entry.path) || (entry.origPath && scope.has(entry.origPath))){
      matched.push(entry);
    }
  }
  return matched;
}

export function workspaceEntryPaths(entries:readonly WorkspaceChangeEntry[]){
  return entries.flatMap(item=>item.origPath?[item.path,item.origPath]:[item.path]);
}

export function defaultWorkspaceCommitMessage(
  req:Pick<Requirement,'goal'>|null|undefined,
  tasks:readonly TaskRow[]|null|undefined,
  repo:RepoInfo|null|undefined,
  selectedPaths?:readonly string[]
):string{
  const entries=parseWorkspaceChanges(repo);
  const targetPaths=selectedPaths && selectedPaths.length>0
    ? selectedPaths.map(normalizeWorkspacePath).filter(Boolean)
    : entries.flatMap(entry=>entry.origPath?[entry.path,entry.origPath]:[entry.path]);

  const directMatches=(tasks??[])
    .map((task,index)=>({task,index}))
    .filter(({task})=>{
      if(!task.enabled || task.state!=='artifact_ready')return false;
      const spec=getTaskSpec(task);
      if(taskWorkspace(spec.workspace)!=='direct')return false;
      if(task.view?.directSafety?.rolledBack)return false;
      if(!targetPaths.length)return true;
      const taskScopes=[
        ...(task.view?.directSafety?.paths??[]),
        ...(task.view?.changedFiles??[]).map(f=>f.repoPath || f.path),
        ...spec.paths
      ].map(normalizeWorkspacePath).filter(Boolean);
      if(!taskScopes.length)return false;
      return targetPaths.some(dirty=>taskScopes.some(scope=>workspacePathMatchesScope(dirty,scope)));
    })
    .sort((a,b)=>{
      const endDiff=(b.task.view?.endedAt??0)-(a.task.view?.endedAt??0);
      if(endDiff!==0)return endDiff;
      if(b.task.ordinal!==a.task.ordinal)return b.task.ordinal-a.task.ordinal;
      return b.index-a.index;
    });

  const seenTitles=new Set<string>();
  const titles:string[]=[];
  for(const {task} of directMatches){
    const title=getTaskSpec(task).title.trim();
    if(title && !seenTitles.has(title)){
      seenTitles.add(title);
      titles.push(title);
    }
  }
  if(titles.length===1)return titles[0];
  if(titles.length>1){
    const goal=req?.goal?.trim()??'';
    const header=goal && !PLACEHOLDER_SESSION_GOALS.has(goal)?goal:titles[0];
    return `${header}\n\n${titles.map(title=>`- ${title}`).join('\n')}`;
  }
  const goal=req?.goal?.trim()??'';
  return goal && !PLACEHOLDER_SESSION_GOALS.has(goal)?goal:'';
}

export function uncommittedChangesHint(repo:RepoInfo|null):string{
  const count=parseWorkspaceChanges(repo).length;
  return count?`工作区有 ${count} 项未提交改动。可直接提交本地改动，或处理后刷新工作区再合并。`:'';
}

export function selectCanvasBuildView(
  req:Pick<Requirement,'canvasBuildViews'>|null|undefined,
  target?:{canvasId?:string|null;canvasSlug?:string|null}|null
):CanvasBuildView|null{
  const views=req?.canvasBuildViews;
  if(!Array.isArray(views) || !views.length)return null;
  const id=target?.canvasId?.trim() || '';
  const slug=target?.canvasSlug?.trim() || '';
  if(id){
    const byId=views.find(v=>v.canvasId===id);
    if(byId)return byId;
  }
  if(slug){
    const bySlug=views.find(v=>v.canvasSlug===slug);
    if(bySlug)return bySlug;
  }
  if(!id && !slug)return views[0]??null;
  return views.find(v=>!v.canvasId && !v.canvasSlug)??null;
}

export function selectBuildView(req:Requirement|undefined,timeline:RepoSnapshot['timeline']|undefined):BuildView|null{
  if(req?.buildView)return req.buildView;
  if(!req || !timeline)return null;
  const state=req.executionState??req.state;
  if(!req.candidate && !req.candidateRun && !['building','delivering','failed','integration_conflict'].includes(state))return null;
  const builds=timeline.filter(row=>row.requirement===req.id && !row.task &&
    (row.attempt?.startsWith('build:') || (!!req.candidate && row.attempt===req.candidate))).sort((a,b)=>a.id-b.id);
  const attempt=req.candidateRun?'build:'+req.candidateRun:builds.at(-1)?.attempt;
  if(!attempt)return null;
  const rows=builds.filter(row=>row.attempt===attempt);
  const latest=rows.at(-1);
  if(!latest)return null;
  const steps:BuildStep[]=[];
  for(const {id,at,event:ev} of rows){
    const last=steps.at(-1);
    const {phase,targetBranch,source,paths,round,current,total,reason,next,status,command,exit}=ev;
    const step={id,at,eventKind:ev.kind,phase,targetBranch,source,paths:Array.isArray(paths)?paths:undefined,round,current,total,reason,next,
      status,command,exit,duration:ev.duration??undefined};
    if((ev.kind==='stage' || ev.kind==='delivery_reason') && ev.text){
      if(!phase && last?.text===ev.text && last.duration==null)continue;
      if(phase==='integrate_target' && last?.phase===phase && last.reason && !reason){
        last.source=source??last.source;
        last.targetBranch=targetBranch??last.targetBranch;
        continue;
      }
      if(phase==='merge_correct' && last?.phase==='merge_rejected')step.reason??=last.reason;
      steps.push({...step,text:ev.text,kind:'stage'});
    }else if(ev.kind==='merge_rejected' || ev.kind==='integration_conflict' || ev.kind==='conflict_resolved'){
      steps.push({...step,phase:phase??ev.kind,kind:'stage',text:ev.text ||
        (ev.kind==='conflict_resolved'?'已解决冲突':ev.kind==='merge_rejected'?'冲突解决未通过':'整合冲突待处理')});
    }else if(ev.kind==='delivery_finished' && (phase==='delivered' || ev.state==='merged' || ev.state==='applied')){
      steps.push({...step,phase:'delivered',kind:'stage',text:'已交付'});
    }else if((ev.kind==='verification_phase' || ev.kind==='verification_decision') && ev.text){
      steps.push({...step,text:ev.text,kind:'note'});
    }else if(ev.kind==='verification'){
      const failed=status==='failed';
      const text=failed?'候选验证失败':status==='passed'?'候选验证通过':status==='unverified'?'候选尚未验证':'';
      if(!text)continue;
      const completion=status==='passed'?'候选合成完成':'候选合成完成，尚未验证';
      if(!failed && last?.kind==='stage' && (last.phase==='candidate_ready' || (!last.phase && last.text===completion))){
        Object.assign(last,{status,command,eventKind:ev.kind});
        continue;
      }
      steps.push({...step,text,kind:'note',command:failed?ev.failedCommand || command:command,
        exit:failed && ev.exitCode!==undefined?ev.exitCode:exit});
    }else if(ev.kind==='error' && ev.error){
      steps.push({...step,text:ev.error,kind:'note'});
    }
  }
  if(state==='failed' && !req.candidate && !req.candidateRun){
    const last=steps.at(-1);
    if(last?.eventKind!=='error' || last.text!==req.error)return null;
  }
  const {kind,text,command,exit}=latest.event;
  const stage=steps.findLast(step=>step.kind==='stage');
  return {startedAt:rows[0].at,lastEvent:{at:latest.at,kind,text,command,exit},stage:stage?.text??null,steps,
    phase:stage?.phase,targetBranch:stage?.targetBranch || req.branch,source:stage?.source,paths:stage?.paths,
    round:stage?.round,current:stage?.current,total:stage?.total,reason:stage?.reason,next:stage?.next};
}

export function buildStepTitle(step:BuildStep){
  const {phase,text,round,current,total,command}=step;
  if(phase==='verify'){
    const label=step.kind==='stage' && command?'正在验证候选':text;
    return round?label+' (第 '+round+' 次重试)':label;
  }
  if(step.kind!=='stage')return text;
  const correction=round?' (第 '+round+' 次纠正)':'';
  switch(phase){
    case 'candidate_build':return current && total && !text.includes(current+'/'+total)?text+' '+current+'/'+total:text;
    case 'delivery_queue':return '等待交付';
    case 'delivery_start':return '准备交付候选';
    case 'integrate_target':return step.source==='rebase'?'基于目标分支重建候选':step.reason?'重新整合候选与目标分支':'预整合候选与目标分支';
    case 'merge_resolve':return '解决合并冲突';
    case 'merge_validate':return '本地校验冲突解决结果'+correction;
    case 'merge_review':return '协调员复核冲突解决结果'+correction;
    case 'merge_correct':return round?'第 '+round+' 次纠正冲突解决结果':text;
    case 'merge_rejected':return text+correction;
    case 'verify_retry':return round?'准备第 '+round+' 次重试验证':text;
    case 'await_write':return '等待写入目标分支';
    case 'manual_confirm':return '等待人工确认交付';
    case 'delivered':return '已交付';
    default:return command && text==='正在验证候选：'+command?'正在验证候选':text;
  }
}

export type DeliveryBlocker=
  |'no_branch'
  |'branch_mismatch'
  |'workspace_conflict'
  |'workspace_dirty'
  |'review_running'
  |'review_submitting'
  |null;

export type DeliveryGuidance={
  primary:'merge'|null;
  reason:string;
  blocker:DeliveryBlocker;
  diverged:boolean;
};

export function deliveryGuidance(req:Requirement|undefined,repo:RepoInfo|null):DeliveryGuidance{
  if(!req?.candidate || isRequirementHandedOff(req) || req.state!=='artifact_ready' || (req.executionState??req.state)!=='artifact_ready' || !repo){
    return {primary:null,reason:'',blocker:null,diverged:false};
  }
  if(!req.branch){
    return {primary:null,reason:'未关联目标分支，无法合并',blocker:'no_branch',diverged:false};
  }
  if(repo.branch!==req.branch){
    const reason=repo.branch
      ? `当前位于 ${repo.branch}，切换回 ${req.branch} 后可合并。`
      : `请切换到目标分支 ${req.branch}。`;
    return {primary:null,reason,blocker:'branch_mismatch',diverged:false};
  }
  const diverged=!!repo.head && !!req.base && repo.head!==req.base;
  const changes=parseWorkspaceChanges(repo);
  const conflictCount=changes.filter(entry=>entry.status==='U').length;
  if(conflictCount>0){
    return {
      primary:null,
      reason:`请先解决 ${conflictCount} 个未合并冲突文件，再刷新工作区。`,
      blocker:'workspace_conflict',
      diverged
    };
  }
  if(changes.length>0){
    return {
      primary:null,
      reason:'请先提交本地改动，或处理后刷新工作区。',
      blocker:'workspace_dirty',
      diverged
    };
  }
  const review=req.candidateReview;
  if(review?.submission?.status==='pending'){
    return {primary:null,reason:'',blocker:'review_submitting',diverged};
  }
  if(review?.status==='running'){
    return {primary:null,reason:'',blocker:'review_running',diverged};
  }
  return {
    primary:'merge',
    reason:diverged?'目标分支已更新，合并时自动整合。':'',
    blocker:null,
    diverged
  };
}

export function isAwaitingMergeCommand(req:Requirement|undefined):boolean{
  if(!req || isRequirementHandedOff(req))return false;
  const exec=req.executionState??req.state;
  const q=req.question;
  return req.state==='paused'
    && exec==='paused'
    && !req.plan
    && !!req.candidate
    && !!q?.mergeCandidate
    && q.mergeCandidate===req.candidate
    && (q.rev==null || q.rev===req.rev);
}

const candidateConflictError=/^(?:候选合并(?:失败|冲突)|解决合并冲突失败|已达冲突解决上限|冲突(?:文件|解决)|请显式暂存已解决的冲突文件)|CONFLICT/i;

export function hasCandidateConflict(req:Requirement|undefined,tasks?:readonly TaskRow[]):boolean{
  void tasks;
  if(!req || isRequirementHandedOff(req))return false;
  const exec=req.executionState??req.state;
  if(req.state==='integration_conflict' && exec==='integration_conflict')return true;
  if(req.state!=='failed' || exec!=='failed' || req.candidate)return false;
  return !!req.error && candidateConflictError.test(req.error);
}

export function hasCandidateSynthesisFailure(req:Requirement|undefined,tasks:readonly TaskRow[]=[]):boolean{
  if(!req || isRequirementHandedOff(req) || !!req.candidate)return false;
  const exec=req.executionState??req.state;
  if(req.state!=='failed' || exec!=='failed')return false;
  if(hasCandidateConflict(req,tasks))return false;
  const enabled=enabledTasksForRequirement(req,tasks);
  return enabled.length>0?enabled.every(t=>isTaskComplete(t.state)):!!req.buildView;
}

const verifyCandidateStates=new Set(['failed','stopped','paused','delivery_interrupted']);

export function canRebaseCandidate(req:Requirement|undefined,repo:RepoInfo|null):boolean{
  if(!req?.candidate || isRequirementHandedOff(req) || !repo)return false;
  const exec=req.executionState??req.state;
  if((req.state!=='artifact_ready' && req.state!=='failed') || exec!==req.state)return false;
  if(req.plan || req.question || reviewBlocksMerge(req))return false;
  return !!req.branch && repo.branch===req.branch && !!repo.head && !!req.base && repo.head!==req.base;
}

export function canVerifyCandidate(req:Requirement|undefined):boolean{
  if(!req?.candidate || isRequirementHandedOff(req) || isAwaitingMergeCommand(req))return false;
  const exec=req.executionState??req.state;
  if(req.plan || !verifyCandidateStates.has(req.state) || !verifyCandidateStates.has(exec))return false;
  return !reviewBlocksMerge(req);
}

export function candidateOwnsSessionError(req:Requirement|undefined,tasks:readonly TaskRow[]=[]):boolean{
  if(!req || !req.error?.trim() || isRequirementHandedOff(req))return false;
  const exec=req.executionState??req.state;
  if(req.state==='planning' || req.state==='ready' || req.state==='deleting' || exec==='deleting')return false;
  if(exec==='building' || exec==='delivering' || exec==='merged' || exec==='applied')return false;
  return hasCandidateConflict(req,tasks)
    || hasCandidateSynthesisFailure(req,tasks)
    || (req.state==='failed' && exec==='failed' && !!req.candidate)
    || req.state==='delivery_interrupted'
    || exec==='delivery_interrupted'
    || (req.state==='artifact_ready' && exec==='artifact_ready' && !!req.candidate);
}

export function canResumeCandidate(req:Requirement|undefined,tasks:readonly TaskRow[]=[]):boolean{
  if(!req || isRequirementHandedOff(req) || isAwaitingMergeCommand(req))return false;
  const exec=req.executionState??req.state;
  if((req.state!=='stopped' && req.state!=='paused') || (exec!=='stopped' && exec!=='paused'))return false;
  return canResumeRequirement(req,tasks)
    && (!!req.candidate || allEnabledTasksComplete(req,tasks));
}

const candidateVisibleStates=new Set([
  'building','delivering','delivery_interrupted','integration_conflict','merged','applied'
]);

export function shouldShowCandidate(req:Requirement|undefined,tasks:readonly TaskRow[]=[]):boolean{
  if(!req)return false;
  const exec=req.executionState??req.state;
  if(req.state==='deleting' || exec==='deleting')return false;
  return candidateVisibleStates.has(exec)
    || candidateVisibleStates.has(req.state)
    || !!req.candidate
    || isAwaitingMergeCommand(req)
    || hasCandidateConflict(req,tasks)
    || hasCandidateSynthesisFailure(req,tasks)
    || canResumeCandidate(req,tasks);
}

const inspectorAutoOpenStates=new Set([
  'running','pausing','building','delivering','delivery_interrupted','integration_conflict','artifact_ready','merged','applied','completed'
]);

export function shouldAutoOpenInspector(snap:RepoSnapshot|null|undefined,rid:string):boolean{
  if(!snap || !rid)return false;
  const req=snap.requirements.find(r=>r.id===rid);
  if(!req)return false;
  if(req.candidate || hasCandidateConflict(req))return true;
  if(snap.tasks.some(t=>t.requirement===rid))return true;
  if((snap.boardPosts??[]).some(p=>p.requirement===rid))return true;
  const exec=req.executionState??req.state;
  return inspectorAutoOpenStates.has(req.state) || inspectorAutoOpenStates.has(exec);
}

export type BoardFilterKind='all'|'contract'|'alert'|'handoff'|'visual';

const emptyBoardAttachments:BoardPostAttachment[]=[];

export function getBoardPostAttachments(
  post:Pick<BoardPost,'attachments'>|null|undefined
):BoardPostAttachment[]{
  const list=post?.attachments;
  if(!Array.isArray(list) || !list.length)return emptyBoardAttachments;
  const valid=list.filter((item):item is BoardPostAttachment=>
    !!item && typeof item.path==='string' && item.path.length>0 && typeof item.name==='string'
  );
  return valid.length?valid:emptyBoardAttachments;
}

export function isBoardImageAttachment(item:Pick<BoardPostAttachment,'name'|'mime'>):boolean{
  return !!item.mime?.startsWith('image/') || isImageFilename(item.name);
}

export function hasBoardPostAttachments(post:Pick<BoardPost,'attachments'>|null|undefined):boolean{
  return getBoardPostAttachments(post).length>0;
}

export function getBoardPostImages(
  post:Pick<BoardPost,'attachments'>|null|undefined
):BoardPostAttachment[]{
  const all=getBoardPostAttachments(post);
  if(!all.length)return emptyBoardAttachments;
  const images=all.filter(isBoardImageAttachment);
  return images.length?images:emptyBoardAttachments;
}

export function hasBoardPostImages(post:Pick<BoardPost,'attachments'>|null|undefined):boolean{
  return getBoardPostAttachments(post).some(isBoardImageAttachment);
}

export type VisualEvidenceItem={
  key:string;
  post:BoardPost;
  attachment:BoardPostAttachment;
  attachmentIndex:number;
};

export type CandidateVisualEvidenceGroup={
  rev:number;
  posts:BoardPost[];
  items:VisualEvidenceItem[];
};

const EMPTY_VISUAL_EVIDENCE:CandidateVisualEvidenceGroup={rev:0,posts:[],items:[]};

export function extractCandidateVisualEvidence(
  req:Pick<Requirement,'id'|'rev'>|null|undefined,
  posts:readonly BoardPost[]
):CandidateVisualEvidenceGroup{
  if(!req || !posts.length)return EMPTY_VISUAL_EVIDENCE;
  const reqPosts=posts.filter(post=>post.requirement===req.id);
  if(!reqPosts.length)return EMPTY_VISUAL_EVIDENCE;
  const superseded=supersededBoardPostMap(reqPosts);
  const visualPosts=reqPosts
    .filter(post=>post.rev===req.rev && !superseded.has(post.id) && hasBoardPostImages(post))
    .sort((a,b)=>b.id-a.id);
  if(!visualPosts.length)return EMPTY_VISUAL_EVIDENCE;
  const items:VisualEvidenceItem[]=[];
  for(const post of visualPosts){
    const images=getBoardPostImages(post);
    for(let i=0;i<images.length;i++){
      const attachment=images[i];
      items.push({
        key:`${post.id}:${attachment.path}:${i}`,
        post,
        attachment,
        attachmentIndex:i
      });
    }
  }
  return {rev:req.rev,posts:visualPosts,items};
}

export const BOARD_POST_KIND_LABELS:Record<BoardPostKind,string>={
  contract:'契约',
  decision:'决策',
  question:'提问',
  answer:'回复',
  request:'请求',
  handoff:'交接',
  blocker:'阻塞',
  status:'进展',
  notice:'通知'
};

export function boardPostKindLabel(kind:BoardPostKind):string{
  return BOARD_POST_KIND_LABELS[kind]??kind;
}

export function boardPostKindTone(kind:BoardPostKind,authorKind?:BoardAuthorKind):StoreNoticeTone{
  switch(kind){
    case 'blocker':return 'danger';
    case 'contract':
    case 'decision':return 'primary';
    case 'handoff':return 'success';
    case 'question':
    case 'request':return 'warning';
    case 'notice':return authorKind==='system'?'warning':'lead';
    case 'answer':return 'lead';
    default:return 'muted';
  }
}

export function formatBoardMentionKey(key:string):string{
  const trimmed=key.trim().replace(/^@+/,'');
  const lower=trimmed.toLowerCase();
  if(lower==='coordinator' || lower==='lead')return '@lead';
  if(lower==='user')return '@user';
  if(lower==='all')return '@all';
  return trimmed?'@'+trimmed:'';
}

export function boardAuthorLabel(
  post:Pick<BoardPost,'authorKind'|'authorKey'|'authorTaskId'>,
  tasks?:readonly TaskRow[]
):string{
  if(post.authorKind==='user')return '你';
  if(post.authorKind==='coordinator')return '协调员';
  if(post.authorKind==='system')return '系统';
  const matched=tasks?.find(t=>
    (post.authorTaskId && t.id===post.authorTaskId)
    || t.plan_key===post.authorKey
  );
  return matched?getTaskSpec(matched).title:(post.authorKey || '子任务');
}

export function supersededBoardPostMap(posts:readonly BoardPost[]):Map<number,number>{
  const map=new Map<number,number>();
  for(const post of posts){
    if(post.supersedes!=null)map.set(post.supersedes,post.id);
  }
  return map;
}

export function pinnedActiveBoardPosts(
  posts:readonly BoardPost[],
  superseded:ReadonlyMap<number,number>=supersededBoardPostMap(posts)
):BoardPost[]{
  const rank=(kind:BoardPostKind)=>kind==='contract'?0:kind==='decision'?1:2;
  return posts
    .filter(post=>post.pinned && !superseded.has(post.id))
    .sort((a,b)=>rank(a.kind)-rank(b.kind) || a.id-b.id);
}

export function matchesBoardFilter(post:BoardPost,filter:BoardFilterKind):boolean{
  switch(filter){
    case 'all':return true;
    case 'contract':return post.kind==='contract' || post.kind==='decision';
    case 'alert':return post.kind==='blocker'
      || post.authorKind==='system'
      || (post.kind==='notice' && post.mentions.some(m=>m.toLowerCase()==='user'));
    case 'handoff':return post.kind==='handoff';
    case 'visual':return hasBoardPostAttachments(post);
  }
}

export function filterBoardPosts(posts:readonly BoardPost[],filter:BoardFilterKind):BoardPost[]{
  if(filter==='all')return posts.slice();
  return posts.filter(post=>matchesBoardFilter(post,filter));
}

const WATCHDOG_PAUSE_PATTERN=/Watchdog(?:\s+L3)?\s*(?:已暂停|暂停通知)/i;
const BOARD_QUOTE_REF_PATTERN=/(?:引用|请基于)公告板\s*#(\d+)/g;
const TERMINAL_ATTENTION_STATES=new Set(['merged','applied','completed','stopped','deleting']);

export function isWatchdogPausePost(post:Pick<BoardPost,'authorKind'|'body'>):boolean{
  return post.authorKind==='system' && WATCHDOG_PAUSE_PATTERN.test(post.body);
}

export function isWatchdogPausedRequirement(
  req:Pick<Requirement,'state'|'error'|'handoffToPc'>|null|undefined,
  boardPosts?:readonly BoardPost[]
):boolean{
  if(!req || isRequirementHandedOff(req))return false;
  if(req.state!=='paused')return false;
  if(req.error && WATCHDOG_PAUSE_PATTERN.test(req.error))return true;
  if(!boardPosts?.length)return false;
  const latestSystem=boardPosts.findLast(post=>post.authorKind==='system');
  return !!latestSystem && WATCHDOG_PAUSE_PATTERN.test(latestSystem.body);
}

export type SessionBoardAttention={
  watchdogPaused:boolean;
  watchdogMessage:string;
  watchdogPost:BoardPost|null;
  userMentions:BoardPost[];
  latestUserMention:BoardPost|null;
  sleepingForUser:TaskRow[];
  hasAttention:boolean;
  tone:'danger'|'warning'|null;
  badge:string;
  summary:string;
};

function singleLineExcerpt(text:string,maxChars=96):string{
  const clean=text.replace(/\s+/g,' ').trim();
  const chars=Array.from(clean);
  return chars.length>maxChars?chars.slice(0,maxChars-1).join('').trimEnd()+'…':clean;
}

const EMPTY_BOARD_ATTENTION:SessionBoardAttention={
  watchdogPaused:false,
  watchdogMessage:'',
  watchdogPost:null,
  userMentions:[],
  latestUserMention:null,
  sleepingForUser:[],
  hasAttention:false,
  tone:null,
  badge:'',
  summary:''
};

export function getSessionBoardAttention(
  req:Pick<Requirement,'id'|'state'|'error'|'handoffToPc'>|null|undefined,
  tasks:readonly TaskRow[]=[],
  boardPosts:readonly BoardPost[]=[],
  messages:readonly Pick<RepoMessage,'requirement'|'role'|'content'|'createdAt'>[]=[]
):SessionBoardAttention{
  if(!req || isRequirementHandedOff(req) || TERMINAL_ATTENTION_STATES.has(req.state)){
    return EMPTY_BOARD_ATTENTION;
  }
  const reqPosts=boardPosts.filter(post=>post.requirement===req.id);
  const watchdogPaused=isWatchdogPausedRequirement(req,reqPosts);
  const watchdogPost=watchdogPaused
    ? (reqPosts.findLast(isWatchdogPausePost)??null)
    : null;
  const watchdogMessage=watchdogPaused
    ? (req.error?.trim() || watchdogPost?.body.replace(/^\[Watchdog[^\]]*\]\s*/i,'').trim() || '团队协作已由 Watchdog 暂停，请人工介入处理。')
    : '';
  const superseded=supersededBoardPostMap(reqPosts);
  const coordinatorRepliedIds=new Set<number>();
  let lastUserPostId=0;
  for(const post of reqPosts){
    if(post.authorKind==='user' && post.id>lastUserPostId)lastUserPostId=post.id;
    if(post.authorKind==='coordinator' && post.replyTo!=null && post.id>post.replyTo){
      coordinatorRepliedIds.add(post.replyTo);
    }
  }
  let lastUserMessageAt=0;
  const quotedPostIds=new Set<number>();
  for(const msg of messages){
    if(msg.requirement!==req.id || msg.role!=='user')continue;
    if(typeof msg.createdAt==='number' && Number.isSafeInteger(msg.createdAt) && msg.createdAt>lastUserMessageAt){
      lastUserMessageAt=msg.createdAt;
    }
    if(msg.content){
      for(const match of msg.content.matchAll(BOARD_QUOTE_REF_PATTERN)){
        const quotedId=Number(match[1]);
        if(Number.isSafeInteger(quotedId) && quotedId>0)quotedPostIds.add(quotedId);
      }
    }
  }
  const userMentions=reqPosts.filter(post=>
    post.authorKind!=='user'
    && post.id>lastUserPostId
    && !superseded.has(post.id)
    && !coordinatorRepliedIds.has(post.id)
    && !quotedPostIds.has(post.id)
    && !(typeof post.createdAt==='number' && Number.isFinite(post.createdAt) && post.createdAt>0 && lastUserMessageAt>post.createdAt)
    && !isWatchdogPausePost(post)
    && post.mentions.some(m=>m.toLowerCase()==='user')
  );
  const latestUserMention=userMentions.at(-1)??null;
  const sleepingForUser=tasks.filter(task=>
    task.requirement===req.id
    && !!task.enabled
    && task.state==='sleeping'
    && (task.view?.sleep?.waitFor??[]).some(key=>key.toLowerCase()==='user')
  );
  const hasAttention=watchdogPaused || userMentions.length>0 || sleepingForUser.length>0;
  if(!hasAttention)return EMPTY_BOARD_ATTENTION;
  const tone:'danger'|'warning'=watchdogPaused?'danger':'warning';
  const badge=watchdogPaused?'Watchdog 暂停':userMentions.length>0?'公告板 @你':'等待你回应';
  const summary=watchdogPaused
    ? singleLineExcerpt(watchdogMessage)
    : latestUserMention
      ? singleLineExcerpt(latestUserMention.body)
      : singleLineExcerpt(sleepingForUser[0].view?.sleep?.reason || getTaskSpec(sleepingForUser[0]).title);
  return {
    watchdogPaused,
    watchdogMessage,
    watchdogPost,
    userMentions,
    latestUserMention,
    sleepingForUser,
    hasAttention,
    tone,
    badge,
    summary
  };
}

export const CONTROL_ACTIONS=[
  'stop','pause','stop-task','stop-analysis','stop-review','set-skip-verification','set-reviewer-enabled','set-reviewer-config',
  'set-conflict-delivery-policy','wake-task'
] as const;

export const isControlAction=(action:string)=>(CONTROL_ACTIONS as readonly string[]).includes(action);
