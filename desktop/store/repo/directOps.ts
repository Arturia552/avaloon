import {batch,signal,untracked,type Signal} from 'nsh';
import {newId} from '../../../shared/chat';
import {formatAccessError} from '../../../shared/request';
import {
  extractDirectRollbackConflict,extractStructuredDeliveryConflict,getTaskSpec,reviewBlocksMerge,
  type DirectRollbackConflict
} from '../repoSelectors';
import type {
  CommitWorkspaceDialogState,CommitWorkspaceInput,OpenCommitWorkspaceOptions,
  RepoSnapshot,RepoSnapshotResponse,Requirement,StoreConfirmFn,StoreNotifyFn,TaskRow
} from '../repoTypes';
import {optimisticConflictPattern,type SnapshotCursor,type WorkItem} from './snapshotSync';

export type DirectPromoteErrorState={
  requirement:string;
  task?:string;
  title:string;
  conflicts:string[];
  detail:string;
};

export type CommitWorkspaceMode=''|'commit'|'commit-and-merge';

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

  const directRollbackConflicts=signal<Record<string,DirectRollbackConflict & {taskId:string}>>({});
  const directPromoteErrors=signal<Record<string,DirectPromoteErrorState>>({});
  const commitWorkspaceDialog=signal<CommitWorkspaceDialogState|null>(null);
  const commitWorkspaceError=signal('');
  const commitWorkspaceMode=signal<CommitWorkspaceMode>('');
  function clearCommitWorkspaceError(){
    if(untracked(commitWorkspaceError))commitWorkspaceError.set('');
  }
  function openCommitWorkspaceDialog(opts?:OpenCommitWorkspaceOptions){
    const root=opts?.root?.trim() || activeRepo();
    if(!root || isDisconnected() || repoReadOnly(root))return;
    const reqId=opts?.requirement!==undefined
      ? opts.requirement
      : (root===activeRepo()?requirement():'');
    batch(()=>{
      commitWorkspaceError.set('');
      commitWorkspaceDialog.set({
        root,
        ...(reqId?{requirement:reqId}:{}),
        ...(opts?.initialPaths!==undefined?{initialPaths:opts.initialPaths}:{}),
        ...(opts?.initialMessage!==undefined?{initialMessage:opts.initialMessage}:{}),
        ...(opts?.allowMergeCandidate!==undefined?{allowMergeCandidate:opts.allowMergeCandidate}:{})
      });
    });
  }
  function closeCommitWorkspaceDialog(){
    if(untracked(commitWorkspaceMode))return;
    batch(()=>{
      commitWorkspaceDialog.set(null);
      commitWorkspaceError.set('');
    });
  }
  const directConflictKey=(root:string,rid:string,taskId:string)=>`${root}\0${rid}\0${taskId}`;
  const directRollbackConflict=(taskId:string,root=activeRepo(),rid=requirement())=>
    directRollbackConflicts()[directConflictKey(root,rid,taskId)]??null;
  function clearDirectRollbackConflict(taskId:string,root=activeRepo(),rid=requirement()){
    const key=directConflictKey(root,rid,taskId);
    const cur=untracked(directRollbackConflicts);
    if(!(key in cur))return;
    const next={...cur};
    delete next[key];
    directRollbackConflicts.set(next);
  }
  const directPromoteError=(root=activeRepo(),rid=requirement())=>
    directPromoteErrors()[`${root}\0${rid}`]??null;
  function clearDirectPromoteError(root=activeRepo(),rid=requirement()){
    const key=`${root}\0${rid}`;
    const cur=untracked(directPromoteErrors);
    if(!(key in cur))return;
    const next={...cur};
    delete next[key];
    directPromoteErrors.set(next);
  }

  function formatDirectPathPreview(paths:readonly string[]|undefined,limit=5):string{
    if(!paths?.length)return '';
    const head=paths.slice(0,limit);
    return head.join('\n')+(paths.length>limit?`\n… 等共 ${paths.length} 个文件`:'');
  }

  async function rollbackDirectTask(
    taskId:string,
    opts?:{force?:boolean;skipConfirm?:boolean}
  ):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    const taskRef=taskId.trim();
    if(!root || !rid || !selected || !taskRef || readOnly() || isDisconnected())return false;
    const taskRow=sessionTasksById().get(taskRef);
    const safety=taskRow?.view?.directSafety;
    const force=Boolean(opts?.force);
    if(!opts?.skipConfirm && deps.confirm){
      const title=taskRow?getTaskSpec(taskRow).title:taskRef;
      const preview=formatDirectPathPreview(safety?.paths);
      const countText=safety?.changedCount?`（${safety.changedCount} 个文件）`:'';
      const description=[
        `任务「${title}」${countText}`,
        '仅恢复该直改任务范围内的文件至执行前快照，保留其余未提交改动。若文件在任务完成后被再次修改，将先拦截并提示冲突路径。',
        preview?`受影响文件：\n${preview}`:''
      ].filter(Boolean).join('\n\n');
      const answer=await deps.confirm({
        title:force?'强制回滚直改改动？':'回滚直改改动？',
        description,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:'ok',label:force?'强制回滚':'回滚直改',role:'destructive'}
        ]
      });
      if(isClosed() || answer.action!=='ok')return false;
    }

    const key=draftKey(),visit=getNavigation();
    const conflictBox:{value:DirectRollbackConflict|null}={value:null};
    const ok=await runAction(
      {action:'rollback-direct-task',root,id:rid,task:taskRef},
      async()=>{
        const prev=snapshots()[root];
        const expectedRev=prev?.requirements.find(r=>r.id===rid)?.rev;
        const cursor=snapshotCursor(prev,root);
        try{
          const {response,snapshot:next}=await requestCoordinatorSnapshot<
            RepoSnapshotResponse & {requirement?:string;task?:string;rolledBackPaths?:string[]}
          >(
            root,
            {
              root,
              requirement:rid,
              action:'rollback-direct-task',
              task:taskRef,
              ...(force?{force:true}:{}),
              ...(expectedRev!==undefined?{expectedRev}:{}),
              id:newId(),
              ...cursor
            },
            prev
          );
          batch(()=>{
            storeSnapshot(root,next);
            clearDirectRollbackConflict(taskRef,root,rid);
            clearDirectPromoteError(root,rid);
            if(visit===getNavigation() && activeRepo()===root && requirement()===rid)setStatus('');
          });
          const count=response.rolledBackPaths?.length??safety?.changedCount??0;
          notify(count>0?`已回滚直改改动（${count} 个文件）`:'已回滚直改改动','success');
        }catch(err){
          const errText=formatAccessError(err);
          const conflict=!force?extractDirectRollbackConflict(err,errText):null;
          if(conflict){
            conflictBox.value=conflict;
            directRollbackConflicts.set({
              ...untracked(directRollbackConflicts),
              [directConflictKey(root,rid,taskRef)]:{...conflict,taskId:taskRef}
            });
            return;
          }
          if(optimisticConflictPattern.test(errText))void refresh(root);
          throw err;
        }
      },
      message=>{
        if(key===draftKey())setStatus(message);
        else notify(message,'danger');
      }
    );

    if(conflictBox.value){
      const conflict=conflictBox.value;
      if(deps.confirm && !isClosed()){
        const preview=formatDirectPathPreview(conflict.conflicts,8);
        const description=[
          `检测到以下 ${conflict.conflicts.length} 个文件在直改任务完成后被再次修改，默认已取消回滚：`,
          preview,
          '若继续强制回滚，将覆盖这些文件的二次修改并恢复至任务执行前快照。'
        ].filter(Boolean).join('\n\n');
        const answer=await deps.confirm({
          title:'检测到二次修改冲突',
          description,
          actions:[
            {id:'cancel',label:'保留本地改动',role:'cancel'},
            {id:'force',label:'强制回滚',role:'destructive'}
          ]
        });
        if(!isClosed() && answer.action==='force'){
          return rollbackDirectTask(taskRef,{force:true,skipConfirm:true});
        }
      }
      notify(
        conflict.conflicts.length>0
          ? `检测到 ${conflict.conflicts.length} 个文件存在二次修改，已取消回滚`
          : '检测到二次修改冲突，已取消回滚',
        'warning'
      );
      return false;
    }
    return ok;
  }

  async function promoteDirectTasks(opts?:{
    task?:string;
    tasks?:string[];
    skipConfirm?:boolean;
  }):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    if(!root || !rid || !selected || readOnly() || isDisconnected())return false;
    const singleTask=opts?.task?.trim() || undefined;
    const taskList=opts?.tasks?.map(item=>item.trim()).filter(Boolean);
    if(!opts?.skipConfirm && deps.confirm){
      const promotable=enabledSessionTasks().filter(t=>t.view?.directSafety?.canPromote);
      const targetTask=singleTask?sessionTasksById().get(singleTask):undefined;
      const targetTitle=targetTask?getTaskSpec(targetTask).title:(singleTask??'');
      const count=taskList?.length??(singleTask?1:promotable.length);
      const title=singleTask?'转入候选验证与审查？':'将全部直改任务转入候选？';
      const description=[
        singleTask
          ? `任务「${targetTitle}」`
          : `共 ${count} 项已完成且未回滚的直改任务`,
        '将按任务快照改动应用至基于会话基线的隔离候选工作区并生成候选提交，随后进入候选验证与 AI 审查流程，不会修改当前主工作区文件。'
      ].join('\n\n');
      const answer=await deps.confirm({
        title,
        description,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:'ok',label:'转入候选',role:'default'}
        ]
      });
      if(isClosed() || answer.action!=='ok')return false;
    }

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
              ...(singleTask?{task:singleTask}:{}),
              ...(taskList?.length?{tasks:taskList}:{}),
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
          const title=conflicts.length>0
            ? `无法转入候选：${conflicts.length} 个文件与会话基线冲突`
            : errText.split(/\r?\n/)[0] || '转入候选失败';
          directPromoteErrors.set({
            ...untracked(directPromoteErrors),
            [`${root}\0${rid}`]:{
              requirement:rid,
              ...(singleTask?{task:singleTask}:{}),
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
    const wirePaths=Array.isArray(input.paths) && input.paths.length>0
      ? [...new Set(input.paths.map(p=>p.replace(/\\/g,'/').trim()).filter(Boolean))]
      : undefined;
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
