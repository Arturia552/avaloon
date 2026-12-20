export type TaskSpec = {
  key:string; title:string; delivery:string; dependsOn:string[]; paths:string[];
  reuseAttempt?:string; reusePaths:string[]; handoff:string; skills?:string[];
};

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
