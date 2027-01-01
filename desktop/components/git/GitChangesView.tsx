import {batch,cleanup,computed,effect,linkedSignal,platform,reduceMotion,resource,signal,Text,untracked,View,type JSX} from 'nsh';
import {Button} from 'nsh/base';
import type {GitChangeStatus,GitDiffResponse,GitStatusEntry,GitStatusResponse} from '../../../shared/git';
import {formatAccessError} from '../../../shared/request';
import {
  Action,AppInput,AppScroll,Collapsible,EmptyState,IconButton,ResizablePanel,SplitGroup,StatusDot,
  captionClass,codeFont,confirmAlert,focusRingClass,hapticImpact,hapticNotify,hapticSelection,
  headingClass,layoutSpace,mobileControlMetrics,pressTransition,pushToast,space,spring,tabular,typeClass
} from '../../../shared/ui';
import type {RepoStore} from '../../store/repoStore';
import {deferEffect} from '../../defer';
import {splitPathParts} from '../inspectorShared';
import {GitDiffViewer,GitNoticeBanner,gitCardClass,gitCardStyle,gitChangeBadge} from './gitShared';

type ChangeScope='staged'|'unstaged'|'untracked'|'conflict';
type SelectedChange={path:string;origPath:string|null;status:GitChangeStatus;scope:ChangeScope};

const SCOPE_LABELS:Record<ChangeScope,string>={
  staged:'已暂存',
  unstaged:'未暂存',
  untracked:'未跟踪',
  conflict:'合并冲突'
};

function isDirectoryEntryPath(path:string):boolean{
  return path.endsWith('/');
}

function splitChangeEntryPath(raw:string):{name:string;dir:string}{
  const trimmed=raw.replace(/\/+$/,'');
  if(!trimmed)return {name:raw,dir:''};
  const parts=splitPathParts(trimmed);
  return isDirectoryEntryPath(raw)?{name:parts.name+'/',dir:parts.dir}:parts;
}

function entryPaths(entry:GitStatusEntry):string[]{
  return entry.origPath && entry.origPath!==entry.path?[entry.path,entry.origPath]:[entry.path];
}

function findEntryForInitialFile(entries:readonly GitStatusEntry[],filePath:string):SelectedChange|null{
  const target=entries.find(e=>e.path===filePath);
  if(!target)return null;
  if(target.status==='U')return {path:target.path,origPath:target.origPath,status:target.status,scope:'conflict'};
  if(target.status==='?')return {path:target.path,origPath:target.origPath,status:target.status,scope:'untracked'};
  if(target.unstaged)return {path:target.path,origPath:target.origPath,status:target.status,scope:'unstaged'};
  return {path:target.path,origPath:target.origPath,status:target.status,scope:'staged'};
}

export function GitChangesView(p:{
  repo:RepoStore;
  root:string;
  status:()=>GitStatusResponse|null;
  wideSplit:()=>boolean;
  compact?:boolean;
  mobileGlass?:boolean;
  bottomInset?:()=>number;
  initialFile?:()=>string|undefined;
  onStatusChange:(next:GitStatusResponse,opts?:{refreshBranches?:boolean;refreshHistory?:boolean;refreshGithub?:boolean})=>void;
  onOpenBranches:()=>void;
}){
  const r=p.repo;
  const isTouch=()=>r.mobile || !platform.desktop;
  const listWidth=signal(300);
  const commitMessage=linkedSignal(()=>{void p.root;return '';});
  const commitOpen=linkedSignal(()=>{void p.root;return !r.mobile;});
  const busyKey=signal('');
  const actionError=signal('');
  const diffTick=signal(0);
  const selected=linkedSignal<SelectedChange|null>(()=>{void p.root;return null;});
  let appliedInitialFile='';
  let disposed=false;
  cleanup(()=>{disposed=true;});

  const entries=computed(()=>p.status()?.entries??[]);
  const conflictEntries=computed(()=>entries().filter(e=>e.status==='U'));
  const stagedEntries=computed(()=>entries().filter(e=>e.status!=='U' && e.staged));
  const unstagedEntries=computed(()=>entries().filter(e=>e.status!=='U' && e.status!=='?' && e.unstaged));
  const untrackedEntries=computed(()=>entries().filter(e=>e.status==='?'));

  // Sync initialFile when opened with a target path from header/links.
  effect(()=>{
    const root=p.root;
    const target=p.initialFile?.();
    const list=entries();
    const key=target?`${root}\0${target}`:'';
    if(!key){
      appliedInitialFile='';
      return;
    }
    if(key===appliedInitialFile || !list.length)return;
    const matched=findEntryForInitialFile(list,target!);
    if(matched)return deferEffect(()=>{
      appliedInitialFile=key;
      selected.set(matched);
    });
  });

  // Clear selection if the selected file disappeared from its group after staging/discard/commit.
  effect(()=>{
    const cur=selected();
    if(!cur)return;
    const list=cur.scope==='conflict'
      ? conflictEntries()
      : cur.scope==='staged'
        ? stagedEntries()
        : cur.scope==='untracked'
          ? untrackedEntries()
          : unstagedEntries();
    if(!list.some(e=>e.path===cur.path)){
      return deferEffect(()=>{if(selected()===cur)selected.set(null);});
    }
  });

  const writeBlocked=computed(()=>
    !!p.status()?.writeBlockedReason
    || !!busyKey()
    || r.readOnly()
    || r.disconnected()
  );

  const canCommitStaged=computed(()=>{
    const st=p.status();
    return !!st && st.canCommit && st.stagedCount>0 && commitMessage().trim().length>0 && !writeBlocked();
  });

  const canCommitAll=computed(()=>{
    const st=p.status();
    return !!st && st.canCommit && commitMessage().trim().length>0 && !writeBlocked();
  });

  const diffTargetKey=computed(()=>{
    const sel=selected();
    if(!sel || !p.root)return '';
    return `${p.root}\0${sel.scope}\0${sel.path}`;
  });

  const diffReqKey=computed(()=>{
    const sel=selected();
    if(!sel || !p.root || r.disconnected())return false as const;
    return {
      refresh:diffTick(),
      targetKey:diffTargetKey(),
      root:p.root,
      path:sel.path,
      staged:sel.scope==='staged',
      untracked:sel.scope==='untracked'
    };
  });

  const diffRes=resource(
    diffReqKey,
    async(req,{signal:abort}):Promise<{targetKey:string;data:GitDiffResponse}>=>{
      const data=await r.git.diff({
        root:req.root,
        path:req.path,
        staged:req.staged,
        ...(req.untracked?{untracked:true}:{})
      },{signal:abort});
      return {targetKey:req.targetKey,data};
    }
  );

  const currentDiff=computed(()=>{
    const result=diffRes();
    return result?.targetKey===diffTargetKey()?result.data:undefined;
  });

  async function runMutation(
    key:string,
    fn:()=>Promise<{status:GitStatusResponse}>,
    opts?:{toast?:string;refreshBranches?:boolean;refreshHistory?:boolean;refreshGithub?:boolean;onSuccess?:()=>void}
  ){
    if(untracked(busyKey) || r.readOnly() || r.disconnected())return;
    batch(()=>{
      busyKey.set(key);
      actionError.set('');
    });
    try{
      const res=await fn();
      if(disposed)return;
      p.onStatusChange(res.status,{
        refreshBranches:opts?.refreshBranches,
        refreshHistory:opts?.refreshHistory,
        refreshGithub:opts?.refreshGithub
      });
      diffTick.update(n=>n+1);
      opts?.onSuccess?.();
      if(opts?.toast)pushToast(opts.toast,'success');
    }catch(e){
      if(!disposed){
        const msg=formatAccessError(e,'Git 操作失败');
        actionError.set(msg);
        pushToast(msg,'danger');
      }
    }finally{
      if(!disposed)busyKey.set('');
    }
  }

  function stageEntry(entry:GitStatusEntry){
    hapticImpact('light');
    void runMutation('stage:'+entry.path,()=>r.git.stage({root:p.root,paths:entryPaths(entry)}));
  }

  function unstageEntry(entry:GitStatusEntry){
    hapticImpact('light');
    void runMutation('unstage:'+entry.path,()=>r.git.unstage({root:p.root,paths:entryPaths(entry)}));
  }

  function stageAll(){
    hapticImpact('light');
    void runMutation('stage-all',()=>r.git.stage({root:p.root,all:true}),{toast:'已暂存全部改动'});
  }

  function stageGroup(key:string,list:readonly GitStatusEntry[]){
    if(!list.length)return;
    hapticImpact('light');
    const paths=list.flatMap(entryPaths);
    void runMutation(key,()=>r.git.stage({root:p.root,paths}));
  }

  function unstageAll(){
    hapticImpact('light');
    void runMutation('unstage-all',()=>r.git.unstage({root:p.root,all:true}),{toast:'已取消全部暂存'});
  }

  async function confirmDiscardPaths(paths:string[],untrackedGroup:boolean){
    if(!paths.length || writeBlocked())return;
    const single=paths.length===1?paths[0]:'';
    const answer=await confirmAlert({
      title:untrackedGroup
        ? (single?'删除未跟踪文件？':`删除 ${paths.length} 个未跟踪文件？`)
        : (single?'丢弃文件改动？':`丢弃 ${paths.length} 个文件的改动？`),
      description:untrackedGroup
        ? (single?`将永久删除「${single}」，无法撤销。`:`将永久删除这 ${paths.length} 个未跟踪文件，无法撤销。`)
        : (single?`将丢弃「${single}」的未暂存修改并还原，无法撤销。`:`将丢弃这 ${paths.length} 个文件的未暂存修改并还原，无法撤销。`),
      closeOnEscape:true,
      closeOnBackdropPress:true,
      actions:[
        {id:'cancel',label:'取消',role:'cancel'},
        {id:'discard',label:untrackedGroup?'删除文件':'丢弃改动',role:'destructive'}
      ]
    });
    if(disposed || answer?.action!=='discard')return;
    hapticImpact('medium');
    await runMutation(
      single?'discard:'+single:(untrackedGroup?'discard-untracked':'discard-unstaged'),
      ()=>r.git.discard({root:p.root,paths}),
      {toast:untrackedGroup?'已删除未跟踪文件':'已丢弃改动'}
    );
  }

  async function submitCommit(stageAllFlag:boolean){
    const msg=commitMessage().trim();
    if(!msg)return;
    if(stageAllFlag?!canCommitAll():!canCommitStaged())return;
    hapticImpact('light');
    await runMutation(
      stageAllFlag?'commit-all':'commit',
      async()=>{
        const res=await r.git.commit({root:p.root,message:msg,stageAll:stageAllFlag});
        if(!disposed){
          hapticNotify('success');
          pushToast('已提交 '+res.shortCommit,'success');
        }
        return {status:res.status};
      },
      {
        refreshBranches:true,
        refreshHistory:true,
        refreshGithub:true,
        onSuccess:()=>{commitMessage.set('');if(r.mobile)commitOpen.set(false);}
      }
    );
  }

  function selectEntry(entry:GitStatusEntry,scope:ChangeScope){
    hapticSelection();
    selected.set({path:entry.path,origPath:entry.origPath,status:entry.status,scope});
  }

  function renderFileRow(entryAcc:()=>GitStatusEntry,scope:ChangeScope){
    const entry=entryAcc;
    const parts=computed(()=>splitChangeEntryPath(entry().path));
    const isDir=computed(()=>isDirectoryEntryPath(entry().path));
    const badge=computed(()=>gitChangeBadge(entry().status));
    const active=computed(()=>selected()?.path===entry().path && selected()?.scope===scope);
    const stageBusy=computed(()=>busyKey()==='stage:'+entry().path);
    const unstageBusy=computed(()=>busyKey()==='unstage:'+entry().path);
    const discardBusy=computed(()=>busyKey()==='discard:'+entry().path);
    const touchMinH=()=>isTouch()?mobileControlMetrics.md.minHeight:34;

    return <View class={`flex-row items-center ${layoutSpace.tightGap} rounded-lg ${r.mobile?'':'px-2 py-1 hover:bg-muted/70'}`}
      style={{minWidth:0,minHeight:touchMinH()}}>
      <Button accessibilityLabel={`查看 ${SCOPE_LABELS[scope]} 文件 ${entry().path}`}
        selected={active()}
        onPress={()=>selectEntry(entry(),scope)}
        class={`flex-1 flex-row items-center ${layoutSpace.inlineGap} py-1 rounded-md `+focusRingClass}
        activeStyle={{opacity:0.78}}
        style={{minWidth:0,minHeight:isTouch()?touchMinH():touchMinH()-4,...pressTransition()}}>
        <View class={r.mobile?"shrink-0 w-4 items-center":`shrink-0 px-2 py-1 rounded-md ${badge().bg}`}>
          <Text class={`${typeClass.micro} font-semibold ${badge().text}`} style={codeFont}>
            {badge().short}
          </Text>
        </View>
        <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0}}>
          <Text class={typeClass.label+' '+(active()?'text-action-soft-foreground':'text-foreground')}
            style={{...codeFont,fontWeight:active()?600:400,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
            {parts().name || entry().path}
          </Text>
          <If when={!!entry().origPath || !!parts().dir}>
            <Text class={`${typeClass.micro} text-muted-foreground`}
              style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
              {entry().origPath?`${entry().origPath} -> ${entry().path}`:parts().dir}
            </Text>
          </If>
        </View>
      </Button>
      <View class={`shrink-0 flex-row items-center ${isTouch()?layoutSpace.inlineGap:layoutSpace.tightGap}`}>
        <If when={!r.mobile && entry().status!=='D' && !isDir()}>
          <IconButton size="sm" compact={!isTouch()} touch={isTouch()} icon="fileCode" iconSize={13}
            label={'查看全文 '+entry().path} hint="查看全文"
            onPress={()=>r.openFilePreview(entry().path,undefined,{workspaceOnly:true})}/>
        </If>
        <If when={scope==='staged'}>
          <IconButton size="sm" compact={!isTouch()} touch={isTouch()} icon="minus" iconSize={13}
            label={'取消暂存 '+entry().path} hint="取消暂存"
            busy={unstageBusy()} disabled={writeBlocked()}
            onPress={()=>unstageEntry(entry())}/>
        </If>
        <If when={scope==='unstaged' || scope==='untracked' || scope==='conflict'}>
          <IconButton size="sm" compact={!isTouch()} touch={isTouch()} icon="plus" iconSize={13}
            label={(scope==='conflict'?'标记已解决 ':'暂存 ')+entry().path}
            hint={scope==='conflict'?'暂存以标记已解决':'暂存'}
            busy={stageBusy()} disabled={writeBlocked()}
            onPress={()=>stageEntry(entry())}/>
        </If>
        <If when={!r.mobile && (scope==='unstaged' || scope==='untracked')}>
          <IconButton size="sm" compact={!isTouch()} touch={isTouch()} icon="trash" iconSize={13} danger
            label={(scope==='untracked'?'删除未跟踪文件 ':'丢弃改动 ')+entry().path}
            hint={scope==='untracked'?'删除文件':'丢弃改动'}
            busy={discardBusy()} disabled={writeBlocked()}
            onPress={()=>void confirmDiscardPaths([entry().path],scope==='untracked')}/>
        </If>
      </View>
    </View>;
  }

  function renderGroupCard(opts:{
    testID:string;
    title:string;
    scope:ChangeScope;
    items:()=>GitStatusEntry[];
    tone:'default'|'danger';
    headerActions?:()=>JSX.Element;
  }){
    return <If when={opts.items().length>0}>
      <View testID={opts.testID}
        class={`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.inlineGap}`}
        style={{minWidth:0,...gitCardStyle(p.mobileGlass,opts.tone)}}>
        <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
            <If when={opts.tone==='danger'}>
              <StatusDot tone="danger"/>
            </If>
            <Text role="header" accessibilityLevel={3}
              class={`${typeClass.heading} ${opts.tone==='danger'?'text-destructive':'text-foreground'}`}>
              {opts.title}
            </Text>
            <View class={r.mobile?undefined:'px-2 py-1 rounded-md bg-muted/80'}>
              <Text class={`${typeClass.micro} text-muted-foreground font-medium`} style={tabular}>
                {String(opts.items().length)}
              </Text>
            </View>
          </View>
          {opts.headerActions?.()}
        </View>
        <View class={layoutSpace.tightGap} style={{minWidth:0}}>
          <Each of={opts.items()} key={item=>opts.scope+':'+item.path}>
            {item=>renderFileRow(item,opts.scope)}
          </Each>
        </View>
      </View>
    </If>;
  }

  function renderCommitCard(){
    const st=()=>p.status();
    const hasUnstagedOrUntracked=computed(()=>(st()?.unstagedCount??0)+(st()?.untrackedCount??0)>0);
    return <View testID="git-commit-card"
      class={r.mobile?'px-4 py-2':gitCardClass(p.mobileGlass,p.compact)}
      style={{minWidth:0,...gitCardStyle(p.mobileGlass)}}>
      <View class={r.mobile?layoutSpace.inlineGap:layoutSpace.cardGap}>
        <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
          <Text role="header" accessibilityLevel={3} class={headingClass}>提交改动</Text>
          <If when={r.mobile} else={
            <If when={st()}>
              {s=><Text class={captionClass} style={tabular}>
                {`已暂存 ${s().stagedCount} · 未暂存 ${s().unstagedCount} · 未跟踪 ${s().untrackedCount}`}
              </Text>}
            </If>
          }>
            <Text class={`flex-1 ${captionClass}`} style={{minWidth:0,...tabular}}>
              {commitMessage().trim() && !commitOpen()?'已填写说明':'已暂存 '+(st()?.stagedCount??0)}
            </Text>
            <Action size="sm" touch centered variant="ghost" expanded={commitOpen()}
              label={commitOpen()?'收起':commitMessage().trim()?'继续编辑':'填写说明'}
              trailingIcon={commitOpen()?'chevronUp':'chevronDown'} disabled={!!busyKey()}
              onPress={()=>commitOpen.set(!commitOpen())}/>
          </If>
        </View>

        <If when={!!st()?.detached}>
          <GitNoticeBanner testID="git-commit-detached" tone="warning" compact={p.compact} mobileGlass={p.mobileGlass}
            text="当前处于游离 HEAD，请先切换到本地分支后再提交。"
            actionLabel="切换分支" onAction={p.onOpenBranches}/>
        </If>

        <If when={!!st()?.hasConflicts}>
          <GitNoticeBanner testID="git-commit-conflicts" tone="danger" compact={p.compact} mobileGlass={p.mobileGlass}
            text={`存在 ${st()!.conflictCount} 个合并冲突，请解决并暂存后再提交。`}/>
        </If>

        <If when={!st()?.detached && !st()?.hasConflicts && (!!st()?.merging || !!st()?.rebasing)}>
          <GitNoticeBanner tone="warning" compact={p.compact} mobileGlass={p.mobileGlass}
            text={st()?.merging?'正在合并中，请先完成或中止合并。':'正在变基中，请先完成或中止变基。'}/>
        </If>
      </View>

      <Collapsible open={commitOpen()} reveal={r.mobile && !reduceMotion()} revealSpring={spring.fluid} content={
        <View class={r.mobile?'pt-2 gap-2':'pt-3 gap-3'}>
          <AppInput testID="git-commit-message" multiline
            accessibilityLabel="提交说明"
            placeholder="输入提交说明"
            readonly={writeBlocked() || !st()?.canCommit}
            value={commitMessage()}
            onChange={e=>{
              commitMessage.set(e.value);
              if(actionError())actionError.set('');
            }}
            style={{minHeight:68,maxHeight:140}}/>

          <If when={!r.mobile && !!st()?.canCommit && (st()?.stagedCount??0)===0 && !!st()?.hasChanges}>
            <Text class={captionClass}>
              暂存区为空，可直接一键暂存并提交，或先暂存指定文件。
            </Text>
          </If>

          <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
            <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{maxWidth:'100%'}}>
              <If when={(st()?.stagedCount??0)>0} else={
                <Action size={isTouch()?'md':'sm'} variant="primary" touch={isTouch()}
                  leadingIcon={r.mobile?undefined:'check'} label={r.mobile?'暂存全部并提交':'一键暂存并提交'}
                  disabled={!canCommitAll()}
                  busy={busyKey()==='commit-all'} busyLabel="提交中"
                  onPress={()=>void submitCommit(true)}/>
              }>
                <Action size={isTouch()?'md':'sm'} variant="primary" touch={isTouch()}
                  leadingIcon={r.mobile?undefined:'check'} label={`提交已暂存 (${st()!.stagedCount})`}
                  disabled={!canCommitStaged()}
                  busy={busyKey()==='commit'} busyLabel="提交中"
                  onPress={()=>void submitCommit(false)}/>
                <If when={hasUnstagedOrUntracked()}>
                  <Action size={isTouch()?'md':'sm'} variant="secondary" touch={isTouch()}
                    label="暂存全部并提交"
                    disabled={!canCommitAll()}
                    busy={busyKey()==='commit-all'} busyLabel="提交中"
                    onPress={()=>void submitCommit(true)}/>
                </If>
              </If>
            </View>
            <If when={hasUnstagedOrUntracked() && (!r.mobile || !!unstagedEntries().length && !!untrackedEntries().length)}>
              <Action size={isTouch()?'md':'sm'} variant="ghost" compact={!isTouch()} touch={isTouch()}
                leadingIcon="plus" label="全部暂存"
                disabled={writeBlocked()} busy={busyKey()==='stage-all'} busyLabel="暂存中"
                onPress={stageAll}/>
            </If>
          </View>
        </View>
      }/>
    </View>;
  }

  function renderListPane(){
    return <AppScroll testID="git-changes-list" keyboardShouldPersistTaps={r.mobile?'handled':undefined} class="flex-1"
      style={{minWidth:0,minHeight:0,display:r.mobile && !p.wideSplit() && selected()?'none':undefined}}
      contentStyle={{
        paddingBottom:(p.mobileGlass?(p.bottomInset?.()??0):0)+space.xl,
        gap:space.md
      }}>
      <If when={!!actionError()}>
        <GitNoticeBanner tone="danger" compact={p.compact} mobileGlass={p.mobileGlass} text={actionError()}
          actionLabel="关闭" onAction={()=>actionError.set('')}/>
      </If>

      <If when={p.status()}>
        {st=><If when={st().hasChanges} else={
          <View class={gitCardClass(p.mobileGlass,p.compact)} style={gitCardStyle(p.mobileGlass,'muted')}>
            <EmptyState testID="git-changes-empty" compact
              icon="resolveCheck"
              title="工作区干净"
              description="当前没有未提交的修改或未跟踪文件。"
              actionLabel="查看分支"
              actionVariant="secondary"
              onAction={p.onOpenBranches}/>
          </View>
        }>
          {renderCommitCard()}

          {renderGroupCard({
            testID:'git-group-conflicts',
            title:'合并冲突',
            scope:'conflict',
            items:conflictEntries,
            tone:'danger'
          })}

          {renderGroupCard({
            testID:'git-group-staged',
            title:'已暂存',
            scope:'staged',
            items:stagedEntries,
            tone:'default',
            headerActions:()=><View class={`flex-row flex-wrap items-center ${layoutSpace.tightGap}`}>
              <Action size="sm" compact={!isTouch()} variant="ghost" touch={isTouch()}
                leadingIcon="minus" label="全部取消暂存"
                disabled={writeBlocked()} busy={busyKey()==='unstage-all'} busyLabel="取消中"
                onPress={unstageAll}/>
            </View>
          })}

          {renderGroupCard({
            testID:'git-group-unstaged',
            title:'未暂存',
            scope:'unstaged',
            items:unstagedEntries,
            tone:'default',
            headerActions:()=><View class={`flex-row flex-wrap items-center ${isTouch()?layoutSpace.inlineGap:layoutSpace.tightGap}`} style={{maxWidth:'100%'}}>
              <Action size="sm" compact={!isTouch()} variant="ghost" touch={isTouch()}
                leadingIcon="plus" label="全部暂存"
                disabled={writeBlocked()} busy={busyKey()==='stage-unstaged'} busyLabel="暂存中"
                onPress={()=>stageGroup('stage-unstaged',unstagedEntries())}/>
              <Action size="sm" compact={!isTouch()} variant="danger-text" touch={isTouch()}
                label="丢弃全部"
                disabled={writeBlocked()} busy={busyKey()==='discard-unstaged'} busyLabel="丢弃中"
                onPress={()=>void confirmDiscardPaths(unstagedEntries().map(e=>e.path),false)}/>
            </View>
          })}

          {renderGroupCard({
            testID:'git-group-untracked',
            title:'未跟踪',
            scope:'untracked',
            items:untrackedEntries,
            tone:'default',
            headerActions:()=><View class={`flex-row flex-wrap items-center ${isTouch()?layoutSpace.inlineGap:layoutSpace.tightGap}`} style={{maxWidth:'100%'}}>
              <Action size="sm" compact={!isTouch()} variant="ghost" touch={isTouch()}
                leadingIcon="plus" label="全部暂存"
                disabled={writeBlocked()} busy={busyKey()==='stage-untracked'} busyLabel="暂存中"
                onPress={()=>stageGroup('stage-untracked',untrackedEntries())}/>
              <Action size="sm" compact={!isTouch()} variant="danger-text" touch={isTouch()}
                label="全部删除"
                disabled={writeBlocked()} busy={busyKey()==='discard-untracked'} busyLabel="删除中"
                onPress={()=>void confirmDiscardPaths(untrackedEntries().map(e=>e.path),true)}/>
            </View>
          })}
        </If>}
      </If>
    </AppScroll>;
  }

  function renderDetailPane(showBack:boolean){
    const sel=selected;
    const badge=computed(()=>sel()?gitChangeBadge(sel()!.status):null);
    const parts=computed(()=>sel()?splitChangeEntryPath(sel()!.path):null);
    const canPreviewFile=computed(()=>!!sel() && sel()!.status!=='D' && !isDirectoryEntryPath(sel()!.path));
    const matchedEntry=computed(()=>{
      const cur=sel();
      if(!cur)return undefined;
      return entries().find(e=>e.path===cur.path);
    });
    return <View testID="git-change-detail" class={`flex-1 ${layoutSpace.inlineGap}`} style={{minWidth:0,minHeight:0}}>
      <If when={sel()} else={
        <View class={`flex-1 items-center justify-center ${gitCardClass(p.mobileGlass,p.compact)}`}
          style={gitCardStyle(p.mobileGlass,'muted')}>
          <EmptyState compact icon="fileDiff"
            title="未选择改动文件"
            description="从左侧选择文件查看差异，或选中代码行引用到对话。"/>
        </View>
      }>
        {cur=><>
          <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap} pb-1 border-b border-border/60`} style={{flexShrink:0,minWidth:0}}>
            <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0,flexGrow:1,flexShrink:1,flexBasis:160}}>
              <If when={showBack}>
                <IconButton size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()} icon="back" label="返回改动列表"
                  onPress={()=>{hapticSelection();selected.set(null);}}/>
              </If>
              <If when={badge()}>
                {b=><View class={`shrink-0 px-2 py-1 rounded-md ${b().bg}`}>
                  <Text class={`${typeClass.micro} font-medium ${b().text}`}>
                    {SCOPE_LABELS[cur().scope]+' · '+b().label}
                  </Text>
                </View>}
              </If>
              <View class="flex-1" style={{minWidth:0}}>
                <Text class={`${typeClass.label} text-foreground`}
                  style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
                  {parts()?.name || cur().path}
                </Text>
                <If when={!!parts()?.dir}>
                  <Text class={`${typeClass.micro} text-muted-foreground`}
                    style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
                    {parts()!.dir}
                  </Text>
                </If>
              </View>
            </View>
            <View class={`shrink-0 flex-row flex-wrap items-center ${isTouch()?layoutSpace.inlineGap:layoutSpace.tightGap}`} style={{maxWidth:'100%'}}>
              <If when={canPreviewFile()}>
                <Action size="sm" compact={!isTouch()} variant="secondary" touch={isTouch()}
                  leadingIcon="fileCode" label="查看全文"
                  onPress={()=>r.openFilePreview(cur().path,undefined,{workspaceOnly:true})}/>
              </If>
              <If when={cur().scope==='staged' && !!matchedEntry()}>
                <Action size="sm" compact={!isTouch()} variant="ghost" touch={isTouch()}
                  leadingIcon="minus" label="取消暂存"
                  busy={busyKey()==='unstage:'+cur().path} busyLabel="取消中"
                  disabled={writeBlocked()}
                  onPress={()=>unstageEntry(matchedEntry()!)}/>
              </If>
              <If when={cur().scope!=='staged' && !!matchedEntry()}>
                <Action size="sm" compact={!isTouch()} variant="tonal" touch={isTouch()}
                  leadingIcon="plus" label={cur().scope==='conflict'?'标记解决':'暂存'}
                  busy={busyKey()==='stage:'+cur().path}
                  busyLabel={cur().scope==='conflict'?'处理中':'暂存中'}
                  disabled={writeBlocked()}
                  onPress={()=>stageEntry(matchedEntry()!)}/>
              </If>
              <If when={cur().scope==='unstaged' || cur().scope==='untracked'}>
                <IconButton size="sm" compact={!isTouch()} touch={isTouch()} icon="trash" danger
                  label={cur().scope==='untracked'?'删除未跟踪文件':'丢弃改动'}
                  busy={busyKey()==='discard:'+cur().path}
                  disabled={writeBlocked()}
                  onPress={()=>void confirmDiscardPaths([cur().path],cur().scope==='untracked')}/>
              </If>
            </View>
          </View>

          <GitDiffViewer
            repo={r}
            patch={currentDiff()?.diff??''}
            path={cur().path}
            loading={diffRes.loading() && !currentDiff()}
            error={diffRes.error() && !diffRes.loading()?formatAccessError(diffRes.error(),'读取文件差异失败'):''}
            truncated={currentDiff()?.truncated}
            emptyText={cur().status==='D'?'文件已删除，无更多文本内容':'该文件暂无文本差异'}
            compact={p.compact}
            mobileGlass={p.mobileGlass}
            bottomInset={p.bottomInset}
            onRetry={()=>diffTick.update(n=>n+1)}
            onOpenFullFile={!r.mobile && canPreviewFile()?path=>r.openFilePreview(path,undefined,{workspaceOnly:true}):undefined}/>
        </>}
      </If>
    </View>;
  }

  return <View testID="git-changes-view" class="flex-1" style={{minWidth:0,minHeight:0}}>
    <If when={p.wideSplit()} else={
      <>
        <If when={r.mobile || !selected()}>{renderListPane()}</If>
        <If when={!!selected()}>{renderDetailPane(true)}</If>
      </>
    }>
      <SplitGroup axis="horizontal" class="flex-1" subtleHandle
        handleAccessibilityLabel="调整改动文件列表宽度" onReset={()=>listWidth.set(300)}
        style={{minWidth:0,minHeight:0}}>
        <ResizablePanel size={listWidth()} minSize={224} maxSize={460}
          onResize={e=>listWidth.set(e.size)} class="pr-2" style={{minWidth:0,minHeight:0}}>
          {renderListPane()}
        </ResizablePanel>
        <ResizablePanel class="flex-1 pl-2" style={{minWidth:0,minHeight:0}}>
          {renderDetailPane(false)}
        </ResizablePanel>
      </SplitGroup>
    </If>
  </View>;
}
