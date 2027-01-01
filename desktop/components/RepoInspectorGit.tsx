import {batch,cleanup,computed,effect,linkedSignal,platform,resource,signal,Text,untracked,View} from 'nsh';
import {Button} from 'nsh/base';
import type {GitHubBranchStatusResponse,GitHubCheckOverall,GitInspectorSection,GitStatusResponse} from '../../shared/git';
import {formatAccessError} from '../../shared/request';
import {
  Action,AppTab,AppTabs,Glyph,IconButton,SkeletonBlock,StatusDot,TopProgressBar,
  captionClass,codeFont,confirmAlert,createDelayedReveal,focusRingClass,hapticImpact,hapticNotify,hapticSelection,
  layoutSpace,pressScale,pressTransition,pushToast,radius,space,tabular,typeClass,type SemanticTone
} from '../../shared/ui';
import type {RepoStore} from '../store/repoStore';
import {GitBranchesView} from './git/GitBranchesView';
import {GitChangesView} from './git/GitChangesView';
import {GitHistoryView} from './git/GitHistoryView';
import {GitHubView} from './git/GitHubView';
import {GitDiffSkeleton,GitNoticeBanner,gitCardClass,gitCardStyle} from './git/gitShared';

function branchCiMeta(overall:GitHubCheckOverall,passed:number,failed:number,pending:number,total:number):{
  label:string;
  tone:SemanticTone;
  bg:string;
  text:string;
}|null{
  if(overall==='none' && total===0)return null;
  if(overall==='success'){
    return {
      label:total>0?`CI ${passed}/${total}`:'CI 通过',
      tone:'success',
      bg:'bg-success/12',
      text:'text-success'
    };
  }
  if(overall==='failure'){
    return {
      label:failed>0?`CI 失败 ${failed}`:'CI 失败',
      tone:'danger',
      bg:'bg-destructive/12',
      text:'text-destructive'
    };
  }
  if(overall==='pending'){
    return {
      label:pending>0?`CI 运行中 ${pending}`:'CI 运行中',
      tone:'primary',
      bg:'bg-action-soft',
      text:'text-action-soft-foreground'
    };
  }
  return {
    label:`CI ${total}`,
    tone:'muted',
    bg:'bg-muted/80',
    text:'text-muted-foreground'
  };
}

export function RepoInspectorGit(p:{
  repo:RepoStore;
  root:string;
  compact?:boolean;
  mobileGlass?:boolean;
  topInset?:()=>number;
  bottomInset?:()=>number;
  initialSection?:()=>GitInspectorSection|undefined;
  onOpenSettings?:()=>void;
}){
  const r=p.repo;
  const containerWidth=signal(0);
  const statusSeq=signal(0);
  const branchesSeq=signal(0);
  const historySeq=signal(0);
  const githubSeq=signal(0);
  const branchStatusForce=signal(false);
  const syncBusy=signal<''|'fetch'|'pull'|'push'>('');
  const syncError=signal('');
  const jumpPullNumber=linkedSignal<number|null>(()=>{void p.root;return null;});

  let disposed=false;
  cleanup(()=>{disposed=true;});

  const section=linkedSignal<GitInspectorSection>(()=>{
    void p.root;
    return p.initialSection?.()??'changes';
  });

  function selectSection(next:GitInspectorSection){
    hapticSelection();
    section.set(next);
    const cur=untracked(r.activeInspector);
    if(cur?.kind==='git' && cur.gitSection!==next){
      r.openInspector({kind:'git',gitSection:next},{replace:true});
    }
  }

  const wideSplit=computed(()=>!p.compact && !r.mobile && platform.desktop && containerWidth()>=700);
  const initialFile=()=>r.activeInspector()?.kind==='git'?r.activeInspector()?.file:undefined;

  // Primary repository Git status.
  const statusReqKey=computed(()=>{
    if(!p.root || r.disconnected())return false as const;
    return {
      key:`${p.root}\0${statusSeq()}`,
      root:p.root
    };
  });

  const statusRes=resource(
    statusReqKey,
    async(req,{signal:abort}):Promise<{key:string;root:string;data:GitStatusResponse}>=>{
      const data=await r.git.status({root:req.root},{signal:abort});
      return {key:req.key,root:req.root,data};
    }
  );

  // Retain previous status during same-repo refresh so GitChangesView stays mounted.
  const currentStatus=linkedSignal<GitStatusResponse|null>(()=>{
    void p.root;
    return null;
  });
  const statusError=linkedSignal(()=>{
    void p.root;
    return '';
  });

  let lastAppliedStatusRes:{key:string;root:string;data:GitStatusResponse}|undefined;
  effect(()=>{
    const req=statusReqKey();
    const res=statusRes();
    if(!req || !res || res===lastAppliedStatusRes || res.key!==req.key || res.root!==p.root)return;
    lastAppliedStatusRes=res;
    batch(()=>{
      currentStatus.set(res.data);
      statusError.set('');
    });
  });

  effect(()=>{
    const req=statusReqKey();
    const loading=statusRes.loading();
    const err=statusRes.error();
    if(!req || loading){
      if(untracked(statusError))statusError.set('');
      return;
    }
    if(err)statusError.set(formatAccessError(err,'读取 Git 状态失败'));
  });

  function applyStatus(
    next:GitStatusResponse,
    opts?:{refreshBranches?:boolean;refreshHistory?:boolean;refreshGithub?:boolean}
  ){
    batch(()=>{
      currentStatus.set(next);
      statusError.set('');
      syncError.set('');
      if(opts?.refreshBranches)branchesSeq.update(n=>n+1);
      if(opts?.refreshHistory)historySeq.update(n=>n+1);
      if(opts?.refreshGithub)githubSeq.update(n=>n+1);
    });
  }

  // Non-blocking GitHub branch status for top sync bar CI badge and New PR link.
  const githubRemoteName=computed(()=>{
    const st=currentStatus();
    if(!st)return '';
    const githubRemotes=st.remotes.filter(rm=>!!rm.github);
    if(!githubRemotes.length)return '';
    if(st.defaultRemote && githubRemotes.some(rm=>rm.name===st.defaultRemote))return st.defaultRemote;
    return githubRemotes[0].name;
  });
  const branchStatusScope=computed(()=>{
    const st=currentStatus();
    const remote=githubRemoteName();
    if(!st || !remote || !p.root)return '';
    return `${p.root}\0${remote}\0${st.detached?'':st.branch}`;
  });
  const branchStatusKey=computed(()=>{
    const st=currentStatus();
    const remote=githubRemoteName();
    if(!st || !remote || !p.root || r.disconnected())return false as const;
    return {
      key:`${p.root}\0${remote}\0${st.detached?'':st.branch}\0${st.head}\0${githubSeq()}`,
      scope:`${p.root}\0${remote}\0${st.detached?'':st.branch}`,
      root:p.root,
      remote,
      branch:st.detached?undefined:(st.branch || undefined),
      sha:st.head || undefined,
      forceRefresh:untracked(branchStatusForce)
    };
  });

  const branchStatusRes=resource(
    branchStatusKey,
    async(req,{signal:abort}):Promise<{key:string;scope:string;data:GitHubBranchStatusResponse}>=>{
      try{
        const data=await r.git.github.branchStatus({
          root:req.root,
          ...(req.remote?{remote:req.remote}:{}),
          ...(req.branch?{branch:req.branch}:{}),
          ...(req.sha?{sha:req.sha}:{}),
          forceRefresh:req.forceRefresh
        },{signal:abort});
        return {key:req.key,scope:req.scope,data};
      }finally{
        if(!abort.aborted && untracked(branchStatusForce))branchStatusForce.set(false);
      }
    }
  );

  const retainedBranchStatus=linkedSignal<GitHubBranchStatusResponse|null>(()=>{
    void branchStatusScope();
    return null;
  });

  let lastAppliedBranchStatusRes:{key:string;scope:string;data:GitHubBranchStatusResponse}|undefined;
  effect(()=>{
    const req=branchStatusKey();
    const res=branchStatusRes();
    if(!req || !res || res===lastAppliedBranchStatusRes || res.key!==req.key || res.scope!==branchStatusScope())return;
    lastAppliedBranchStatusRes=res;
    retainedBranchStatus.set(res.data);
  });

  const branchStatus=computed<GitHubBranchStatusResponse|null>(()=>retainedBranchStatus());

  const ciBadge=computed(()=>{
    const bs=branchStatus();
    if(!bs)return null;
    const c=bs.checks;
    return branchCiMeta(c.overall,c.passed,c.failed,c.pending,c.total);
  });

  function refreshAll(){
    hapticSelection();
    batch(()=>{
      syncError.set('');
      branchStatusForce.set(true);
      statusSeq.update(n=>n+1);
      branchesSeq.update(n=>n+1);
      historySeq.update(n=>n+1);
      githubSeq.update(n=>n+1);
    });
  }

  async function runSyncOp(
    kind:'fetch'|'pull'|'push',
    fn:()=>Promise<{status:GitStatusResponse}>,
    successToast:string,
    refreshHistory:boolean
  ){
    if(untracked(syncBusy) || r.readOnly() || r.disconnected())return;
    batch(()=>{
      syncBusy.set(kind);
      syncError.set('');
    });
    try{
      const res=await fn();
      if(disposed)return;
      applyStatus(res.status,{
        refreshBranches:true,
        refreshHistory,
        refreshGithub:true
      });
      hapticNotify('success');
      pushToast(successToast,'success');
    }catch(e){
      if(!disposed){
        const msg=formatAccessError(e,'远端同步失败');
        syncError.set(msg);
        pushToast(msg,'danger');
      }
    }finally{
      if(!disposed)syncBusy.set('');
    }
  }

  function handleFetch(){
    const st=currentStatus();
    if(!st || !st.defaultRemote || syncBusy() || r.readOnly() || r.disconnected())return;
    hapticImpact('light');
    void runSyncOp(
      'fetch',
      ()=>r.git.fetch({root:p.root,remote:st.defaultRemote!}),
      '已从 '+st.defaultRemote+' 获取远端更新',
      false
    );
  }

  async function handlePull(){
    const st=currentStatus();
    if(!st || !st.canPull || syncBusy() || r.readOnly() || r.disconnected())return;
    const remoteLabel=st.upstream || st.defaultRemote || '远端';
    const parts:string[]=[`将从 ${remoteLabel} 拉取更新并合并到 ${st.branch}。`];
    if(st.behind>0)parts.push(`当前落后 ${st.behind} 个提交。`);
    if(st.hasChanges)parts.push('工作区存在未提交改动，拉取可能产生冲突。');
    const answer=await confirmAlert({
      title:'拉取远端更新？',
      description:parts.join('\n'),
      closeOnEscape:true,
      closeOnBackdropPress:true,
      actions:[
        {id:'cancel',label:'取消',role:'cancel'},
        {id:'pull',label:'拉取更新',role:'default'}
      ]
    });
    if(disposed || answer?.action!=='pull')return;
    hapticImpact('light');
    const pullReq=st.upstream
      ? {root:p.root}
      : {root:p.root,remote:st.defaultRemote??undefined};
    await runSyncOp(
      'pull',
      ()=>r.git.pull(pullReq),
      '已完成拉取',
      true
    );
  }

  async function handlePush(){
    const st=currentStatus();
    if(!st || !st.canPush || syncBusy() || r.readOnly() || r.disconnected())return;
    if(st.needsUpstream){
      const remoteName=st.defaultRemote || 'origin';
      const answer=await confirmAlert({
        title:'发布分支并设置上游？',
        description:`将分支「${st.branch}」推送到 ${remoteName} 并建立上游跟踪（git push -u）。`,
        closeOnEscape:true,
        closeOnBackdropPress:true,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:'push',label:'发布分支',role:'default'}
        ]
      });
      if(disposed || answer?.action!=='push')return;
      hapticImpact('light');
      await runSyncOp(
        'push',
        ()=>r.git.push({root:p.root,remote:st.defaultRemote??undefined,setUpstream:true}),
        `已发布分支 ${st.branch} 到 ${remoteName}`,
        false
      );
      return;
    }
    hapticImpact('light');
    const pushReq=st.upstream
      ? {root:p.root}
      : {root:p.root,remote:st.defaultRemote??undefined};
    await runSyncOp(
      'push',
      ()=>r.git.push(pushReq),
      '已推送到远端',
      false
    );
  }

  function openGitHubPull(prNumber?:number){
    hapticSelection();
    if(prNumber!=null)jumpPullNumber.set(prNumber);
    selectSection('github');
  }

  const changeCount=computed(()=>currentStatus()?.entries.length??0);
  const fetchDisabled=computed(()=>!currentStatus()?.defaultRemote || !!syncBusy() || r.readOnly() || r.disconnected());
  const pullDisabled=computed(()=>!currentStatus()?.canPull || !!syncBusy() || r.readOnly() || r.disconnected());
  const pushDisabled=computed(()=>!currentStatus()?.canPush || !!syncBusy() || r.readOnly() || r.disconnected());
  const showInitialStatusSkeleton=createDelayedReveal(()=>statusRes.loading() && !currentStatus());
  const showRefreshBar=createDelayedReveal(()=>statusRes.loading() && !!currentStatus());

  function renderChangesListSkeleton(){
    return <View testID="git-changes-loading" class={layoutSpace.cardGap} style={{minWidth:0}}>
      <View class={`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.cardGap}`}
        style={gitCardStyle(p.mobileGlass)}>
        <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
          <SkeletonBlock width={72} height={18}/>
          <SkeletonBlock width={144} height={14}/>
        </View>
        <SkeletonBlock height={68} radius={radius.md}/>
        <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
          <SkeletonBlock width={118} height={28} radius={radius.control}/>
          <SkeletonBlock width={72} height={26} radius={radius.control}/>
        </View>
      </View>
      <View class={`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.inlineGap}`}
        style={gitCardStyle(p.mobileGlass)}>
        <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
          <SkeletonBlock width={84} height={18}/>
          <SkeletonBlock width={68} height={16}/>
        </View>
        <View class={layoutSpace.inlineGap}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
            <SkeletonBlock width={22} height={18}/>
            <SkeletonBlock width="68%" height={15}/>
          </View>
          <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
            <SkeletonBlock width={22} height={18}/>
            <SkeletonBlock width="54%" height={15}/>
          </View>
          <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
            <SkeletonBlock width={22} height={18}/>
            <SkeletonBlock width="76%" height={15}/>
          </View>
        </View>
      </View>
    </View>;
  }

  return <View testID="repo-inspector-git"
    onLayout={e=>{
      const w=e.bounds.size.width;
      if(w>0 && Math.abs(w-untracked(containerWidth))>1)containerWidth.set(w);
    }}
    class={`flex-1 relative ${layoutSpace.inlineGap} px-3`+(p.mobileGlass?'':' pt-2 pb-3')}
    style={{
      minWidth:0,
      minHeight:0,
      ...(p.mobileGlass?{paddingTop:(p.topInset?.()??0)+space.sm}:{})
    }}>
    <TopProgressBar active={showRefreshBar()}
      top={p.mobileGlass?(p.topInset?.()??0):0}
      zIndex={p.mobileGlass?22:20}
      accessibilityLabel="正在刷新 Git 状态"/>

    <View testID="git-top-sync-bar"
      class={`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.inlineGap}`}
      style={{flexShrink:0,...gitCardStyle(p.mobileGlass)}}>
      <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
        <View class={`flex-1 flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
          <View class={`flex-row items-center ${layoutSpace.tightGap}`} style={{minWidth:0,flexShrink:1}}>
            <Glyph name="branch" size={14} tone={currentStatus()?.detached?'warning':'muted'}/>
            <Text class={`${typeClass.heading} text-foreground`}
              style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {currentStatus()
                ? (currentStatus()!.detached?'游离 HEAD':(currentStatus()!.branch || '未提交分支'))
                : 'Git 仓库'}
            </Text>
          </View>
          <If when={!!currentStatus()?.head}>
            <Text class={captionClass} style={codeFont}>
              {currentStatus()!.head.slice(0,7)}
            </Text>
          </If>
          <If when={!!currentStatus()?.merging}>
            <View class="px-1.5 py-0.5 rounded bg-warning/15">
              <Text class={`${typeClass.micro} font-medium text-warning`}>合并中</Text>
            </View>
          </If>
          <If when={!!currentStatus()?.rebasing}>
            <View class="px-1.5 py-0.5 rounded bg-warning/15">
              <Text class={`${typeClass.micro} font-medium text-warning`}>变基中</Text>
            </View>
          </If>
        </View>
        <IconButton size="sm" compact touch={p.compact} icon="refresh" iconSize={14}
          label="刷新 Git 与 GitHub 状态" busy={statusRes.loading()}
          onPress={refreshAll}/>
      </View>

      <If when={!currentStatus() && showInitialStatusSkeleton()}>
        <View class={layoutSpace.inlineGap}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
            <SkeletonBlock width={116} height={14}/>
            <SkeletonBlock width={56} height={14}/>
          </View>
          <View class={`flex-row items-center ${layoutSpace.inlineGap} pt-1 border-t border-border/50`}>
            <SkeletonBlock width={64} height={26} radius={radius.control}/>
            <SkeletonBlock width={64} height={26} radius={radius.control}/>
            <SkeletonBlock width={72} height={26} radius={radius.control}/>
          </View>
        </View>
      </If>

      <If when={currentStatus()}>
        {st=><>
          <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
            <If when={!!st().upstream} else={
              <If when={st().needsUpstream}>
                <Text class={captionClass}>未关联上游分支</Text>
              </If>
            }>
              <Text class={captionClass} style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                {st().upstream}
              </Text>
            </If>
            <If when={st().ahead>0}>
              <View class="px-1.5 py-0.5 rounded bg-action-soft">
                <Text class={`${typeClass.micro} font-medium text-action-soft-foreground`} style={tabular}>
                  {'领先 ↑'+st().ahead}
                </Text>
              </View>
            </If>
            <If when={st().behind>0}>
              <View class="px-1.5 py-0.5 rounded bg-warning/15">
                <Text class={`${typeClass.micro} font-medium text-warning`} style={tabular}>
                  {'落后 ↓'+st().behind}
                </Text>
              </View>
            </If>
            <If when={ciBadge()}>
              {ci=><Button testID="git-topbar-ci-badge"
                accessibilityLabel={'查看当前分支 GitHub 检查状态：'+ci().label}
                hitSlop={p.compact?{top:8,bottom:8,left:4,right:4}:undefined}
                onPress={()=>openGitHubPull(branchStatus()?.openPull?.number)}
                class={`flex-row items-center ${layoutSpace.tightGap} px-2 py-0.5 rounded ${ci().bg} `+focusRingClass}
                activeStyle={pressScale()}
                style={pressTransition()}>
                <StatusDot tone={ci().tone} activity={ci().tone==='primary'?'running':'static'}/>
                <Text class={`${typeClass.micro} font-medium ${ci().text}`} style={tabular}>
                  {ci().label}
                </Text>
              </Button>}
            </If>
            <If when={branchStatus()?.openPull}>
              {pr=><Button testID="git-topbar-open-pr"
                accessibilityLabel={`查看当前分支关联 PR #${pr().number}`}
                hitSlop={p.compact?{top:8,bottom:8,left:4,right:4}:undefined}
                onPress={()=>openGitHubPull(pr().number)}
                class={`flex-row items-center ${layoutSpace.tightGap} px-2 py-0.5 rounded bg-muted/80 hover:bg-muted `+focusRingClass}
                activeStyle={pressScale()}
                style={pressTransition()}>
                <Text class={`${typeClass.micro} font-medium text-link`} style={tabular}>
                  {'PR #'+pr().number}
                </Text>
              </Button>}
            </If>
          </View>

          <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap} pt-1 border-t border-border/50`}>
            <Action size="sm" compact variant="secondary" touch={p.compact}
              leadingIcon="refresh" label="Fetch"
              hint={st().defaultRemote?'从 '+st().defaultRemote+' 获取远端更新':'未配置远程仓库'}
              disabled={fetchDisabled()}
              busy={syncBusy()==='fetch'} busyLabel="Fetch 中"
              onPress={handleFetch}/>
            <Action size="sm" compact variant="secondary" touch={p.compact}
              leadingIcon="down" label={st().behind>0?'Pull ↓'+st().behind:'Pull'}
              hint={st().canPull?'拉取并合并上游更新':'当前不可拉取'}
              disabled={pullDisabled()}
              busy={syncBusy()==='pull'} busyLabel="Pull 中"
              onPress={()=>void handlePull()}/>
            <Action size="sm" compact
              variant={st().needsUpstream?'tonal':'secondary'}
              touch={p.compact}
              leadingIcon="send"
              label={st().needsUpstream?'发布 (-u)':(st().ahead>0?'Push ↑'+st().ahead:'Push')}
              hint={st().needsUpstream
                ? '推送到 '+(st().defaultRemote||'origin')+' 并设置上游'
                : (st().canPush?'推送提交到远端':'当前不可推送')}
              disabled={pushDisabled()}
              busy={syncBusy()==='push'} busyLabel={st().needsUpstream?'发布中':'Push 中'}
              onPress={()=>void handlePush()}/>
          </View>
        </>}
      </If>
    </View>

    <If when={r.disconnected() && !currentStatus()}>
      <GitNoticeBanner tone="muted" compact={p.compact}
        text="当前离线，重连后可查看和管理 Git 仓库。"/>
    </If>

    <If when={!!currentStatus()?.writeBlockedReason}>
      <GitNoticeBanner testID="git-write-blocked-banner" tone="warning" compact={p.compact}
        text={currentStatus()!.writeBlockedReason!}/>
    </If>

    <If when={!!syncError()}>
      <GitNoticeBanner tone="danger" compact={p.compact} text={syncError()}
        actionLabel="关闭" onAction={()=>syncError.set('')}/>
    </If>

    <If when={!!statusError() && !statusRes.loading()}>
      <GitNoticeBanner tone="danger" compact={p.compact}
        text={statusError()}
        actionLabel="重试" onAction={refreshAll}/>
    </If>

    <View style={{flexShrink:0}}>
      <AppTabs testID="git-section-tabs" variant="segmented" compact equal align="stretch"
        orientation="horizontal" accessibilityLabel="Git 功能分区">
        <AppTab label={changeCount()>0?`变更 (${changeCount()})`:'变更'}
          selected={section()==='changes'}
          onPress={()=>selectSection('changes')}/>
        <AppTab label="分支"
          selected={section()==='branches'}
          onPress={()=>selectSection('branches')}/>
        <AppTab label="历史"
          selected={section()==='history'}
          onPress={()=>selectSection('history')}/>
        <AppTab label="GitHub"
          dot={branchStatus()?.checks.overall==='failure'?'danger':undefined}
          selected={section()==='github'}
          onPress={()=>selectSection('github')}/>
      </AppTabs>
    </View>

    <View class="flex-1" style={{minWidth:0,minHeight:0}}>
      <If when={section()==='changes'}>
        <If when={statusRes.loading() && !currentStatus()} else={
          <GitChangesView
            repo={r}
            root={p.root}
            status={currentStatus}
            wideSplit={wideSplit}
            compact={p.compact}
            mobileGlass={p.mobileGlass}
            bottomInset={p.bottomInset}
            initialFile={initialFile}
            onStatusChange={applyStatus}
            onOpenBranches={()=>selectSection('branches')}/>
        }>
          <If when={showInitialStatusSkeleton()}>
            <If when={wideSplit()} else={renderChangesListSkeleton()}>
              <View class={`flex-1 flex-row ${layoutSpace.cardGap}`} style={{minWidth:0,minHeight:0}}>
                <View style={{width:300,flexShrink:0,minHeight:0}}>
                  {renderChangesListSkeleton()}
                </View>
                <GitDiffSkeleton mobileGlass={p.mobileGlass}/>
              </View>
            </If>
          </If>
        </If>
      </If>

      <If when={section()==='branches'}>
        <GitBranchesView
          repo={r}
          root={p.root}
          refreshSeq={branchesSeq}
          suppressBlockedBanner={!!currentStatus()?.writeBlockedReason}
          compact={p.compact}
          mobileGlass={p.mobileGlass}
          bottomInset={p.bottomInset}
          onStatusChange={applyStatus}/>
      </If>

      <If when={section()==='history'}>
        <GitHistoryView
          repo={r}
          root={p.root}
          refreshSeq={historySeq}
          wideSplit={wideSplit}
          compact={p.compact}
          mobileGlass={p.mobileGlass}
          bottomInset={p.bottomInset}/>
      </If>

      <If when={section()==='github'}>
        <GitHubView
          repo={r}
          root={p.root}
          refreshSeq={githubSeq}
          branchStatus={branchStatus}
          initialPullNumber={jumpPullNumber}
          onClearInitialPull={()=>jumpPullNumber.set(null)}
          wideSplit={wideSplit}
          compact={p.compact}
          mobileGlass={p.mobileGlass}
          bottomInset={p.bottomInset}
          onOpenSettings={p.onOpenSettings}/>
      </If>
    </View>
  </View>;
}
