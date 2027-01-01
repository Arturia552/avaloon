import {computed,linkedSignal,Text,untracked,View} from 'nsh';
import {
  Action,AppCheckbox,AppDialog,AppInput,AppProgress,AppScroll,AppSwitch,Glyph,IconButton,RadioGroup,RadioOption,StatusDot,
  captionClass,chatType,codeFont,dialogStyles,hapticImpact,layoutSpace,space,tabular,typeClass,typeScale
} from '../../shared/ui';
import {
  defaultWorkspaceCommitMessage,matchWorkspacePaths,parseWorkspaceChanges,repoBasename,reviewBlocksMerge,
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
  const targetRoot=()=>dlg()?.root??'';
  const targetRepo=()=>targetRoot()?r.repoFor(targetRoot()):null;
  const targetSnap=()=>targetRoot()?r.snapshots()[targetRoot()]??null:null;
  const targetReq=()=>{
    const rid=dlg()?.requirement;
    return rid?targetSnap()?.requirements.find(item=>item.id===rid):undefined;
  };
  const targetTasks=()=>{
    const rid=dlg()?.requirement;
    return rid?(targetSnap()?.tasks??[]).filter(item=>item.requirement===rid && !!item.enabled):[];
  };
  const entries=computed(()=>parseWorkspaceChanges(targetRepo()));
  const selectedSet=linkedSignal<Set<string>>(()=>{
    const current=dlg();
    if(!current)return new Set();
    const list=untracked(entries);
    if(current.initialPaths?.length){
      const matched=matchWorkspacePaths(list,current.initialPaths);
      if(matched.length>0)return new Set(matched);
    }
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
    const current=dlg();
    if(!current)return '';
    if(current.initialMessage!==undefined)return current.initialMessage;
    return untracked(()=>defaultWorkspaceCommitMessage(targetReq(),targetTasks(),targetRepo(),current.initialPaths));
  });
  const busy=()=>!!r.commitWorkspaceMode();
  const commitBusy=()=>r.commitWorkspaceMode()==='commit';
  const mergeBusy=()=>r.commitWorkspaceMode()==='commit-and-merge';
  const committing=()=>busy() || (!!targetRoot() && r.actionBusy('commit-workspace',targetRoot(),dlg()?.requirement??''));
  const branch=()=>targetRepo()?.branch?.trim()||'';
  const detached=()=>!!targetRepo() && !branch();
  const hasConflict=computed(()=>entries().some(item=>item.status==='U'));
  const allSelected=computed(()=>entries().length>0 && visibleSelected().size===entries().length);
  const readOnlyTarget=()=>r.disconnected() || r.repoReadOnly(targetRoot());
  const targetRepoBusy=()=>!!targetRoot() && r.repoBusy(targetRoot());
  const canRefreshTarget=()=>targetRoot()===r.activeRepo() && !r.disconnected();
  const canSubmit=computed(()=>
    !busy()
    && !targetRepoBusy()
    && !detached()
    && !hasConflict()
    && !readOnlyTarget()
    && visibleSelected().size>0
    && message().trim().length>0
  );
  const canMergeAfterCommit=computed(()=>{
    const current=dlg();
    if(!current || current.allowMergeCandidate===false)return false;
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
    if(!allSelected()){
      const picked=visibleSelected();
      const collected:string[]=[];
      for(const entry of entries()){
        if(!picked.has(entry.path))continue;
        collected.push(entry.path);
        if(entry.origPath)collected.push(entry.origPath);
      }
      paths=collected;
    }
    void r.commitWorkspace({
      root:current.root,
      requirement:current.requirement??'',
      message:message(),
      ...(paths?{paths}:{}),
      mergeAfterCommit
    });
  }

  return <AppDialog open={!!dlg()} testID="commit-workspace-dialog" accessibilityLabel="提交主工作区改动"
    padding={p.compact()?space.lg:space.xxl}
    closeOnEscape={!busy()} closeOnBackdropPress={!busy()}
    onOpenChange={e=>{if(!e.open && !busy())r.closeCommitWorkspaceDialog();}}
    cardStyle={{width:p.dialogWidth(540),maxHeight:'85%',overflow:'hidden',flexDirection:'column'}}>
    <If when={dlg()}>{current=><>
      <View class="py-3 border-b border-border/60" style={dialogStyles.header}>
        <View class="flex-1 gap-1" style={{minWidth:0}}>
          <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>
            提交主工作区改动
          </Text>
          <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
            <Text class={captionClass} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {repoBasename(current().root)}
            </Text>
            <View class={`flex-row items-center gap-1 px-2 py-0.5 rounded-[7px] ${detached()?'bg-warning/12':'bg-muted/75'}`}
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
            <IconButton size="md" touch={p.compact()} icon="refresh" label="刷新工作区"
              disabled={busy() || targetRepoBusy() || readOnlyTarget()} busy={r.actionBusy('refresh-workspace')}
              onPress={()=>void r.refreshWorkspace()}/>
          </If>
          <IconButton size="md" touch={p.compact()} icon="close" label="关闭提交改动"
            disabled={busy()} onPress={r.closeCommitWorkspaceDialog}/>
        </View>
      </View>

      <AppScroll style={{flexShrink:1}}>
        <View class="py-4" style={dialogStyles.body}>
          <If when={detached()}>
            <View testID="commit-workspace-detached-warning"
              class={`flex-row items-start gap-2 rounded-[10px] border border-warning/35 bg-warning/10 ${layoutSpace.rowPad}`}>
              <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="warning"/></View>
              <Text class={`flex-1 ${typeClass.caption} text-foreground/90`} style={{minWidth:0}}>
                当前处于游离 HEAD，请先切换到目标分支后再提交主工作区改动。
              </Text>
            </View>
          </If>

          <If when={hasConflict()}>
            <View testID="commit-workspace-conflict-warning"
              class={`flex-row items-start gap-2 rounded-[10px] border border-destructive/35 bg-destructive/10 ${layoutSpace.rowPad}`}>
              <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="danger"/></View>
              <Text class={`flex-1 ${typeClass.caption} text-destructive`} style={{minWidth:0}}>
                工作区存在未解决冲突的文件，请先解决冲突后再提交。
              </Text>
            </View>
          </If>

          <If when={entries().length>0} else={
            <View class={`rounded-[10px] border border-border bg-sidebar/40 ${layoutSpace.rowPad}`}>
              <Text class={captionClass}>当前主工作区没有未提交改动。</Text>
            </View>
          }>
            <View class="gap-2">
              <View class="flex-row items-center justify-between gap-2">
                <Text class="text-foreground" style={{...dialogStyles.label,...tabular}}>
                  {'改动文件 ('+visibleSelected().size+'/'+entries().length+')'}
                </Text>
                <View testID="commit-workspace-toggle-all">
                  <Action variant="ghost" size="sm" compact touch={p.compact()}
                    label={allSelected()?'取消全选':'全选'} disabled={busy()} onPress={toggleAll}/>
                </View>
              </View>
              <View class="rounded-[10px] border border-border bg-sidebar/40 p-1 gap-1" style={{minWidth:0}}>
                <Each of={entries()} key={item=>item.path}>{item=>{
                  const parts=()=>splitWorkspaceEntryPath(item().path);
                  const badge=()=>workspaceStatusBadge(item().status);
                  const checked=()=>visibleSelected().has(item().path);
                  return <AppCheckbox align="start" compact={p.compact()} touch={p.compact()}
                    checked={checked()} disabled={busy()}
                    accessibilityLabel={badge().label+' '+item().path}
                    onChange={e=>togglePath(item().path,e.checked)}
                    class="py-1.5" style={{minWidth:0}}>
                    <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
                      <View class="flex-1 gap-0.5" style={{minWidth:0}}>
                        <Text class={`${typeClass.caption} text-foreground`}
                          style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {parts().name}
                        </Text>
                        <If when={!!item().origPath || !!parts().dir}>
                          <Text class={`${typeClass.micro} text-muted-foreground`}
                            style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                            {item().origPath?`${item().origPath} -> ${item().path}`:parts().dir}
                          </Text>
                        </If>
                      </View>
                      <View class={`shrink-0 px-1.5 py-0.5 rounded ${badge().bg}`}>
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
              placeholder="输入本次提交说明（支持中英文与多行）"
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
        <Action variant="ghost" size={p.compact()?'md':'sm'} touch={p.compact()} label="取消"
          disabled={busy()} onPress={r.closeCommitWorkspaceDialog}/>
        <If when={canMergeAfterCommit()} else={
          <View testID="commit-workspace-submit">
            <Action variant="primary" size={p.compact()?'md':'sm'} touch={p.compact()}
              label="提交改动" disabled={!canSubmit()} busy={commitBusy()} busyLabel="正在提交"
              onPress={()=>submit(false)}/>
          </View>
        }>
          <View testID="commit-workspace-submit">
            <Action variant="secondary" size={p.compact()?'md':'sm'} touch={p.compact()}
              label="提交改动" disabled={!canSubmit()} busy={commitBusy()} busyLabel="正在提交"
              onPress={()=>submit(false)}/>
          </View>
          <View testID="commit-workspace-submit-and-merge">
            <Action variant="primary" size={p.compact()?'md':'sm'} touch={p.compact()}
              label="提交并合并候选" disabled={!canSubmit()} busy={mergeBusy()} busyLabel="正在提交并合并"
              onPress={()=>submit(true)}/>
          </View>
        </If>
      </View>
    </>}</If>
  </AppDialog>;
}

/** Modal dialogs for adding local repositories, managing worktrees, committing workspace changes, and handing off sessions across peers. */
export function RepoDialogs(p:{repo:RepoStore;peerStore?:PeerStore;width:()=>number;compact:()=>boolean}){
  const r=p.repo;
  const local=!r.mobile && !r.isRemotePeer;
  const ps=p.peerStore;
  const handoff=()=>ps?.handoffDialog()??null;
  const canVerify=()=>handoff()?.mode==='transfer';
  const handoffTargets=()=>ps && handoff()?ps.handoffTargetsFor(handoff()!.sourcePcId):[];
  const targetPc=linkedSignal(()=>{
    const dlg=handoff();
    if(!dlg)return '';
    const list=ps?ps.handoffTargetsFor(dlg.sourcePcId):[];
    return list[0]?.pcId??'';
  });
  const remoteRoot=linkedSignal(()=>{void handoff();return '';});
  const runVerify=linkedSignal(()=>{void handoff();return false;});
  const workspacesSnap=()=>r.workspacesRepo()?r.snapshots()[r.workspacesRepo()]??null:null;
  const workspacesMeta=()=>r.repoFor(r.workspacesRepo());
  const workspacesChangeCount=()=>parseWorkspaceChanges(workspacesMeta()).length;
  const idleSpacesCount=()=>(workspacesSnap()?.spaces??[]).filter(s=>!!s.idle && !s.active).length;
  const dialogWidth=(max:number)=>Math.min(max,Math.max(300,p.width()-space.gutter));
  const workspaceCardClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} gap-2`;

  return <>
    <AppDialog open={r.addRepoOpen()} testID="add-repo-dialog" accessibilityLabel="添加本地仓库" padding={p.compact()?space.lg:space.xxl}
      closeOnEscape={!r.addRepoLoading()} closeOnBackdropPress={!r.addRepoLoading()}
      onOpenChange={e=>{if(!e.open && !r.addRepoLoading())r.setAddRepoOpen(false);}}
      cardStyle={{width:dialogWidth(480),...dialogStyles.form}}>
      <If when={r.addRepoOpen()}>
        <>
          <View class="flex-row items-center justify-between gap-2">
            <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>添加本地仓库</Text>
            <IconButton size="md" touch={p.compact()} icon="close" label="关闭添加仓库" disabled={r.addRepoLoading()} onPress={()=>r.setAddRepoOpen(false)}/>
          </View>
          <View class="gap-2">
            <Text class="text-foreground" style={dialogStyles.label}>Git 仓库路径</Text>
            <View class="flex-row items-center gap-2">
              <AppInput autoFocus autoCorrect={false} spellCheck={false} class="flex-1" style={{minWidth:0}} accessibilityLabel="Git 仓库路径" placeholder="例如 D:\projects\my-app"
                submitBehavior="submit" onSubmit={()=>void r.submitAddRepo()}
                value={r.addRepoPath()} onChange={e=>r.setAddRepoPath(e.value)}/>
              <If when={local}>
                <IconButton size="md" touch={p.compact()} icon="folder" label={r.adding()==='pick'?'正在选择目录':'选择目录并添加仓库'}
                  busy={r.adding()==='pick'} disabled={r.addRepoLoading()} onPress={()=>void r.pickAndOpenRepo()}/>
              </If>
            </View>
          </View>
          <If when={r.addRepoError()}>
            {err=><Text class="text-destructive" style={{...typeScale.label,fontWeight:400}}>{err()}</Text>}
          </If>
          <View style={dialogStyles.actions}>
            <Action variant="ghost" label="取消" disabled={r.addRepoLoading()} onPress={()=>r.setAddRepoOpen(false)}/>
            <Action variant="primary" label="添加仓库" disabled={r.addRepoLoading() || !r.addRepoPath().trim()}
              busy={r.adding()==='open'} busyLabel="正在添加仓库" onPress={()=>void r.submitAddRepo()}/>
          </View>
        </>
      </If>
    </AppDialog>

    <AppDialog open={!!r.workspacesRepo()} testID="repo-workspaces-dialog" accessibilityLabel="工作区管理" padding={p.compact()?space.lg:space.xxl}
      onOpenChange={e=>{if(!e.open)r.closeWorkspaces();}}
      cardStyle={{width:dialogWidth(560),maxHeight:'80%',overflow:'hidden',flexDirection:'column'}}>
      <If when={!!r.workspacesRepo()}>
        <>
          <View class="py-3" style={dialogStyles.header}>
            <View class="flex-1 gap-1" style={{minWidth:0}}>
              <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>
                {repoBasename(r.workspacesRepo())+' · 工作区管理'}
              </Text>
              <Text class={captionClass} style={{...dialogStyles.description,numberOfLines:1,textOverflow:'ellipsis'}}>
                {r.workspacesRepo()}
              </Text>
            </View>
            <If when={local}>
              <IconButton size="md" touch={p.compact()} icon="folder" disabled={r.readOnly()} busy={r.actionBusy('reveal',r.workspacesRepo(),'')}
                label="打开仓库目录" onPress={()=>void r.reveal()}/>
            </If>
            <IconButton size="md" touch={p.compact()} icon="close" label="关闭工作区管理" onPress={r.closeWorkspaces}/>
          </View>
          <AppScroll style={{flexShrink:1}}>
            <View class="pb-5" style={dialogStyles.body}>
              <If when={workspacesSnap()}><View class={workspaceCardClass}>
                <View class="flex-row flex-wrap items-center justify-between gap-2">
                  <View class="gap-1">
                    <Text class="text-foreground" style={chatType.role}>
                      {(workspacesMeta()?.branch || '游离 HEAD')+' · '+(workspacesMeta()?.head?.slice(0,12) || '尚无提交')}
                    </Text>
                    <Text class={captionClass}>
                      {workspacesChangeCount()>0?workspacesChangeCount()+' 项本地改动':'工作区干净'}
                    </Text>
                  </View>
                  <View class="flex-row flex-wrap items-center gap-2">
                    <If when={workspacesChangeCount()>0 && !r.disconnected() && !r.repoReadOnly(r.workspacesRepo())}>
                      <View testID="workspaces-commit-button">
                        <Action size="sm" variant="tonal" compact touch={p.compact()}
                          label="提交改动"
                          disabled={r.repoBusy(r.workspacesRepo())}
                          onPress={()=>{
                            const root=r.workspacesRepo();
                            r.closeWorkspaces();
                            r.openCommitWorkspaceDialog({root});
                          }}/>
                      </View>
                    </If>
                    <If when={idleSpacesCount()>0}>
                      <Action size="sm" variant="ghost" busy={r.actionBusy('prune-worktrees',r.workspacesRepo(),'')} busyLabel="清理中" label={'清理闲置 ('+idleSpacesCount()+')'} disabled={r.readOnly()}
                        onPress={()=>void r.pruneWorktrees(r.workspacesRepo())}/>
                    </If>
                  </View>
                </View>
              </View></If>
              <If when={r.repoLoading(r.workspacesRepo())}><AppProgress class="w-full" indeterminate accessibilityLabel="正在读取工作区"/></If>
              <If when={!!r.workspacesError()}>
                <Text class="text-destructive" style={{...typeScale.label,fontWeight:400}}>{r.workspacesError()}</Text>
              </If>
              <If when={!!workspacesSnap() && !workspacesSnap()?.spaces.length}>
                <Text class={captionClass}>暂无隔离工作区</Text>
              </If>
              <If when={!!workspacesSnap()?.spaces.length}>
                <Text class={captionClass}>删除或清理工作区后，未提交的改动无法恢复。</Text>
              </If>
              <Each of={workspacesSnap()?.spaces??[]} key={ws=>ws.id}>{ws=>
                <View class={workspaceCardClass}>
                  <View class="flex-row items-center justify-between gap-2">
                    <Text class={`flex-1 ${typeClass.label} text-foreground`} style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                      {(ws().goal?ws().goal+' · ':'')+ws().status}
                    </Text>
                    <Text class={captionClass}>{ws().active?'运行中':ws().idle?'闲置':'待审查合并'}</Text>
                  </View>
                  <Text class={captionClass}>{ws().dir}</Text>
                  <View class="flex-row flex-wrap items-center gap-2">
                    <If when={local}>
                      <IconButton size="sm" touch={p.compact()} icon="folder" disabled={r.readOnly()} busy={r.actionBusy('reveal',r.workspacesRepo(),ws().id)}
                        label={r.actionBusy('reveal',r.workspacesRepo(),ws().id)?'正在打开目录':'打开工作区目录'} onPress={()=>void r.reveal(ws().id)}/>
                    </If>
                    <Action size="sm" variant="danger-text" busy={r.actionBusy('remove-worktree',r.workspacesRepo(),ws().id)} busyLabel="删除中" label="删除工作区" hint={ws().active?'运行中，无法删除':undefined} disabled={!!ws().active || r.readOnly()}
                      onPress={()=>void r.removeWorktree(r.workspacesRepo(),ws().id)}/>
                  </View>
                </View>
              }</Each>
            </View>
          </AppScroll>
        </>
      </If>
    </AppDialog>

    <AppDialog open={!!handoff()} testID="peer-handoff-dialog"
      accessibilityLabel={handoff()?.mode==='patch'?'仅投递补丁':'迁移会话'}
      padding={p.compact()?space.lg:space.xxl}
      closeOnEscape={!ps?.handoffBusy()} closeOnBackdropPress={!ps?.handoffBusy()}
      onOpenChange={e=>{if(!e.open)ps?.closeHandoffDialog();}}
      cardStyle={{width:dialogWidth(480),...dialogStyles.form}}>
      <If when={handoff()}>
        {dlg=><>
          <View class="flex-row items-center justify-between gap-2">
            <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>
              {dlg().mode==='patch'?'仅投递补丁':'迁移会话'}
            </Text>
            <IconButton size="md" touch={p.compact()} icon="close" label={dlg().mode==='patch'?'关闭投递补丁':'关闭迁移会话'} disabled={ps?.handoffBusy()} onPress={()=>ps?.closeHandoffDialog()}/>
          </View>
          <Text class={captionClass} style={dialogStyles.description}>
            {dlg().mode==='patch'
              ? '候选补丁将应用到目标 PC 的工作区。原 PC 上的会话仍可编辑。'
              : '会话、对话历史和代码改动将迁至目标 PC。原 PC 上的会话将转为只读。'}
          </Text>
          <View class="gap-2">
            <Text class="text-foreground" style={dialogStyles.label}>目标 PC</Text>
            <If when={handoffTargets().length>0} else={<Text class={captionClass} style={dialogStyles.description}>暂无在线的自有 PC。请在「设置 - 远程访问」配对并保持目标 PC 在线。</Text>}>
              <RadioGroup accessibilityLabel="目标 PC" class="gap-2">
                <Each of={handoffTargets()} key={item=>item.pcId}>
                  {item=><RadioOption
                    checked={targetPc()===item().pcId}
                    label={item().name+' ('+(item().linkMode==='direct'?'直连':'隧道')+')'}
                    onSelect={()=>targetPc.set(item().pcId)}/>}
                </Each>
              </RadioGroup>
            </If>
          </View>
          <View class="gap-2">
            <Text class="text-foreground" style={dialogStyles.label}>目标仓库路径（可选）</Text>
            <AppInput autoCorrect={false} spellCheck={false} accessibilityLabel="目标仓库路径" placeholder="留空自动匹配同一仓库"
              value={remoteRoot()} onChange={e=>remoteRoot.set(e.value)}/>
          </View>
          <If when={canVerify()}>
            <View class={`rounded-[10px] border border-border bg-card ${layoutSpace.rowPad}`}>
              <AppSwitch accessibilityLabel="迁移后立即在目标 PC 验证候选" checked={runVerify()} onChange={e=>runVerify.set(e.checked)}>
                <Text class="flex-1 text-foreground" style={{...dialogStyles.label,minWidth:0}}>迁移后立即在目标 PC 验证候选</Text>
              </AppSwitch>
            </View>
          </If>
          <If when={ps?.handoffError()}>
            {err=><Text class="text-destructive" style={{...typeScale.label,fontWeight:400}}>{err()}</Text>}
          </If>
          <View style={dialogStyles.actions}>
            <Action variant="ghost" label="取消" disabled={ps?.handoffBusy()} onPress={()=>ps?.closeHandoffDialog()}/>
            <Action variant="primary"
              label={dlg().mode==='patch'?'投递补丁':'迁移会话'}
              busy={ps?.handoffBusy()}
              busyLabel={dlg().mode==='patch'?'正在投递补丁':'正在迁移会话'}
              disabled={ps?.handoffBusy() || !targetPc()}
              onPress={()=>void ps?.executeHandoff({
                mode:dlg().mode,
                sourcePcId:dlg().sourcePcId,
                root:dlg().root,
                requirement:dlg().requirement,
                candidate:dlg().candidate,
                targetPcId:targetPc(),
                remoteRoot:remoteRoot(),
                runVerify:canVerify() && runVerify()
              })}/>
          </View>
        </>}
      </If>
    </AppDialog>

    <CommitWorkspaceDialog repo={r} dialogWidth={dialogWidth} compact={p.compact}/>
  </>;
}
