import {cleanup,computed,linkedSignal,signal,Text,untracked,View} from 'nsh';
import {
  Action,AppCheckbox,AppDialog,AppInput,AppProgress,AppScroll,AppSwitch,EmptyState,Glyph,IconButton,RadioGroup,RadioOption,StatusDot,
  captionClass,chatType,codeFont,createDelayedReveal,createRetainedOpen,createRetainedValue,dialogStyles,hapticImpact,layoutSpace,space,tabular,typeClass
} from '../../shared/ui';
import {
  defaultWorkspaceCommitMessage,parseWorkspaceChanges,repoBasename,reviewBlocksMerge,taskWorkspaceEntries,workspaceEntryPaths,
  type RepoStore,type WorkspaceChangeStatus
} from '../store/repoStore';
import type {PeerStore} from '../store/peerStore';
import {splitPathParts} from './inspectorShared';

function workspaceStatusBadge(status:WorkspaceChangeStatus):{label:string;bg:string;text:string}{
  switch(status){
    case 'A':return {label:'新增',bg:'bg-success/12',text:'text-success'};
    case 'D':return {label:'删除',bg:'bg-destructive/12',text:'text-destructive'};
    case 'R':return {label:'重命名',bg:'bg-primary/12',text:'text-primary'};
    case 'C':return {label:'复制',bg:'bg-primary/12',text:'text-primary'};
    case 'U':return {label:'冲突',bg:'bg-destructive/12',text:'text-destructive'};
    case '?':return {label:'未跟踪',bg:'bg-muted/80',text:'text-muted-foreground'};
    default:return {label:'修改',bg:'bg-warning/12',text:'text-warning'};
  }
}

function splitWorkspaceEntryPath(raw:string):{name:string;dir:string}{
  const trimmed=raw.replace(/\/+$/,'');
  if(!trimmed)return {name:raw,dir:''};
  const parts=splitPathParts(trimmed);
  return raw.endsWith('/')?{name:parts.name+'/',dir:parts.dir}:parts;
}

function CommitWorkspaceDialog(p:{repo:RepoStore;dialogWidth:(max:number)=>number;compact:()=>boolean}){
  const r=p.repo;
  const dlg=()=>r.commitWorkspaceDialog();
  const retained=createRetainedValue(dlg);
  const activeDlg=()=>retained.value();
  const targetRoot=()=>activeDlg()?.root??'';
  const targetRepo=()=>targetRoot()?r.repoFor(targetRoot()):null;
  const targetSnap=()=>targetRoot()?r.snapshots()[targetRoot()]??null:null;
  const targetReq=()=>{
    const rid=activeDlg()?.requirement;
    return rid?targetSnap()?.requirements.find(item=>item.id===rid):undefined;
  };
  const targetTasks=()=>{
    const rid=activeDlg()?.requirement;
    return rid?(targetSnap()?.tasks??[]).filter(item=>item.requirement===rid && !!item.enabled):[];
  };
  const changes=computed(()=>parseWorkspaceChanges(targetRepo()));
  const initialEntries=computed(()=>{
    const paths=activeDlg()?.initialPaths;
    return paths===undefined?null:taskWorkspaceEntries(untracked(changes),paths);
  });
  const entries=computed(()=>{
    const initial=initialEntries(),paths=activeDlg()?.initialPaths;
    if(!initial || !paths)return changes();
    const originals=new Map(initial.map(entry=>[entry.path,entry.origPath]));
    return taskWorkspaceEntries(changes(),paths)
      .filter(entry=>originals.has(entry.path) && originals.get(entry.path)===entry.origPath);
  });
  const selectedSet=linkedSignal<Set<string>>(()=>{
    const current=activeDlg();
    if(!current)return new Set();
    const list=untracked(entries);
    return new Set(list.map(item=>item.path));
  });
  const visibleSelected=computed(()=>{
    const valid=new Set(entries().map(item=>item.path));
    const next=new Set<string>();
    for(const path of selectedSet()){
      if(valid.has(path))next.add(path);
    }
    return next;
  });
  const message=linkedSignal<string>(()=>{
    const current=activeDlg();
    if(!current)return '';
    if(current.initialMessage!==undefined)return current.initialMessage;
    return untracked(()=>defaultWorkspaceCommitMessage(targetReq(),targetTasks(),targetRepo(),current.initialPaths));
  });
  const busy=()=>!!r.commitWorkspaceMode();
  const commitBusy=()=>r.commitWorkspaceMode()==='commit';
  const mergeBusy=()=>r.commitWorkspaceMode()==='commit-and-merge';
  const committing=()=>busy() || (!!targetRoot() && r.actionBusy('commit-workspace',targetRoot(),activeDlg()?.requirement??''));
  const branch=()=>targetRepo()?.branch?.trim()||'';
  const detached=()=>!!targetRepo() && !branch();
  const hasConflict=computed(()=>changes().some(item=>item.status==='U'));
  const readOnlyTarget=()=>r.disconnected() || r.repoReadOnly(targetRoot());
  const selectionHint=computed(()=>{
    const current=activeDlg();
    if(!current || current.initialPaths===undefined)return '';
    if(r.disconnected())return '连接已断开，请重新连接后再提交。';
    if(readOnlyTarget())return '当前仓库只读，无法提交。';
    if(!r.commitTargetValid(current))return '任务状态已变化，请关闭后重新打开任务。';
    if(!entries().length)return '当前工作区没有匹配的任务文件，请刷新后重新打开提交窗口。';
    if(visibleSelected().size!==selectedSet().size)return '所选文件已变化，请刷新工作区并重新选择。';
    return visibleSelected().size?'':'请至少选择一个任务文件。';
  });
  const allSelected=computed(()=>entries().length>0 && visibleSelected().size===entries().length);
  const targetRepoBusy=()=>!!targetRoot() && r.repoBusy(targetRoot());
  const canRefreshTarget=()=>targetRoot()===r.activeRepo() && !r.disconnected();
  const canSubmit=computed(()=>
    !busy()
    && !targetRepoBusy()
    && !detached()
    && !hasConflict()
    && !readOnlyTarget()
    && !selectionHint()
    && visibleSelected().size>0
    && message().trim().length>0
  );
  const canMergeAfterCommit=computed(()=>{
    const current=activeDlg();
    if(!current || current.initialPaths!==undefined || current.allowMergeCandidate===false)return false;
    const req=targetReq();
    const repo=targetRepo();
    if(!req || !repo || current.root!==r.activeRepo() || current.requirement!==r.requirement())return false;
    const exec=req.executionState??req.state;
    return req.state==='artifact_ready'
      && exec==='artifact_ready'
      && !reviewBlocksMerge(req)
      && !!req.candidate
      && !!req.branch
      && repo.branch===req.branch
      && allSelected()
      && (!r.busy() || committing())
      && (!targetRepoBusy() || committing());
  });

  function togglePath(path:string,checked:boolean){
    const next=new Set(visibleSelected());
    if(checked)next.add(path);
    else next.delete(path);
    selectedSet.set(next);
    if(r.commitWorkspaceError())r.clearCommitWorkspaceError();
  }

  function toggleAll(){
    if(allSelected()){
      selectedSet.set(new Set());
    }else{
      selectedSet.set(new Set(entries().map(item=>item.path)));
    }
    if(r.commitWorkspaceError())r.clearCommitWorkspaceError();
  }

  function submit(mergeAfterCommit:boolean){
    const current=dlg();
    if(!current || !canSubmit())return;
    hapticImpact('light');
    let paths:string[]|undefined;
    if(current.initialPaths!==undefined || !allSelected()){
      const picked=visibleSelected();
      paths=workspaceEntryPaths(entries().filter(entry=>picked.has(entry.path)));
      if(!paths.length)return;
    }
    void r.commitWorkspace({
      root:current.root,
      requirement:current.requirement??'',
      message:message(),
      ...(paths?{paths}:{}),
      mergeAfterCommit
    });
  }

  const title=()=>activeDlg()?.initialPaths!==undefined?'提交任务改动':'提交主工作区改动';
  return <AppDialog open={!!dlg()} testID="commit-workspace-dialog" accessibilityLabel={title()}
    padding={p.compact()?space.lg:space.xxl}
    closeOnEscape={!busy()} closeOnBackdropPress={!busy()}
    onOpenChange={e=>{if(!e.open && !busy())r.closeCommitWorkspaceDialog();}}
    onClose={retained.clear}
    cardStyle={{width:p.dialogWidth(540),maxHeight:'85%',overflow:'hidden',flexDirection:'column'}}>
    <If when={activeDlg()}>{current=><>
      <View class="py-3 border-b border-border/60" style={dialogStyles.header}>
        <View class="flex-1 gap-1" style={{minWidth:0}}>
          <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>
            {title()}
          </Text>
          <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
            <Text class={captionClass} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {repoBasename(current().root)}
            </Text>
            <View class={`flex-row items-center gap-1 px-2 py-1 rounded-[7px] ${detached()?'bg-warning/12':'bg-muted/75'}`}
              style={{maxWidth:'100%',minWidth:0,flexShrink:1}}>
              <View style={{flexShrink:0}}><Glyph name="branch" size={11} tone={detached()?'warning':'muted'}/></View>
              <Text class={`${typeClass.micro} ${detached()?'font-medium text-warning':'text-muted-foreground'}`}
                style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                {branch() || '游离 HEAD'}
              </Text>
            </View>
            <Text class={captionClass} style={tabular}>{entries().length+' 项改动'}</Text>
          </View>
        </View>
        <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
          <If when={canRefreshTarget()}>
            <IconButton size="md" touch={r.mobile} icon="refresh" label="刷新工作区"
              disabled={busy() || targetRepoBusy() || readOnlyTarget()} busy={r.actionBusy('refresh-workspace')}
              onPress={()=>void r.refreshWorkspace()}/>
          </If>
          <IconButton size="md" touch={r.mobile} icon="close" label="关闭提交改动"
            disabled={busy()} onPress={r.closeCommitWorkspaceDialog}/>
        </View>
      </View>

      <AppScroll style={{flexShrink:1,minHeight:0}} keyboardShouldPersistTaps={r.mobile?'handled':undefined}>
        <View class="py-4" style={dialogStyles.body}>
          <If when={detached()}>
            <View testID="commit-workspace-detached-warning"
              class={`flex-row items-start gap-2 rounded-[10px] border border-warning/35 bg-warning/10 ${layoutSpace.rowPad}`}>
              <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="warning"/></View>
              <Text class={`flex-1 ${typeClass.caption} text-foreground/90`} style={{minWidth:0}}>
                当前处于游离 HEAD，请先切换分支再提交。
              </Text>
            </View>
          </If>

          <If when={hasConflict()}>
            <View testID="commit-workspace-conflict-warning"
              class={`flex-row items-start gap-2 rounded-[10px] border border-destructive/35 bg-destructive/10 ${layoutSpace.rowPad}`}>
              <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="danger"/></View>
              <Text class={`flex-1 ${typeClass.caption} text-destructive`} style={{minWidth:0}}>
                存在未解决的冲突文件，请先解决后再提交。
              </Text>
            </View>
          </If>

          <If when={selectionHint()}>{hint=>
            <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-warning`}>{hint()}</Text>
          }</If>
          <If when={!entries().length && !selectionHint()}>
            <View class={`rounded-[10px] border border-border bg-sidebar/40 ${layoutSpace.rowPad}`}>
              <Text class={captionClass}>主工作区暂无未提交改动。</Text>
            </View>
          </If>
          <If when={entries().length>0}>
            <View class="gap-2">
              <View class="flex-row flex-wrap items-center justify-between gap-2">
                <Text class="text-foreground" style={{...dialogStyles.label,...tabular}}>
                  {'改动文件 ('+visibleSelected().size+'/'+entries().length+')'}
                </Text>
                <View testID="commit-workspace-toggle-all">
                  <Action variant="ghost" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile}
                    label={allSelected()?'取消全选':'全选'} disabled={busy()} onPress={toggleAll}/>
                </View>
              </View>
              <View class="rounded-[10px] border border-border bg-sidebar/40 p-1 gap-1" style={{minWidth:0}}>
                <Each of={entries()} key={item=>item.path}>{item=>{
                  const parts=()=>splitWorkspaceEntryPath(item().path);
                  const badge=()=>workspaceStatusBadge(item().status);
                  const checked=()=>visibleSelected().has(item().path);
                  return <AppCheckbox align="start" compact={r.mobile} touch={r.mobile}
                    checked={checked()} disabled={busy()}
                    accessibilityLabel={badge().label+' '+(item().origPath?item().origPath+' 到 ':'')+item().path}
                    onChange={e=>togglePath(item().path,e.checked)}
                    class="py-2" style={{minWidth:0}}>
                    <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
                      <View class="flex-1 gap-1" style={{minWidth:0}}>
                        <Text class={`${typeClass.caption} text-foreground`}
                          style={{...codeFont,minWidth:0,numberOfLines:current().initialPaths?undefined:1,textOverflow:'ellipsis'}}>
                          {parts().name}
                        </Text>
                        <If when={!!item().origPath || !!parts().dir}>
                          <Text class={`${typeClass.micro} text-muted-foreground`}
                            style={{...codeFont,minWidth:0,numberOfLines:current().initialPaths?undefined:1,textOverflow:'ellipsis'}}>
                            {item().origPath?`${item().origPath} -> ${item().path}`:parts().dir}
                          </Text>
                        </If>
                      </View>
                      <View class={`shrink-0 px-2 py-1 rounded-md ${badge().bg}`}>
                        <Text class={`${typeClass.micro} font-medium ${badge().text}`}>{badge().label}</Text>
                      </View>
                    </View>
                  </AppCheckbox>;
                }}</Each>
              </View>
            </View>
          </If>

          <View class="gap-2">
            <Text class="text-foreground" style={dialogStyles.label}>提交说明</Text>
            <AppInput testID="commit-workspace-message" multiline accessibilityLabel="提交说明"
              placeholder="例如：修复工作区提交校验"
              readonly={busy()}
              value={message()}
              onChange={e=>{
                message.set(e.value);
                if(r.commitWorkspaceError())r.clearCommitWorkspaceError();
              }}
              style={{minHeight:84,maxHeight:180}}/>
          </View>

          <If when={!!r.commitWorkspaceError()}>
            <Text testID="commit-workspace-error" accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>
              {r.commitWorkspaceError()}
            </Text>
          </If>
        </View>
      </AppScroll>

      <View class="border-t border-border/60" style={{...dialogStyles.actions,paddingTop:space.md,paddingBottom:space.md,paddingHorizontal:space.xl}}>
        <Action variant="ghost" touch={r.mobile} label="取消"
          disabled={busy()} onPress={r.closeCommitWorkspaceDialog}/>
        <If when={canMergeAfterCommit()} else={
          <View testID="commit-workspace-submit" style={{maxWidth:'100%'}}>
            <Action variant="primary" touch={r.mobile}
              label="提交改动" disabled={!canSubmit()} busy={commitBusy()} busyLabel="正在提交"
              onPress={()=>submit(false)}/>
          </View>
        }>
          <View testID="commit-workspace-submit" style={{maxWidth:'100%'}}>
            <Action variant="secondary" touch={r.mobile}
              label="提交改动" disabled={!canSubmit()} busy={commitBusy()} busyLabel="正在提交"
              onPress={()=>submit(false)}/>
          </View>
          <View testID="commit-workspace-submit-and-merge" style={{maxWidth:'100%'}}>
            <Action variant="primary" touch={r.mobile}
              label="提交并合并候选" disabled={!canSubmit()} busy={mergeBusy()} busyLabel="正在提交并合并"
              onPress={()=>submit(true)}/>
          </View>
        </If>
      </View>
    </>}</If>
  </AppDialog>;
}

/** Modal dialogs for adding local repositories, managing worktrees, committing workspace changes, and handing off sessions across peers. */
export function RepoDialogs(p:{
  repo:RepoStore;
  peerStore?:PeerStore;
  width:()=>number;
  compact:()=>boolean;
  onOpenRemoteSettings?:()=>void;
}){
  const r=p.repo;
  const local=!r.mobile && !r.isRemotePeer;
  const ps=p.peerStore;
  const addRepoRetained=createRetainedOpen(()=>r.addRepoOpen());
  const liveWorkspacesRepo=()=>r.workspacesRepo() || null;
  const retainedWorkspacesRepo=createRetainedValue(liveWorkspacesRepo);
  const activeWorkspacesRepo=()=>retainedWorkspacesRepo.value()??'';
  const handoff=()=>ps?.handoffDialog()??null;
  const retainedHandoff=createRetainedValue(handoff);
  const activeHandoff=()=>retainedHandoff.value();
  const canVerify=()=>activeHandoff()?.mode==='transfer';
  const handoffTargets=()=>ps && activeHandoff()?ps.handoffTargetsFor(activeHandoff()!.sourcePcId):[];
  const targetPc=linkedSignal(()=>{
    const dlg=activeHandoff();
    if(!dlg)return '';
    const list=untracked(()=>ps?ps.handoffTargetsFor(dlg.sourcePcId):[]);
    return list[0]?.pcId??'';
  });
  const selectedTargetPc=computed(()=>{
    const picked=targetPc();
    return picked && handoffTargets().some(item=>item.pcId===picked)?picked:'';
  });
  const remoteRoot=linkedSignal(()=>{void activeHandoff();return '';});
  const runVerify=linkedSignal(()=>{void activeHandoff();return false;});
  const refreshingWorkspaces=signal(false);
  const refreshingPeers=signal(false);
  let disposed=false;
  cleanup(()=>{disposed=true;});

  async function refreshWorkspaces(root:string){
    if(!root || r.disconnected() || refreshingWorkspaces())return;
    refreshingWorkspaces.set(true);
    try{
      await r.refresh(root);
    }finally{
      if(!disposed)refreshingWorkspaces.set(false);
    }
  }

  async function refreshHandoffPeers(){
    if(!ps || ps.handoffBusy() || refreshingPeers())return;
    refreshingPeers.set(true);
    try{
      await ps.refreshPeers();
    }finally{
      if(!disposed)refreshingPeers.set(false);
    }
  }

  const workspacesSnap=()=>activeWorkspacesRepo()?r.snapshots()[activeWorkspacesRepo()]??null:null;
  const showWorkspacesProgress=createDelayedReveal(()=>!!activeWorkspacesRepo() && r.repoLoading(activeWorkspacesRepo()) && !workspacesSnap());
  const workspacesMeta=()=>activeWorkspacesRepo()?r.repoFor(activeWorkspacesRepo()):null;
  const workspacesChangeCount=()=>parseWorkspaceChanges(workspacesMeta()).length;
  const idleSpacesCount=()=>(workspacesSnap()?.spaces??[]).filter(s=>!!s.idle && !s.active).length;
  const dialogWidth=(max:number)=>Math.min(max,Math.max(300,p.width()-space.gutter));
  const workspaceCardClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} gap-2`;

  return <>
    <AppDialog open={r.addRepoOpen()} testID="add-repo-dialog" accessibilityLabel="添加本地仓库" padding={p.compact()?space.lg:space.xxl}
      closeOnEscape={!r.addRepoLoading()} closeOnBackdropPress={!r.addRepoLoading()}
      onOpenChange={e=>{if(!e.open && !r.addRepoLoading())r.setAddRepoOpen(false);}}
      onClose={addRepoRetained.onClose}
      cardStyle={{width:dialogWidth(480),...dialogStyles.form}}>
      <If when={addRepoRetained.visible()}>
        <>
          <View class="flex-row items-center justify-between gap-2">
            <Text role="header" accessibilityLevel={2} class="flex-1 text-foreground" style={dialogStyles.title}>添加本地仓库</Text>
            <IconButton size="md" touch={r.mobile} icon="close" label="关闭添加仓库" disabled={r.addRepoLoading()} onPress={()=>r.setAddRepoOpen(false)}/>
          </View>
          <View class="gap-2">
            <Text class="text-foreground" style={dialogStyles.label}>Git 仓库路径</Text>
            <View class="flex-row items-center gap-2">
              <AppInput autoFocus autoCorrect={false} spellCheck={false} readonly={r.addRepoLoading()} class="flex-1" style={{minWidth:0}} accessibilityLabel="Git 仓库路径" placeholder="例如 D:\projects\my-app"
                submitBehavior="submit" onSubmit={()=>void r.submitAddRepo()}
                value={r.addRepoPath()} onChange={e=>r.setAddRepoPath(e.value)}/>
              <If when={local}>
                <IconButton size="md" touch={r.mobile} icon="folder" label={r.adding()==='pick'?'正在选择目录':'选择目录并添加仓库'}
                  busy={r.adding()==='pick'} disabled={r.addRepoLoading()} onPress={()=>void r.pickAndOpenRepo()}/>
              </If>
            </View>
          </View>
          <If when={r.addRepoError()}>
            {err=><Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>{err()}</Text>}
          </If>
          <View style={dialogStyles.actions}>
            <Action touch={r.mobile} variant="ghost" label="取消" disabled={r.addRepoLoading()} onPress={()=>r.setAddRepoOpen(false)}/>
            <Action touch={r.mobile} variant="primary" label="添加仓库" disabled={r.addRepoLoading() || !r.addRepoPath().trim()}
              busy={r.adding()==='open'} busyLabel="正在添加仓库" onPress={()=>void r.submitAddRepo()}/>
          </View>
        </>
      </If>
    </AppDialog>

    <AppDialog open={Boolean(liveWorkspacesRepo())} testID="repo-workspaces-dialog" accessibilityLabel="工作区管理" padding={p.compact()?space.lg:space.xxl}
      onOpenChange={e=>{if(!e.open)r.closeWorkspaces();}}
      onClose={retainedWorkspacesRepo.clear}
      cardStyle={{width:dialogWidth(560),maxHeight:'80%',overflow:'hidden',flexDirection:'column'}}>
      <If when={retainedWorkspacesRepo.value()}>
        {repoRoot=><>
          <View class="py-3" style={dialogStyles.header}>
            <View class="flex-1 gap-1" style={{minWidth:0}}>
              <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>
                {repoBasename(repoRoot())+' · 工作区管理'}
              </Text>
              <Text class={captionClass} style={{...dialogStyles.description,...codeFont,numberOfLines:1,textOverflow:'ellipsis'}}>
                {repoRoot()}
              </Text>
            </View>
            <If when={local}>
              <IconButton size="md" touch={r.mobile} icon="folder" disabled={r.readOnly()} busy={r.actionBusy('reveal',repoRoot(),'')}
                label="打开仓库目录" onPress={()=>{if(r.workspacesRepo())void r.reveal();}}/>
            </If>
            <IconButton size="md" touch={r.mobile} icon="close" label="关闭工作区管理" onPress={r.closeWorkspaces}/>
          </View>
          <AppScroll style={{flexShrink:1,minHeight:0}}>
            <View class="pb-5" style={dialogStyles.body}>
              <If when={workspacesSnap()}><View class={workspaceCardClass}>
                <View class="flex-row flex-wrap items-center justify-between gap-2">
                  <View class="gap-1" style={{minWidth:0}}>
                    <View class="flex-row flex-wrap items-center gap-1" style={{minWidth:0}}>
                      <Text class="text-foreground" style={chatType.role}>
                        {workspacesMeta()?.branch || '游离 HEAD'}
                      </Text>
                      <Text class={captionClass}>·</Text>
                      <Text class="text-foreground" style={{...chatType.role,...(workspacesMeta()?.head?codeFont:{})}}>
                        {workspacesMeta()?.head?.slice(0,12) || '尚无提交'}
                      </Text>
                    </View>
                    <Text class={captionClass} style={tabular}>
                      {workspacesChangeCount()>0?workspacesChangeCount()+' 项本地改动':'工作区干净'}
                    </Text>
                  </View>
                  <View class="flex-row flex-wrap items-center gap-2" style={{maxWidth:'100%'}}>
                    <If when={workspacesChangeCount()>0 && !r.disconnected() && !r.repoReadOnly(repoRoot())}>
                      <View testID="workspaces-commit-button">
                        <Action size={r.mobile?'md':'sm'} variant="tonal" compact={!r.mobile} touch={r.mobile}
                          label="提交改动"
                          disabled={r.repoBusy(repoRoot())}
                          onPress={()=>{
                            const root=r.workspacesRepo();
                            if(!root)return;
                            r.closeWorkspaces();
                            r.openCommitWorkspaceDialog({root});
                          }}/>
                      </View>
                    </If>
                    <If when={idleSpacesCount()>0}>
                      <Action size={r.mobile?'md':'sm'} variant="ghost" touch={r.mobile} busy={r.actionBusy('prune-worktrees',repoRoot(),'')} busyLabel="清理中" label={'清理闲置 ('+idleSpacesCount()+')'} disabled={r.readOnly()}
                        onPress={()=>{if(r.workspacesRepo())void r.pruneWorktrees(repoRoot());}}/>
                    </If>
                  </View>
                </View>
              </View></If>
              <If when={showWorkspacesProgress()}><AppProgress class="w-full" indeterminate accessibilityLabel="正在读取工作区"/></If>
              <If when={!!r.workspacesError()}>
                <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>{r.workspacesError()}</Text>
              </If>
              <If when={!!workspacesSnap() && !workspacesSnap()?.spaces.length}>
                <View class="rounded-[10px] border border-border bg-card">
                  <EmptyState
                    testID="workspaces-empty"
                    compact
                    icon="system"
                    title="暂无隔离工作区"
                    description="会话并行修改代码时会自动创建隔离工作区，并在这里展示。"
                    actionLabel={!r.disconnected()?'刷新工作区':undefined}
                    actionVariant="secondary"
                    actionBusy={refreshingWorkspaces() || r.repoLoading(repoRoot())}
                    actionDisabled={refreshingWorkspaces() || r.repoLoading(repoRoot()) || r.repoBusy(repoRoot())}
                    onAction={!r.disconnected()?()=>void refreshWorkspaces(repoRoot()):undefined}/>
                </View>
              </If>
              <If when={!!workspacesSnap()?.spaces.length}>
                <Text class={captionClass}>删除或清理工作区后，未提交改动无法恢复。</Text>
              </If>
              <Each of={workspacesSnap()?.spaces??[]} key={ws=>ws.id}>{ws=>
                <View class={workspaceCardClass}>
                  <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                    <Text class={`flex-1 ${typeClass.label} text-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {(ws().goal?ws().goal+' · ':'')+ws().status}
                    </Text>
                    <Text class={`${captionClass} shrink-0`}>{ws().active?'运行中':ws().idle?'闲置':'待审查合并'}</Text>
                  </View>
                  <Text class={captionClass} style={{...codeFont,minWidth:0}}>{ws().dir}</Text>
                  <View class="flex-row flex-wrap items-center gap-2">
                    <If when={local}>
                      <IconButton size={r.mobile?'md':'sm'} touch={r.mobile} icon="folder" disabled={r.readOnly()} busy={r.actionBusy('reveal',repoRoot(),ws().id)}
                        label={r.actionBusy('reveal',repoRoot(),ws().id)?'正在打开目录':'打开工作区目录'} onPress={()=>{if(r.workspacesRepo())void r.reveal(ws().id);}}/>
                    </If>
                    <Action size={r.mobile?'md':'sm'} touch={r.mobile} variant="danger-text" busy={r.actionBusy('remove-worktree',repoRoot(),ws().id)} busyLabel="删除中" label="删除工作区" hint={ws().active?'运行中，无法删除':undefined} disabled={!!ws().active || r.readOnly()}
                      onPress={()=>{if(r.workspacesRepo())void r.removeWorktree(repoRoot(),ws().id);}}/>
                  </View>
                </View>
              }</Each>
            </View>
          </AppScroll>
        </>}
      </If>
    </AppDialog>

    <AppDialog open={!!handoff()} testID="peer-handoff-dialog"
      accessibilityLabel={activeHandoff()?.mode==='patch'?'仅投递补丁':'迁移会话'}
      padding={p.compact()?space.lg:space.xxl}
      closeOnEscape={!ps?.handoffBusy()} closeOnBackdropPress={!ps?.handoffBusy()}
      onOpenChange={e=>{if(!e.open && !ps?.handoffBusy())ps?.closeHandoffDialog();}}
      onClose={retainedHandoff.clear}
      cardStyle={{width:dialogWidth(480),maxHeight:'85%',overflow:'hidden',flexDirection:'column'}}>
      <If when={activeHandoff()}>
        {dlg=><>
          <View class="py-2 border-b border-border/60" style={dialogStyles.header}>
            <Text role="header" accessibilityLevel={2} class="flex-1 text-foreground" style={dialogStyles.title}>
              {dlg().mode==='patch'?'仅投递补丁':'迁移会话'}
            </Text>
            <IconButton size="md" touch={r.mobile} icon="close" label={dlg().mode==='patch'?'关闭投递补丁':'关闭迁移会话'} disabled={ps?.handoffBusy()} onPress={()=>ps?.closeHandoffDialog()}/>
          </View>
          <AppScroll style={{flexShrink:1,minHeight:0}} keyboardShouldPersistTaps={r.mobile?'handled':undefined}>
            <View class="py-4" style={{...dialogStyles.body,gap:space.lg}}>
              <Text class={captionClass} style={dialogStyles.description}>
                {dlg().mode==='patch'
                  ? '候选补丁将应用到目标 PC 的工作区，当前 PC 会话仍可继续编辑。'
                  : '会话、历史记录与代码改动将迁至目标 PC，当前 PC 会话转为只读。'}
              </Text>
              <View class="gap-2">
                <View class="flex-row flex-wrap items-center justify-between gap-2">
                  <Text class="text-foreground" style={dialogStyles.label}>目标 PC</Text>
                  <If when={!!ps}>
                    <Action variant="ghost" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile}
                      leadingIcon="refresh" label="刷新"
                      busy={refreshingPeers()} busyLabel="刷新中"
                      disabled={ps?.handoffBusy() || refreshingPeers()}
                      onPress={()=>void refreshHandoffPeers()}/>
                  </If>
                </View>
                <If when={handoffTargets().length>0} else={
                  <View class="rounded-[10px] border border-border bg-card">
                    <EmptyState
                      testID="handoff-targets-empty"
                      compact
                      icon="remote"
                      title="暂无在线的自有 PC"
                      description="配对目标 PC 并保持在线后，可在此选择跨机目标。"
                      actionLabel={p.onOpenRemoteSettings?'前往远程设置':'刷新列表'}
                      actionVariant="secondary"
                      actionBusy={!p.onOpenRemoteSettings && refreshingPeers()}
                      actionDisabled={ps?.handoffBusy() || (!p.onOpenRemoteSettings && refreshingPeers())}
                      onAction={p.onOpenRemoteSettings
                        ? ()=>{
                          if(ps?.handoffBusy())return;
                          ps?.closeHandoffDialog();
                          p.onOpenRemoteSettings?.();
                        }
                        : ()=>void refreshHandoffPeers()}/>
                  </View>
                }>
                  <RadioGroup accessibilityLabel="目标 PC" class="gap-2">
                    <Each of={handoffTargets()} key={item=>item.pcId}>
                      {item=><RadioOption
                        checked={selectedTargetPc()===item().pcId}
                        disabled={ps?.handoffBusy()}
                        label={item().name+' ('+(item().linkMode==='direct'?'直连':'隧道')+')'}
                        onSelect={()=>{if(!ps?.handoffBusy())targetPc.set(item().pcId);}}/>}
                    </Each>
                  </RadioGroup>
                </If>
              </View>
              <View class="gap-2">
                <Text class="text-foreground" style={dialogStyles.label}>目标仓库路径（可选）</Text>
                <AppInput autoCorrect={false} spellCheck={false} readonly={ps?.handoffBusy()} accessibilityLabel="目标仓库路径" placeholder="留空自动匹配同一仓库"
                  value={remoteRoot()} onChange={e=>remoteRoot.set(e.value)}/>
              </View>
              <If when={canVerify()}>
                <View class={`rounded-[10px] border border-border bg-card ${layoutSpace.rowPad}`}>
                  <AppSwitch disabled={ps?.handoffBusy()} accessibilityLabel="迁移后立即在目标 PC 验证候选" checked={runVerify()} onChange={e=>runVerify.set(e.checked)}>
                    <Text class="flex-1 text-foreground" style={{...dialogStyles.label,minWidth:0}}>迁移后立即在目标 PC 验证候选</Text>
                  </AppSwitch>
                </View>
              </If>
              <If when={ps?.handoffError()}>
                {err=><Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>{err()}</Text>}
              </If>
            </View>
          </AppScroll>
          <View class="border-t border-border/60" style={{...dialogStyles.actions,paddingTop:space.md,paddingBottom:space.md,paddingHorizontal:space.xl}}>
            <Action touch={r.mobile} variant="ghost" label="取消" disabled={ps?.handoffBusy()} onPress={()=>ps?.closeHandoffDialog()}/>
            <Action touch={r.mobile} variant="primary"
              label={dlg().mode==='patch'?'投递补丁':'迁移会话'}
              busy={ps?.handoffBusy()}
              busyLabel={dlg().mode==='patch'?'正在投递补丁':'正在迁移会话'}
              disabled={ps?.handoffBusy() || !selectedTargetPc()}
              onPress={()=>{
                const live=handoff();
                const targetId=selectedTargetPc();
                if(!live || !targetId)return;
                void ps?.executeHandoff({
                  mode:live.mode,
                  sourcePcId:live.sourcePcId,
                  root:live.root,
                  requirement:live.requirement,
                  candidate:live.candidate,
                  targetPcId:targetId,
                  remoteRoot:remoteRoot(),
                  runVerify:canVerify() && runVerify()
                });
              }}/>
          </View>
        </>}
      </If>
    </AppDialog>

    <CommitWorkspaceDialog repo={r} dialogWidth={dialogWidth} compact={p.compact}/>
  </>;
}
