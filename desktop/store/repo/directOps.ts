import {batch,signal,untracked,type Signal} from 'nsh';
import {newId} from '../../../shared/chat';
import {formatAccessError} from '../../../shared/request';
import {
  canCommitDirectTask,canPromoteDirectTask,canRollbackDirectTask,directTaskPaths,extractDirectRollbackConflict,
  extractStructuredDeliveryConflict,getTaskSpec,parseWorkspaceChanges,reviewBlocksMerge,taskWorkspaceEntries,workspaceEntryPaths,
  type DirectRollbackConflict
} from '../repoSelectors';
import type {
  CommitWorkspaceDialogState,CommitWorkspaceInput,OpenCommitWorkspaceOptions,
  RepoInspectorItem,RepoSnapshot,RepoSnapshotResponse,Requirement,StoreConfirmFn,StoreConfirmRequest,StoreNotifyFn,TaskRow
} from '../repoTypes';
import {optimisticConflictPattern,type SnapshotCursor,type WorkItem} from './snapshotSync';

export type DirectPromoteErrorState={
  requirement:string;
  task?:string;
  attempt?:string|null;
  title:string;
  conflicts:string[];
  detail:string;
};

export type CommitWorkspaceMode=''|'commit'|'commit-and-merge';

function samePaths(expected:string[],actual:string[]|undefined){
  return expected.length===actual?.length && expected.every((path,i)=>path===actual[i]);
}

type CommitWorkspaceResponse=RepoSnapshotResponse & {
  commit?:string;
  shortCommit?:string;
  branch?:string;
  committedPaths?:string[];
  remainingChanges?:number;
};

export type DirectOpsDeps={
  isClosed:()=>boolean;
  notify:StoreNotifyFn;
  confirm?:StoreConfirmFn;
  activeRepo:Signal<string>;
  requirement:Signal<string>;
  snapshots:Signal<Record<string,RepoSnapshot>>;
  selectedRequirement:()=>Requirement|undefined;
  enabledSessionTasks:()=>TaskRow[];
  sessionTasksById:()=>ReadonlyMap<string,TaskRow>;
  activeInspector:()=>RepoInspectorItem|null;
  readOnly:()=>boolean;
  repoReadOnly:(root?:string)=>boolean;
  repoBusy:(root?:string)=>boolean;
  isDisconnected:()=>boolean;
  draftKey:()=>string;
  getNavigation:()=>number;
  setStatus:(v:string)=>void;
  clearDeliveryError:()=>void;
  mergeCandidate:()=>Promise<boolean>;
  runAction:(item:WorkItem,fn:()=>Promise<void>,onError?:(message:string)=>void)=>Promise<boolean>;
  runRepoAction:(item:WorkItem,fn:()=>Promise<void>,onError?:(message:string)=>void)=>Promise<boolean>;
  snapshotCursor:(snap:RepoSnapshot|undefined,root?:string)=>SnapshotCursor;
  requestCoordinatorSnapshot:<R extends RepoSnapshotResponse>(
    root:string,body:object,base?:RepoSnapshot,route?:string
  )=>Promise<{response:R;snapshot:RepoSnapshot}>;
  storeSnapshot:(root:string,next:RepoSnapshot,syncNative?:boolean)=>void;
  refresh:(topic?:string)=>Promise<void>;
};

export function createDirectOpsController(deps:DirectOpsDeps){
  const {
    isClosed,notify,activeRepo,requirement,snapshots,selectedRequirement,
    enabledSessionTasks,sessionTasksById,readOnly,repoReadOnly,repoBusy,isDisconnected,
    draftKey,getNavigation,setStatus,clearDeliveryError,mergeCandidate,runAction,runRepoAction,snapshotCursor,requestCoordinatorSnapshot,
    storeSnapshot,refresh
  }=deps;

  const confirming=signal(false);
  const directBusy=()=>confirming() || readOnly() || isDisconnected() || repoBusy();
  const directRollbackConflicts=signal<Record<string,DirectRollbackConflict & {taskId:string;attempt:string}>>({});
  const rollbackError=signal<{key:string;attempt:string;message:string}|null>(null);
  const directPromoteErrors=signal<Record<string,DirectPromoteErrorState>>({});
  const commitWorkspaceDialog=signal<CommitWorkspaceDialogState|null>(null);
  const commitWorkspaceError=signal('');
  const commitWorkspaceMode=signal<CommitWorkspaceMode>('');
  function clearCommitWorkspaceError(){
    if(untracked(commitWorkspaceError))commitWorkspaceError.set('');
  }
  function openCommitWorkspaceDialog(opts?:OpenCommitWorkspaceOptions){
    const root=opts?.root?.trim() || activeRepo();
    if(!root || isDisconnected() || repoReadOnly(root) || commitWorkspaceMode())return;
    const reqId=opts?.requirement!==undefined
      ? opts.requirement
      : (root===activeRepo()?requirement():'');
    batch(()=>{
      commitWorkspaceError.set('');
      commitWorkspaceDialog.set({
        root,
        ...(reqId?{requirement:reqId}:{}),
        ...(opts?.initialPaths!==undefined?{initialPaths:[...opts.initialPaths]}:{}),
        ...(opts?.task?{task:opts.task}:{}),
        ...(opts?.initialMessage!==undefined?{initialMessage:opts.initialMessage}:{}),
        ...(opts?.allowMergeCandidate!==undefined?{allowMergeCandidate:opts.allowMergeCandidate}:{})
      });
    });
  }
  function commitTargetValid(dialog:CommitWorkspaceDialogState){
    if(dialog.initialPaths===undefined)return true;
    if(dialog.root!==activeRepo() || (dialog.requirement??'')!==requirement() || readOnly())return false;
    if(!dialog.task)return true;
    const task=sessionTasksById().get(dialog.task.id);
    return selectedRequirement()?.id===dialog.requirement && task?.current_attempt===dialog.task.attempt && canCommitDirectTask(task);
  }
  function closeCommitWorkspaceDialog(){
    if(untracked(commitWorkspaceMode))return;
    batch(()=>{
      commitWorkspaceDialog.set(null);
      commitWorkspaceError.set('');
    });
  }
  const directConflictKey=(root:string,rid:string,taskId:string)=>`${root}\0${rid}\0${taskId}`;
  function directRollbackConflict(taskId:string,root=activeRepo(),rid=requirement()){
    const conflict=directRollbackConflicts()[directConflictKey(root,rid,taskId)];
    return conflict && conflict.attempt===sessionTasksById().get(taskId)?.current_attempt?conflict:null;
  }
  function directRollbackError(taskId:string){
    const error=rollbackError();
    return error?.key===directConflictKey(activeRepo(),requirement(),taskId)
      && error.attempt===sessionTasksById().get(taskId)?.current_attempt?error.message:'';
  }
  function clearDirectRollbackConflict(taskId:string,root=activeRepo(),rid=requirement()){
    const key=directConflictKey(root,rid,taskId);
    const cur=untracked(directRollbackConflicts);
    if(!(key in cur))return;
    const next={...cur};
    delete next[key];
    directRollbackConflicts.set(next);
  }
  function directPromoteError(root=activeRepo(),rid=requirement()){
    const error=directPromoteErrors()[`${root}\0${rid}`];
    return error?.task && sessionTasksById().get(error.task)?.current_attempt!==error.attempt?null:error??null;
  }
  function clearDirectPromoteError(root=activeRepo(),rid=requirement()){
    const key=`${root}\0${rid}`;
    const cur=untracked(directPromoteErrors);
    if(!(key in cur))return;
    const next={...cur};
    delete next[key];
    directPromoteErrors.set(next);
  }

  function directTarget(root:string,rid:string,req:Requirement){
    const visit=getNavigation(),inspector=deps.activeInspector(),rev=req.rev;
    return ()=>!isClosed() && !directBusy()
      && activeRepo()===root && requirement()===rid && selectedRequirement()?.id===rid
      && selectedRequirement()?.rev===rev && visit===getNavigation() && inspector===deps.activeInspector();
  }

  async function confirmDirect(options:StoreConfirmRequest,action:string){
    if(!deps.confirm || confirming())return false;
    confirming.set(true);
    try{
      return (await deps.confirm(options))?.action===action;
    }finally{
      confirming.set(false);
    }
  }

  async function rollbackDirectTask(taskId:string,opts?:{force?:boolean}):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    const taskRef=taskId.trim(),task=sessionTasksById().get(taskRef);
    const safety=task?.view?.directSafety,attempt=task?.current_attempt;
    if(!root || !rid || !selected || !attempt || !safety || !canRollbackDirectTask(task,selected))return false;
    const current=directTarget(root,rid,selected);
    const paths=directTaskPaths(task).slice();
    const valid=()=>{
      const row=sessionTasksById().get(taskRef);
      const latest=row?.view?.directSafety;
      return current() && row?.requirement===rid && row.current_attempt===attempt
        && canRollbackDirectTask(row,selectedRequirement()) && latest?.changedCount===safety.changedCount
        && samePaths(paths,directTaskPaths(row));
    };
    const title=getTaskSpec(task).title;
    const key=directConflictKey(root,rid,taskRef);
    let force=!!opts?.force;
    while(valid()){
      const conflict=directRollbackConflict(taskRef);
      const confirmed=force?conflict?.conflicts.slice():undefined;
      if(force && !confirmed?.length)return false;
      const description=[
        `任务「${title}」，共 ${safety.changedCount} 个文件。`,
        '将恢复到任务执行前的快照，删除任务新增的文件，保留范围外的改动。',
        `回滚范围：\n${paths.join('\n')}`,
        confirmed?`以下文件的二次修改将被覆盖，无法撤销：\n${confirmed.join('\n')}`:'遇到二次修改将暂停回滚。'
      ].filter(Boolean).join('\n\n');
      const accepted=await confirmDirect({
        title:force?'检测到二次修改冲突':'回滚直改改动？',
        description,
        actions:[
          {id:'cancel',label:force?'保留本地改动':'取消',role:'cancel'},
          {id:force?'force':'ok',label:force?'强制回滚':'回滚直改',role:'destructive'}
        ]
      },force?'force':'ok');
      if(!accepted)return false;
      if(!valid() || directRollbackConflict(taskRef)!==conflict
        || (confirmed && !samePaths(confirmed,conflict?.conflicts))){
        if(!isClosed())notify('任务状态或冲突范围已变化，请重新确认回滚','warning');
        return false;
      }
      rollbackError.set(null);
      let conflicted=false;
      const ok=await runAction(
        {action:'rollback-direct-task',root,id:rid,task:taskRef},
        async()=>{
          const prev=snapshots()[root];
          try{
            const {response,snapshot:next}=await requestCoordinatorSnapshot<RepoSnapshotResponse & {rolledBackPaths?:string[]}>(
              root,{
                root,requirement:rid,action:'rollback-direct-task',task:taskRef,attempt,expectedPaths:paths,
                ...(confirmed?{force:true,confirmedConflicts:confirmed}:{}),
                expectedRev:selected.rev,id:newId(),...snapshotCursor(prev,root)
              },prev
            );
            batch(()=>{
              storeSnapshot(root,next);
              clearDirectRollbackConflict(taskRef,root,rid);
              clearDirectPromoteError(root,rid);
              if(activeRepo()===root && requirement()===rid)setStatus('');
            });
            notify(`已回滚直改改动（${response.rolledBackPaths?.length??safety.changedCount} 个文件）`,'success');
          }catch(err){
            const text=formatAccessError(err);
            const latest=extractDirectRollbackConflict(err,text);
            if(latest?.conflicts.length){
              conflicted=true;
              directRollbackConflicts.set({...untracked(directRollbackConflicts),[key]:{...latest,taskId:taskRef,attempt}});
              return;
            }
            clearDirectRollbackConflict(taskRef,root,rid);
            if(optimisticConflictPattern.test(text))void refresh(root);
            throw err;
          }
        },
        message=>{
          rollbackError.set({key,attempt,message});
          notify(message,'danger');
        }
      );
      if(!conflicted)return ok;
      if(force){
        notify('冲突范围已变化，未回滚。请核对最新路径后重新确认。','warning');
        return false;
      }
      force=true;
    }
    return false;
  }

  async function promoteDirectTasks(opts?:{
    task?:string;
    tasks?:string[];
  }):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    if(!root || !rid || !selected)return false;
    const current=directTarget(root,rid,selected);
    const singleTask=opts?.task?.trim();
    if(opts?.task!==undefined && !singleTask)return false;
    const taskList=singleTask?[singleTask]:opts?.tasks?.map(item=>item.trim())
      ??enabledSessionTasks().filter(t=>canPromoteDirectTask(t,selected)).map(t=>t.id);
    const targets=taskList.map(id=>sessionTasksById().get(id));
    const valid=()=>current() && targets.length>0 && targets.every(task=>{
      const row=task && sessionTasksById().get(task.id);
      return row?.requirement===rid && row.current_attempt===task?.current_attempt && canPromoteDirectTask(row,selectedRequirement());
    });
    if(!valid())return false;
    const targetTask=targets[0];
    const accepted=await confirmDirect({
      title:singleTask?'转入候选验证与审查？':'将全部直改任务转入候选？',
      description:[
        singleTask && targetTask?`任务「${getTaskSpec(targetTask).title}」`:`共 ${taskList.length} 项已完成且未回滚的直改任务`,
        '将任务快照应用到基于会话基线的隔离工作区，生成候选提交并进入验证与审查。当前主工作区文件保持不变。'
      ].join('\n\n'),
      actions:[
        {id:'cancel',label:'取消',role:'cancel'},
        {id:'ok',label:'转入候选',role:'default'}
      ]
    },'ok');
    if(!accepted)return false;
    if(!valid()){
      if(!isClosed())notify('任务状态已变化，请重新确认转入候选','warning');
      return false;
    }
    clearDirectPromoteError(root,rid);
    const key=draftKey(),visit=getNavigation();
    return runAction(
      {action:'promote-direct',root,id:rid,...(singleTask?{task:singleTask}:{})},
      async()=>{
        const prev=snapshots()[root];
        const expectedRev=prev?.requirements.find(r=>r.id===rid)?.rev;
        const cursor=snapshotCursor(prev,root);
        try{
          const {snapshot:next}=await requestCoordinatorSnapshot<
            RepoSnapshotResponse & {requirement?:string;candidate?:string;promotedTasks?:string[]}
          >(
            root,
            {
              root,
              requirement:rid,
              action:'promote-direct',
              ...(singleTask?{task:singleTask}:{tasks:taskList}),
              ...(expectedRev!==undefined?{expectedRev}:{}),
              id:newId(),
              ...cursor
            },
            prev
          );
          batch(()=>{
            storeSnapshot(root,next);
            clearDirectPromoteError(root,rid);
            if(visit===getNavigation() && activeRepo()===root && requirement()===rid)setStatus('');
          });
          notify('已转入候选，正在验证与审查','success');
        }catch(err){
          const errText=formatAccessError(err);
          if(optimisticConflictPattern.test(errText))void refresh(root);
          const conflict=extractStructuredDeliveryConflict(err,errText);
          const conflicts=conflict?.conflicts??[];
          const reason=errText.split(/\r?\n/,1)[0].trim();
          const title=conflicts.length>0
            ? `无法转入候选：${conflicts.length} 个文件与会话基线冲突`
            : reason && reason.length<=80?reason:'转入候选失败';
          directPromoteErrors.set({
            ...untracked(directPromoteErrors),
            [`${root}\0${rid}`]:{
              requirement:rid,
              ...(singleTask?{task:singleTask,attempt:targetTask?.current_attempt}:{}),
              title,
              conflicts,
              detail:conflict?.detail || errText
            }
          });
          throw err;
        }
      },
      message=>{
        if(key===draftKey())setStatus(message);
        else notify(message,'danger');
      }
    );
  }

  async function commitWorkspace(input:CommitWorkspaceInput):Promise<boolean>{
    const targetRoot=input.root?.trim() || untracked(commitWorkspaceDialog)?.root || activeRepo();
    const targetRid=input.requirement!==undefined
      ? input.requirement.trim()
      : (untracked(commitWorkspaceDialog)?.requirement ?? (targetRoot===activeRepo()?requirement():''));
    if(!targetRoot || isDisconnected() || repoReadOnly(targetRoot))return false;
    if(input.mergeAfterCommit && reviewBlocksMerge(snapshots()[targetRoot]?.requirements.find(r=>r.id===targetRid)))return false;
    const message=input.message.replace(/\r\n/g,'\n').trim();
    if(!message){
      commitWorkspaceError.set('请输入提交说明');
      return false;
    }
    if(repoBusy(targetRoot)){
      if(!untracked(commitWorkspaceMode)){
        commitWorkspaceError.set('当前仓库有其他操作正在进行，请稍后重试');
      }
      return false;
    }
    const dialog=untracked(commitWorkspaceDialog);
    const wirePaths=Array.isArray(input.paths)
      ? [...new Set(input.paths.map(p=>p.replace(/\\/g,'/').trim()).filter(Boolean))]
      : undefined;
    if(dialog?.initialPaths!==undefined){
      const entries=taskWorkspaceEntries(parseWorkspaceChanges(snapshots()[targetRoot]?.repo),dialog.initialPaths);
      const selected=new Set(wirePaths);
      const paths=new Set(workspaceEntryPaths(entries.filter(entry=>selected.has(entry.path))));
      if(!commitTargetValid(dialog) || input.mergeAfterCommit || targetRoot!==dialog.root || targetRid!==(dialog.requirement??'')
        || !selected.size || selected.size!==paths.size || wirePaths?.some(path=>!paths.has(path))){
        commitWorkspaceError.set('任务或所选路径已变化，请刷新工作区后重新选择');
        return false;
      }
    }else if(wirePaths && !wirePaths.length){
      commitWorkspaceError.set('请先选择要提交的文件');
      return false;
    }
    const mode:CommitWorkspaceMode=input.mergeAfterCommit?'commit-and-merge':'commit';
    const key=draftKey(),visit=getNavigation();
    const mergeBox:{trigger:boolean}={trigger:false};
    const ok=await runRepoAction(
      {action:'commit-workspace',root:targetRoot,id:targetRid},
      async()=>{
        batch(()=>{
          commitWorkspaceError.set('');
          commitWorkspaceMode.set(mode);
        });
        const prev=snapshots()[targetRoot];
        const cursor=snapshotCursor(prev,targetRoot);
        try{
          const {response,snapshot:next}=await requestCoordinatorSnapshot<CommitWorkspaceResponse>(
            targetRoot,
            {
              root:targetRoot,
              ...(targetRid?{requirement:targetRid}:{}),
              action:'commit-workspace',
              message,
              ...(wirePaths?.length?{paths:wirePaths}:{}),
              ...(dialog?.initialPaths!==undefined?{exactPaths:true}:{}),
              id:newId(),
              ...cursor
            },
            prev
          );
          const remaining=typeof response.remainingChanges==='number'
            ? response.remainingChanges
            : next.repo.changes.length;
          const latestReq=targetRid?next.requirements.find(item=>item.id===targetRid):undefined;
          const latestExec=latestReq?(latestReq.executionState??latestReq.state):'';
          const canTriggerMerge=Boolean(input.mergeAfterCommit)
            && remaining===0
            && targetRoot===activeRepo()
            && !!targetRid
            && targetRid===requirement()
            && latestReq?.state==='artifact_ready'
            && latestExec==='artifact_ready'
            && !reviewBlocksMerge(latestReq)
            && !!latestReq.candidate
            && !!latestReq.branch
            && next.repo.branch===latestReq.branch;
          mergeBox.trigger=canTriggerMerge;
          batch(()=>{
            storeSnapshot(targetRoot,next);
            clearDeliveryError();
            commitWorkspaceError.set('');
            commitWorkspaceDialog.set(null);
            if(visit===getNavigation() && activeRepo()===targetRoot && requirement()===targetRid)setStatus('');
          });
          const shortSha=response.shortCommit || response.commit?.slice(0,12) || '';
          const suffix=shortSha?` (${shortSha})`:'';
          notify(
            canTriggerMerge
              ? `已提交主工作区改动${suffix}，正在合并候选`
              : `已提交主工作区改动${suffix}`,
            'success'
          );
        }catch(err){
          const errText=formatAccessError(err);
          commitWorkspaceError.set(errText);
          if(optimisticConflictPattern.test(errText))void refresh(targetRoot);
          throw err;
        }finally{
          commitWorkspaceMode.set('');
        }
      },
      errMessage=>{
        if(!untracked(commitWorkspaceDialog)){
          if(key===draftKey())setStatus(errMessage);
          else notify(errMessage,'danger');
        }
      }
    );
    if(ok && mergeBox.trigger && !isClosed()){
      await mergeCandidate();
    }
    return ok;
  }

  return {
    directBusy,
    directRollbackError,
    commitTargetValid,
    directRollbackConflict,
    clearDirectRollbackConflict,
    directPromoteError,
    clearDirectPromoteError,
    rollbackDirectTask,
    promoteDirectTasks,
    commitWorkspaceDialog,
    commitWorkspaceError,
    clearCommitWorkspaceError,
    commitWorkspaceMode,
    openCommitWorkspaceDialog,
    closeCommitWorkspaceDialog,
    commitWorkspace
  };
}
