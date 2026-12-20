import {activityTitle} from '../../shared/tasks';
import type {AnalysisDetail,AnalysisGroup,AnalysisStep} from '../store/repoTypes';
import {stripShellWrapper} from './inspectorShared';

export type {AnalysisDetail,AnalysisGroup};

export function sameAnalysisGroups(a:readonly AnalysisGroup[]|undefined,b:readonly AnalysisGroup[]|undefined):boolean{
  if(a===b)return true;
  if(!a || !b || a.length!==b.length)return false;
  for(let i=0;i<a.length;i++){
    const x=a[i],y=b[i];
    if(x===y)continue;
    if(x.key!==y.key || x.index!==y.index || x.kind!==y.kind || x.summary!==y.summary
      || x.running!==y.running || x.error!==y.error || x.details.length!==y.details.length)return false;
    for(let j=0;j<x.details.length;j++){
      const dx=x.details[j],dy=y.details[j];
      if(dx===dy)continue;
      if(dx.key!==dy.key || dx.index!==dy.index || dx.kind!==dy.kind || dx.label!==dy.label
        || dx.command!==dy.command || dx.running!==dy.running || dx.error!==dy.error || dx.summary!==dy.summary)return false;
    }
  }
  return true;
}

const actions={
  read:'读取文件',list:'查看目录',search:'搜索代码',web:'搜索网页',status:'查看仓库状态',
  diff:'查看代码差异',log:'查看提交历史',check:'检查代码',test:'运行测试',build:'构建项目',
  edit:'修改文件',agent:'调用子代理'
};
type Action=keyof typeof actions;

function commandAction(parts:string[]):Action|undefined{
  const sub=parts[1]?.toLowerCase();
  switch(parts[0]?.toLowerCase()){
    case 'cat':case 'head':case 'tail':case 'get-content':case 'gc':case 'type':case 'bat':return 'read';
    case 'sed':return sub==='-n'?'read':undefined;
    case 'ls':case 'dir':case 'get-childitem':case 'gci':case 'tree':case 'find':case 'fd':return 'list';
    case 'rg':return parts.includes('--files')?'list':'search';
    case 'grep':case 'select-string':case 'findstr':return 'search';
    case 'apply_patch':case 'set-content':case 'add-content':return 'edit';
    case 'git':
      if(sub==='grep')return 'search';
      if(sub==='show')return 'diff';
      if(sub==='status' || sub==='diff' || sub==='log')return sub;
      break;
    case 'cargo':case 'nsh':case 'npm':case 'pnpm':case 'yarn':case 'go':
      switch(sub==='run'?parts[2]:sub){
        case 'check':case 'typecheck':case 'lint':case 'clippy':return 'check';
        case 'test':return 'test';
        case 'build':return 'build';
      }
  }
}

function commandTarget(parts:string[],action:Action){
  if(action!=='read' && action!=='search' && action!=='list' && action!=='diff')return '';
  const name=parts[0].toLowerCase();
  for(let i=name==='git'?2:name==='sed'?3:1;i<parts.length;i++){
    const arg=parts[i];
    if(/^[|;&]/.test(arg))break;
    if(/^-(encoding|totalcount|tail|filter)$/i.test(arg) || /^(-[gtABCm]|--glob|--type|--max-count)$/.test(arg)
      || (name==='head' || name==='tail') && arg==='-n'){
      i++;
      continue;
    }
    if(arg.startsWith('-'))continue;
    const target=arg.replace(/^["']|["']$/g,'');
    if(target.length<=60)return target;
    const chars=Array.from(target);
    return chars.length>60?chars.slice(0,57).join('')+'...':target;
  }
  return '';
}

function describeStep(step:AnalysisStep){
  let action:Action|undefined;
  let label=step.label.trim();
  let title:string=activityTitle(step.kind);
  if(step.kind==='command'){
    const raw=step.command?.trim() || label;
    const text=stripShellWrapper(raw.replace(/^(?:\/(?:usr\/)?bin\/)?(?:ba|z)?sh\s/i,'sh '));
    const parts=text.match(/"[^"]*"|'[^']*'|[^\s|;&]+|[|;&]/g)??[];
    if(parts[0]==='git' && parts[1]==='-C')parts.splice(1,2);
    action=commandAction(parts);
    title='执行命令';
    if(action)label=commandTarget(parts,action);
  }else if(step.kind==='search'){
    action='web';
  }else if(step.kind==='subagent_call'){
    action='agent';
    label=label.replace(/^子代理\s*/,'');
  }else if(step.kind==='tool'){
    title='调用工具';
    const name=label.split(/\s/,1)[0];
    switch(name.split('.').at(-1)?.toLowerCase()){
      case 'read_file':case 'view_file':case 'read':action='read';break;
      case 'list_dir':case 'list_directory':action='list';break;
      case 'grep_search':case 'search_code':action='search';break;
      case 'apply_patch':case 'edit_file':case 'edit':action='edit';break;
    }
    if(action)label=label.slice(name.length).trim();
  }
  const text=[action?actions[action]:title,label].filter(Boolean).join(' ');
  const summary=step.error?text+'失败，'+step.error:(step.running?'正在':'')+text;
  return {action,summary};
}

// Snapshot arrays are immutable. Share parsed details between the live status and list.
const groupsBySteps=new WeakMap<readonly AnalysisStep[],AnalysisGroup[]>();

export function groupAnalysisSteps(steps:readonly AnalysisStep[]):AnalysisGroup[]{
  const cached=groupsBySteps.get(steps);
  if(cached)return cached;
  const groups:AnalysisGroup[]=[];
  let previousAction:Action|undefined;
  for(const [index,step] of steps.entries()){
    const {action,summary}=describeStep(step);
    const detail={...step,key:'step:'+index,index,summary};
    const last=groups.at(-1);
    if(action && action===previousAction && last){
      last.details.push(detail);
      last.running ||= step.running;
      last.error ||= step.error;
      last.summary=(last.running?'正在':'')+actions[action]+' '+last.details.length+' 次'+(last.error?'，有操作失败，'+last.error:'');
    }else{
      const kind=action??step.kind;
      groups.push({key:'group:'+kind+':'+index,index,kind,summary,running:step.running,error:step.error,details:[detail]});
    }
    previousAction=action;
  }
  groupsBySteps.set(steps,groups);
  return groups;
}
