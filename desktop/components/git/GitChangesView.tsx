import {batch,cleanup,computed,effect,linkedSignal,platform,resource,signal,Text,untracked,View,type JSX} from 'nsh';
import {Button} from 'nsh/base';
import type {GitChangeStatus,GitDiffResponse,GitStatusEntry,GitStatusResponse} from '../../../shared/git';
import {formatAccessError} from '../../../shared/request';
import {
  Action,AppInput,AppScroll,Glyph,IconButton,StatusDot,
  captionClass,codeFont,confirmAlert,focusRingClass,hapticImpact,hapticNotify,hapticSelection,
  mobileTouchSize,pressScale,pressTransition,pushToast,space,tabular,typeClass
} from '../../../shared/ui';
import type {RepoStore} from '../../store/repoStore';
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
  const commitMessage=linkedSignal(()=>{void p.root;return '';});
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
    if(matched){
      appliedInitialFile=key;
      selected.set(matched);
    }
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
      selected.set(null);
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

  const diffReqKey=computed(()=>{
    const sel=selected();
    if(!sel || !p.root || r.disconnected())return false as const;
    return {
      key:`${p.root}\0${sel.scope}\0${sel.path}\0${diffTick()}`,
      root:p.root,
      path:sel.path,
      staged:sel.scope==='staged',
      untracked:sel.scope==='untracked'
    };
  });

  const diffRes=resource(
    diffReqKey,
    async(req,{signal:abort}):Promise<{key:string;data:GitDiffResponse}>=>{
      const data=await r.git.diff({
        root:req.root,
        path:req.path,
        staged:req.staged,
        ...(req.untracked?{untracked:true}:{})
      },{signal:abort});
      return {key:req.key,data};
    }
  );

  const currentDiff=computed<GitDiffResponse|undefined>(()=>{
    const req=diffReqKey();
    const res=diffRes();
    if(!req || !res || res.key!==req.key)return undefined;
    return res.data;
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
        ? (single?'确认删除未跟踪文件':'确认删除 '+paths.length+' 个未跟踪文件')
        : (single?'确认丢弃文件改动':'确认丢弃 '+paths.length+' 个文件的改动'),
      description:untrackedGroup
        ? (single?`将永久删除未跟踪文件「${single}」，此操作无法撤销。`:`将永久删除这 ${paths.length} 个未跟踪文件，此操作无法撤销。`)
        : (single?`将永久丢弃「${single}」的未暂存修改并还原，此操作无法撤销。`:`将永久丢弃这 ${paths.length} 个文件的未暂存修改并还原，此操作无法撤销。`),
      closeOnEscape:true,
      closeOnBackdropPress:true,
      actions:[
        {id:'cancel',label:'取消',role:'cancel'},
        {id:'discard',label:untrackedGroup?'确认删除':'确认丢弃',role:'destructive'}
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
        onSuccess:()=>{commitMessage.set('');}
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
    const rowBusy=computed(()=>
      busyKey()==='stage:'+entry().path
      || busyKey()==='unstage:'+entry().path
      || busyKey()==='discard:'+entry().path
    );
    const touchMinH=()=>p.compact || !platform.desktop?(mobileTouchSize()??44):34;

    return <View class="flex-row items-center gap-1 rounded-lg px-2 py-1"
      classList={{'bg-accent':active(),'hover:bg-muted/70':!active()}}
      style={{minWidth:0,minHeight:touchMinH()}}>
      <Button accessibilityLabel={`查看 ${SCOPE_LABELS[scope]} 文件 ${entry().path}`}
        selected={active()}
        onPress={()=>selectEntry(entry(),scope)}
        class={'flex-1 flex-row items-center gap-2 py-1 rounded-md '+focusRingClass}
        activeStyle={pressScale()}
        style={{minWidth:0,minHeight:touchMinH()-4,...pressTransition()}}>
        <View class={`shrink-0 px-1.5 py-0.5 rounded ${badge().bg}`}>
          <Text class={`${typeClass.micro} font-semibold ${badge().text}`} style={codeFont}>
            {badge().short}
          </Text>
        </View>
        <View class="flex-1 gap-0.5" style={{minWidth:0}}>
          <Text class={`${typeClass.label} text-foreground`}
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
      <View class="shrink-0 flex-row items-center gap-1">
        <If when={entry().status!=='D' && !isDir()}>
          <IconButton size="sm" compact touch={p.compact} icon="fileCode" iconSize={13}
            label={'查看全文 '+entry().path} hint="查看全文"
            onPress={()=>r.openFilePreview(entry().path,undefined,{workspaceOnly:true})}/>
        </If>
        <If when={scope==='staged'}>
          <IconButton size="sm" compact touch={p.compact} icon="minus" iconSize={13}
            label={'取消暂存 '+entry().path} hint="取消暂存"
            busy={rowBusy()} disabled={writeBlocked()}
            onPress={()=>unstageEntry(entry())}/>
        </If>
        <If when={scope==='unstaged' || scope==='untracked' || scope==='conflict'}>
          <IconButton size="sm" compact touch={p.compact} icon="plus" iconSize={13}
            label={(scope==='conflict'?'标记已解决 ':'暂存 ')+entry().path}
            hint={scope==='conflict'?'暂存以标记已解决':'暂存'}
            busy={rowBusy()} disabled={writeBlocked()}
            onPress={()=>stageEntry(entry())}/>
        </If>
        <If when={scope==='unstaged' || scope==='untracked'}>
          <IconButton size="sm" compact touch={p.compact} icon="trash" iconSize={13} danger
            label={(scope==='untracked'?'删除未跟踪文件 ':'丢弃改动 ')+entry().path}
            hint={scope==='untracked'?'删除文件':'丢弃改动'}
            disabled={writeBlocked()}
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
    headerActions:()=>JSX.Element;
  }){
    return <If when={opts.items().length>0}>
      <View testID={opts.testID}
        class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`}
        style={{minWidth:0,...gitCardStyle(p.mobileGlass,opts.tone)}}>
        <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
          <View class="flex-row items-center gap-2" style={{minWidth:0}}>
            <If when={opts.tone==='danger'}>
              <StatusDot tone="danger"/>
            </If>
            <Text class={`${typeClass.heading} ${opts.tone==='danger'?'text-destructive':'text-foreground'}`}>
              {opts.title}
            </Text>
            <View class="px-1.5 py-0.5 rounded bg-muted/80">
              <Text class={`${typeClass.micro} text-muted-foreground font-medium`} style={tabular}>
                {String(opts.items().length)}
              </Text>
            </View>
          </View>
          {opts.headerActions()}
        </View>
        <View class="gap-1" style={{minWidth:0}}>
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
      class={`${gitCardClass(p.mobileGlass,p.compact)} gap-3`}
      style={{minWidth:0,...gitCardStyle(p.mobileGlass)}}>
      <View class="flex-row items-center justify-between gap-2">
        <Text class={`${typeClass.heading} text-foreground`}>提交改动</Text>
        <If when={st()}>
          {s=><Text class={captionClass} style={tabular}>
            {`已暂存 ${s().stagedCount} · 未暂存 ${s().unstagedCount} · 未跟踪 ${s().untrackedCount}`}
          </Text>}
        </If>
      </View>

      <If when={!!st()?.detached}>
        <GitNoticeBanner testID="git-commit-detached" tone="warning" compact={p.compact}
          text="当前处于游离 HEAD，请先切换到本地分支后再提交。"
          actionLabel="去分支页" onAction={p.onOpenBranches}/>
      </If>

      <If when={!!st()?.hasConflicts}>
        <GitNoticeBanner testID="git-commit-conflicts" tone="danger" compact={p.compact}
          text={`存在 ${st()!.conflictCount} 个未解决的合并冲突文件，请先处理冲突并暂存后再提交。`}/>
      </If>

      <If when={!st()?.detached && !st()?.hasConflicts && (!!st()?.merging || !!st()?.rebasing)}>
        <GitNoticeBanner tone="warning" compact={p.compact}
          text={st()?.merging?'仓库正在合并中，请先完成或中止合并。':'仓库正在变基中，请先完成或中止变基。'}/>
      </If>

      <AppInput testID="git-commit-message" multiline
        accessibilityLabel="提交说明"
        placeholder="输入提交说明（首行建议简明描述本次变更）"
        readonly={writeBlocked() || !st()?.canCommit}
        value={commitMessage()}
        onChange={e=>{
          commitMessage.set(e.value);
          if(actionError())actionError.set('');
        }}
        style={{minHeight:68,maxHeight:140}}/>

      <If when={!!st()?.canCommit && (st()?.stagedCount??0)===0 && !!st()?.hasChanges}>
        <Text class={captionClass}>
          当前暂存区为空，可先暂存指定文件，或直接点击「一键暂存并提交」。
        </Text>
      </If>

      <View class="flex-row flex-wrap items-center justify-between gap-2">
        <View class="flex-row flex-wrap items-center gap-2">
          <If when={(st()?.stagedCount??0)>0} else={
            <Action size="sm" variant="primary" touch={p.compact}
              leadingIcon="check" label="一键暂存并提交"
              disabled={!canCommitAll()}
              busy={busyKey()==='commit-all'} busyLabel="提交中"
              onPress={()=>void submitCommit(true)}/>
          }>
            <Action size="sm" variant="primary" touch={p.compact}
              leadingIcon="check" label={`提交已暂存 (${st()!.stagedCount})`}
              disabled={!canCommitStaged()}
              busy={busyKey()==='commit'} busyLabel="提交中"
              onPress={()=>void submitCommit(false)}/>
            <If when={hasUnstagedOrUntracked()}>
              <Action size="sm" variant="secondary" touch={p.compact}
                label="暂存全部并提交"
                disabled={!canCommitAll()}
                busy={busyKey()==='commit-all'} busyLabel="提交中"
                onPress={()=>void submitCommit(true)}/>
            </If>
          </If>
        </View>
        <If when={hasUnstagedOrUntracked()}>
          <Action size="sm" variant="ghost" compact touch={p.compact}
            leadingIcon="plus" label="全部暂存"
            disabled={writeBlocked()} busy={busyKey()==='stage-all'}
            onPress={stageAll}/>
        </If>
      </View>
    </View>;
  }

  function renderListPane(){
    return <AppScroll testID="git-changes-list" class="flex-1" style={{minWidth:0,minHeight:0}}
      contentStyle={{
        paddingBottom:(p.mobileGlass?(p.bottomInset?.()??0):0)+space.xl,
        gap:space.md
      }}>
      <If when={!!actionError()}>
        <GitNoticeBanner tone="danger" compact={p.compact} text={actionError()}
          actionLabel="关闭" onAction={()=>actionError.set('')}/>
      </If>

      <If when={p.status()}>
        {st=><If when={st().hasChanges} else={
          <View testID="git-changes-empty"
            class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`}
            style={gitCardStyle(p.mobileGlass,'muted')}>
            <View class="flex-row items-center gap-2">
              <Glyph name="resolveCheck" size={16} tone="success"/>
              <Text class={`${typeClass.heading} text-foreground`}>工作区干净</Text>
            </View>
            <Text class={captionClass}>当前没有未提交的修改或未跟踪文件。</Text>
          </View>
        }>
          {renderCommitCard()}

          {renderGroupCard({
            testID:'git-group-conflicts',
            title:'合并冲突',
            scope:'conflict',
            items:conflictEntries,
            tone:'danger',
            headerActions:()=><View/>
          })}

          {renderGroupCard({
            testID:'git-group-staged',
            title:'已暂存',
            scope:'staged',
            items:stagedEntries,
            tone:'default',
            headerActions:()=><View class="flex-row items-center gap-1">
              <Action size="sm" compact variant="ghost" touch={p.compact}
                leadingIcon="minus" label="全部取消暂存"
                disabled={writeBlocked()} busy={busyKey()==='unstage-all'}
                onPress={unstageAll}/>
            </View>
          })}

          {renderGroupCard({
            testID:'git-group-unstaged',
            title:'未暂存',
            scope:'unstaged',
            items:unstagedEntries,
            tone:'default',
            headerActions:()=><View class="flex-row items-center gap-1">
              <Action size="sm" compact variant="ghost" touch={p.compact}
                leadingIcon="plus" label="全部暂存"
                disabled={writeBlocked()} busy={busyKey()==='stage-unstaged'}
                onPress={()=>stageGroup('stage-unstaged',unstagedEntries())}/>
              <Action size="sm" compact variant="danger-text" touch={p.compact}
                label="丢弃全部"
                disabled={writeBlocked()} busy={busyKey()==='discard-unstaged'}
                onPress={()=>void confirmDiscardPaths(unstagedEntries().map(e=>e.path),false)}/>
            </View>
          })}

          {renderGroupCard({
            testID:'git-group-untracked',
            title:'未跟踪',
            scope:'untracked',
            items:untrackedEntries,
            tone:'default',
            headerActions:()=><View class="flex-row items-center gap-1">
              <Action size="sm" compact variant="ghost" touch={p.compact}
                leadingIcon="plus" label="全部暂存"
                disabled={writeBlocked()} busy={busyKey()==='stage-untracked'}
                onPress={()=>stageGroup('stage-untracked',untrackedEntries())}/>
              <Action size="sm" compact variant="danger-text" touch={p.compact}
                label="全部删除"
                disabled={writeBlocked()} busy={busyKey()==='discard-untracked'}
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
    return <View testID="git-change-detail" class="flex-1 gap-2" style={{minWidth:0,minHeight:0}}>
      <If when={sel()} else={
        <View class="flex-1 items-center justify-center p-6 rounded-[10px] border border-border/70 bg-sidebar/35">
          <Text class={captionClass}>点击左侧改动文件查看差异并引用代码行到对话</Text>
        </View>
      }>
        {cur=><>
          <View class="flex-row flex-wrap items-center justify-between gap-2 pb-1 border-b border-border/60" style={{flexShrink:0,minWidth:0}}>
            <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
              <If when={showBack}>
                <IconButton size="sm" compact touch={p.compact} icon="back" label="返回改动列表"
                  onPress={()=>{hapticSelection();selected.set(null);}}/>
              </If>
              <If when={badge()}>
                {b=><View class={`shrink-0 px-1.5 py-0.5 rounded ${b().bg}`}>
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
            <View class="shrink-0 flex-row items-center gap-1">
              <If when={canPreviewFile()}>
                <Action size="sm" compact variant="secondary" touch={p.compact}
                  leadingIcon="fileCode" label="查看全文"
                  onPress={()=>r.openFilePreview(cur().path,undefined,{workspaceOnly:true})}/>
              </If>
              <If when={cur().scope==='staged' && !!matchedEntry()}>
                <Action size="sm" compact variant="ghost" touch={p.compact}
                  leadingIcon="minus" label="取消暂存"
                  disabled={writeBlocked()}
                  onPress={()=>unstageEntry(matchedEntry()!)}/>
              </If>
              <If when={cur().scope!=='staged' && !!matchedEntry()}>
                <Action size="sm" compact variant="tonal" touch={p.compact}
                  leadingIcon="plus" label={cur().scope==='conflict'?'标记解决':'暂存'}
                  disabled={writeBlocked()}
                  onPress={()=>stageEntry(matchedEntry()!)}/>
              </If>
              <If when={cur().scope==='unstaged' || cur().scope==='untracked'}>
                <IconButton size="sm" compact touch={p.compact} icon="trash" danger
                  label={cur().scope==='untracked'?'删除未跟踪文件':'丢弃改动'}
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
            error={diffRes.error()?formatAccessError(diffRes.error(),'读取文件差异失败'):''}
            truncated={currentDiff()?.truncated}
            emptyText={cur().status==='D'?'文件已删除，无更多文本内容':'该文件暂无文本差异'}
            compact={p.compact}
            mobileGlass={p.mobileGlass}
            bottomInset={p.bottomInset}
            onRetry={()=>diffTick.update(n=>n+1)}
            onOpenFullFile={canPreviewFile()?path=>r.openFilePreview(path,undefined,{workspaceOnly:true}):undefined}/>
        </>}
      </If>
    </View>;
  }

  return <View testID="git-changes-view" class="flex-1" style={{minWidth:0,minHeight:0}}>
    <If when={p.wideSplit()} else={
      <If when={!!selected()} else={renderListPane()}>
        {renderDetailPane(true)}
      </If>
    }>
      <View class="flex-1 flex-row gap-3" style={{minWidth:0,minHeight:0}}>
        <View style={{width:300,flexShrink:0,minHeight:0}}>
          {renderListPane()}
        </View>
        <View class="flex-1" style={{minWidth:0,minHeight:0}}>
          {renderDetailPane(false)}
        </View>
      </View>
    </If>
  </View>;
}
