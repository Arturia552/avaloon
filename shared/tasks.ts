export type TaskWorkspace = 'readonly' | 'direct' | 'worktree' | 'canvas';

export type TaskSpec = {
  key:string; title:string; delivery:string; dependsOn:string[]; paths:string[];
  reuseAttempt?:string; reusePaths:string[]; skills?:string[];
  workspace?:TaskWorkspace; canvasSlug?:string|null;
};

export function isTaskWorkspace(value:unknown):value is TaskWorkspace{
  return value==='readonly' || value==='direct' || value==='worktree' || value==='canvas';
}

export function taskWorkspace(workspace?:unknown):TaskWorkspace{
  return isTaskWorkspace(workspace)?workspace:'worktree';
}

/** Maps a task workspace mode to its display label. */
export function taskWorkspaceLabel(workspace?:TaskWorkspace|null):string{
  switch(taskWorkspace(workspace)){
    case 'readonly':return '只读';
    case 'direct':return '主工作区';
    case 'worktree':return '隔离工作区';
    case 'canvas':return '画布';
  }
}

export function hasNonWorktreeWorkspace(items:readonly {workspace?:TaskWorkspace}[]):boolean{
  return items.some(item=>taskWorkspace(item.workspace)!=='worktree');
}

export function shouldShowWorkspaceBadge(workspace:TaskWorkspace|undefined,mixed:boolean):boolean{
  return taskWorkspace(workspace)!=='worktree' || mixed;
}

export type TaskActivity={kind:string;label:string};

/** Maps a task activity kind to its display heading. */
export function activityTitle(kind:string){
  switch(kind){
    case 'commentary':return '进度';
    case 'partial_answer':return '阶段答复';
    case 'final_answer':return '最终答复';
    case 'plan':return '计划';
    case 'subagent':return '子代理';
    case 'warning':return '警告';
    default:return '';
  }
}

/** Returns true when a task activity kind represents a tool/command execution step. */
export function isAgentOperation(kind:string){
  return kind==='command' || kind==='tool' || kind==='search' || kind==='subagent_call';
}
