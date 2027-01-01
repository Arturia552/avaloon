import {batch,cleanup,computed,linkedSignal,platform,resource,signal,Text,untracked,View} from 'nsh';
import type {GitBranchesResponse,GitLocalBranch,GitRemoteBranch,GitStatusResponse} from '../../../shared/git';
import {formatAccessError} from '../../../shared/request';
import {
  Action,AppCheckbox,AppInput,AppScroll,AppSelect,EmptyState,Glyph,IconButton,SkeletonBlock,StatusDot,
  captionClass,codeFont,confirmAlert,createDelayedReveal,hapticImpact,hapticNotify,hapticSelection,
  headingClass,layoutSpace,mobileControlMetrics,pushToast,radius,space,tabular,typeClass
} from '../../../shared/ui';
import type {RepoStore} from '../../store/repoStore';
import {GitNoticeBanner,gitCardClass,gitCardStyle,gitSubCardClass,gitSubCardStyle} from './gitShared';

export function GitBranchesView(p:{
  repo:RepoStore;
  root:string;
  refreshSeq:()=>number;
  suppressBlockedBanner?:boolean;
  compact?:boolean;
  mobileGlass?:boolean;
  bottomInset?:()=>number;
  onStatusChange:(next:GitStatusResponse,opts?:{refreshBranches?:boolean;refreshHistory?:boolean;refreshGithub?:boolean})=>void;
}){
  const r=p.repo;
  const isTouch=()=>r.mobile || !platform.desktop;
  const branchRowClass=()=>r.mobile?'':gitSubCardClass(p.mobileGlass);
  const branchRowStyle=()=>r.mobile?undefined:gitSubCardStyle(p.mobileGlass);
  const localSeq=signal(0);
  const busyKey=signal('');
  const actionError=signal('');
  const filterText=linkedSignal(()=>{void p.root;return '';});
  const createOpen=linkedSignal(()=>{void p.root;return false;});
  const newBranchName=linkedSignal(()=>{void p.root;return '';});
  const startPoint=linkedSignal(()=>{void p.root;return '';});
  const switchAfterCreate=linkedSignal(()=>{void p.root;return true;});
  let disposed=false;
  cleanup(()=>{disposed=true;});

  const reqKey=computed(()=>{
    if(!p.root || r.disconnected())return false as const;
    return {
      refresh:p.refreshSeq(),
      local:localSeq(),
      root:p.root
    };
  });

  const branchesRes=resource(
    reqKey,
    async(req,{signal:abort}):Promise<{root:string;data:GitBranchesResponse}>=>{
      const data=await r.git.branches({root:req.root},{signal:abort});
      return {root:req.root,data};
    }
  );

  const data=computed(()=>{
    const result=branchesRes();
    return result?.root===p.root?result.data:undefined;
  });
  const showInitialSkeleton=createDelayedReveal(()=>branchesRes.loading() && !data());

  const writeBlocked=computed(()=>
    !!data()?.writeBlockedReason
    || !!busyKey()
    || r.readOnly()
    || r.disconnected()
  );

  const localNames=computed(()=>new Set((data()?.local??[]).map(b=>b.name)));

  const normalizedFilter=computed(()=>filterText().trim().toLowerCase());
  const filteredLocal=computed(()=>{
    const list=data()?.local??[];
    const q=normalizedFilter();
    return q?list.filter(b=>b.name.toLowerCase().includes(q)):list;
  });
  const filteredRemote=computed(()=>{
    const list=data()?.remote??[];
    const q=normalizedFilter();
    return q?list.filter(b=>b.name.toLowerCase().includes(q) || b.shortName.toLowerCase().includes(q)):list;
  });
  const showFilter=computed(()=>((data()?.local.length??0)+(data()?.remote.length??0))>8);

  const startPointItems=computed(()=>{
    const items:{value:string;title:string}[]=[{value:'',title:'当前 HEAD'}];
    for(const b of data()?.local??[]){
      items.push({value:b.name,title:b.isCurrent?b.name+' (当前)':b.name});
    }
    for(const rb of data()?.remote??[]){
      items.push({value:rb.name,title:rb.name});
    }
    return items;
  });

  const canCreate=computed(()=>
    !writeBlocked()
    && newBranchName().trim().length>0
    && !localNames().has(newBranchName().trim())
  );

  async function runBranchAction(
    key:string,
    fn:()=>Promise<{status:GitStatusResponse}>,
    toastText:string
  ){
    if(untracked(busyKey) || r.readOnly() || r.disconnected())return;
    batch(()=>{
      busyKey.set(key);
      actionError.set('');
    });
    try{
      const res=await fn();
      if(disposed)return;
      p.onStatusChange(res.status,{refreshBranches:true,refreshHistory:true,refreshGithub:true});
      localSeq.update(n=>n+1);
      hapticNotify('success');
      pushToast(toastText,'success');
    }catch(e){
      if(!disposed){
        const msg=formatAccessError(e,'分支操作失败');
        actionError.set(msg);
        pushToast(msg,'danger');
      }
    }finally{
      if(!disposed)busyKey.set('');
    }
  }

  function checkoutLocal(branch:GitLocalBranch){
    if(writeBlocked() || branch.isCurrent || !!branch.worktreePath)return;
    hapticImpact('light');
    void runBranchAction(
      'checkout:'+branch.name,
      ()=>r.git.checkout({root:p.root,branch:branch.name}),
      '已切换到分支 '+branch.name
    );
  }

  function checkoutRemote(remote:GitRemoteBranch){
    if(writeBlocked())return;
    hapticImpact('light');
    const existsLocally=localNames().has(remote.shortName);
    if(existsLocally){
      void runBranchAction(
        'checkout-remote:'+remote.name,
        ()=>r.git.checkout({root:p.root,branch:remote.shortName}),
        '已切换到本地分支 '+remote.shortName
      );
      return;
    }
    void runBranchAction(
      'checkout-remote:'+remote.name,
      ()=>r.git.checkout({root:p.root,branch:remote.name}),
      '已检出远程分支 '+remote.shortName
    );
  }

  async function createBranch(){
    const name=newBranchName().trim();
    if(!name || !canCreate())return;
    const sp=startPoint().trim() || undefined;
    const shouldSwitch=switchAfterCreate() || !!data()?.detached || !data()?.current;
    const prevBranch=data()?.current || '';
    hapticImpact('light');
    batch(()=>{
      busyKey.set('create-branch');
      actionError.set('');
    });
    try{
      let res=await r.git.checkout({
        root:p.root,
        branch:name,
        create:true,
        ...(sp?{startPoint:sp}:{})
      });
      if(!disposed && !shouldSwitch && prevBranch && prevBranch!==name){
        res=await r.git.checkout({root:p.root,branch:prevBranch});
      }
      if(disposed)return;
      batch(()=>{
        newBranchName.set('');
        startPoint.set('');
        createOpen.set(false);
      });
      p.onStatusChange(res.status,{refreshBranches:true,refreshHistory:true,refreshGithub:true});
      localSeq.update(n=>n+1);
      hapticNotify('success');
      pushToast(shouldSwitch?'已创建并切换到分支 '+name:'已创建分支 '+name,'success');
    }catch(e){
      if(!disposed){
        const msg=formatAccessError(e,'创建分支失败');
        actionError.set(msg);
        pushToast(msg,'danger');
      }
    }finally{
      if(!disposed)busyKey.set('');
    }
  }

  async function deleteBranch(branch:GitLocalBranch){
    if(!branch.canDelete || writeBlocked())return;
    const first=await confirmAlert({
      title:`删除本地分支「${branch.name}」？`,
      description:'将执行安全删除（git branch -d），仅移除已合并的分支。',
      closeOnEscape:true,
      closeOnBackdropPress:true,
      actions:[
        {id:'cancel',label:'取消',role:'cancel'},
        {id:'delete',label:'删除分支',role:'destructive'}
      ]
    });
    if(disposed || first?.action!=='delete')return;

    batch(()=>{
      busyKey.set('delete:'+branch.name);
      actionError.set('');
    });
    try{
      const res=await r.git.branchDelete({root:p.root,branch:branch.name,force:false});
      if(disposed)return;
      p.onStatusChange(res.status,{refreshBranches:true,refreshHistory:true});
      localSeq.update(n=>n+1);
      hapticNotify('success');
      pushToast('已删除分支 '+branch.name,'success');
      return;
    }catch(firstErr){
      if(disposed)return;
      const errMsg=formatAccessError(firstErr,'安全删除分支失败');
      busyKey.set('');
      const forceAnswer=await confirmAlert({
        title:`强制删除分支「${branch.name}」？`,
        description:`安全删除失败：${errMsg}\n\n强制删除（git branch -D）后，未合并的提交难以找回。`,
        closeOnEscape:true,
        closeOnBackdropPress:true,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:'force',label:'强制删除',role:'destructive'}
        ]
      });
      if(disposed || forceAnswer?.action!=='force')return;
      await runBranchAction(
        'delete:'+branch.name,
        ()=>r.git.branchDelete({root:p.root,branch:branch.name,force:true}),
        '已强制删除分支 '+branch.name
      );
      return;
    }finally{
      if(!disposed && untracked(busyKey)==='delete:'+branch.name)busyKey.set('');
    }
  }

  function renderBranchesSkeleton(){
    return <View testID="git-branches-loading" class={layoutSpace.cardGap} style={{minWidth:0}}>
      <View class={r.mobile?"px-1":`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.inlineGap}`}
        style={r.mobile?undefined:gitCardStyle(p.mobileGlass)}>
        <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
            <SkeletonBlock width={72} height={18}/>
            <If when={!r.mobile}><SkeletonBlock width={96} height={14}/></If>
          </View>
          <SkeletonBlock width={78} height={26} radius={radius.control}/>
        </View>
      </View>
      <View class={`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.inlineGap}`}
        style={gitCardStyle(p.mobileGlass)}>
        <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
          <SkeletonBlock width={68} height={18}/>
          <SkeletonBlock width={32} height={14}/>
        </View>
        <View class={layoutSpace.inlineGap}>
          <Each of={['54%','68%','46%'] as const} key={w=>w}>{w=><View
            class={`${branchRowClass()} ${layoutSpace.tightGap}`}
            style={branchRowStyle()}>
            <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
              <SkeletonBlock width={w()} height={16}/>
              <SkeletonBlock width={52} height={24} radius={radius.control}/>
            </View>
            <SkeletonBlock width="40%" height={13}/>
          </View>}</Each>
        </View>
      </View>
      <View class={`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.inlineGap}`}
        style={gitCardStyle(p.mobileGlass)}>
        <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
          <SkeletonBlock width={88} height={18}/>
          <SkeletonBlock width={32} height={14}/>
        </View>
        <View class={layoutSpace.tightGap}>
          <Each of={['62%','48%'] as const} key={w=>w}>{w=><View
            class={`${branchRowClass()} flex-row items-center justify-between ${layoutSpace.inlineGap}`}
            style={branchRowStyle()}>
            <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0}}>
              <SkeletonBlock width={w()} height={15}/>
              <SkeletonBlock width={56} height={12}/>
            </View>
            <SkeletonBlock width={48} height={24} radius={radius.control}/>
          </View>}</Each>
        </View>
      </View>
    </View>;
  }

  return <AppScroll testID="git-branches-view" keyboardShouldPersistTaps={r.mobile?'handled':undefined} class="flex-1" style={{minWidth:0,minHeight:0}}
    contentStyle={{
      paddingBottom:(p.mobileGlass?(p.bottomInset?.()??0):0)+space.xl,
      gap:space.md
    }}>
    <If when={r.disconnected() && !data()}>
      <GitNoticeBanner tone="muted" compact={p.compact} mobileGlass={p.mobileGlass}
        text="当前离线，重连后可查看和管理分支。"/>
    </If>

    <If when={showInitialSkeleton()}>
      {renderBranchesSkeleton()}
    </If>

    <If when={!!branchesRes.error() && !branchesRes.loading()}>
      <GitNoticeBanner tone="danger" compact={p.compact} mobileGlass={p.mobileGlass}
        text={formatAccessError(branchesRes.error(),'读取分支列表失败')}
        actionLabel="重试" onAction={()=>localSeq.update(n=>n+1)}/>
    </If>

    <If when={!!actionError()}>
      <GitNoticeBanner tone="danger" compact={p.compact} mobileGlass={p.mobileGlass} text={actionError()}
        actionLabel="关闭" onAction={()=>actionError.set('')}/>
    </If>

    <If when={!!data()?.writeBlockedReason && !p.suppressBlockedBanner}>
      <GitNoticeBanner testID="git-branches-write-blocked" tone="warning" compact={p.compact} mobileGlass={p.mobileGlass}
        text={data()!.writeBlockedReason!}/>
    </If>

    <If when={data()}>
      {res=><>
        <View class={r.mobile?'gap-2':`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.cardGap}`} style={r.mobile?undefined:gitCardStyle(p.mobileGlass)}>
          <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`} style={{minWidth:0,paddingHorizontal:r.mobile?space.xs:undefined}}>
            <View class={`flex-1 flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
              <If when={!r.mobile}><View class="shrink-0"><Glyph name="branch" size={15} tone="muted"/></View></If>
              <Text role="header" accessibilityLevel={3} class={headingClass}>分支管理</Text>
              <If when={!r.mobile}>
                <Text class={captionClass} style={tabular}>
                  {`本地 ${res().local.length} · 远程 ${res().remote.length}`}
                </Text>
              </If>
            </View>
            <Action size="sm" variant={createOpen()?'ghost':'tonal'} compact={!isTouch()} touch={isTouch()}
              leadingIcon={createOpen()?'close':'plus'}
              label={createOpen()?'取消新建':'新建分支'}
              expanded={createOpen()} disabled={busyKey()==='create-branch' || writeBlocked() && !createOpen()}
              onPress={()=>{hapticSelection();createOpen.set(!createOpen());}}/>
          </View>

          <If when={createOpen()}>
            <View testID="git-create-branch-form"
              class={`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.cardGap}`}
              style={gitCardStyle(p.mobileGlass)}>
              <View class={layoutSpace.tightGap}>
                <Text class={`${typeClass.label} text-foreground`}>新分支名称</Text>
                <AppInput testID="git-new-branch-input"
                  autoFocus autoCorrect={false} spellCheck={false}
                  accessibilityLabel="新分支名称"
                  placeholder="例如 feat/git-inspector"
                  readonly={writeBlocked()}
                  value={newBranchName()}
                  onChange={e=>newBranchName.set(e.value)}
                  submitBehavior="submit"
                  onSubmit={()=>void createBranch()}/>
                <If when={!!newBranchName().trim() && localNames().has(newBranchName().trim())}>
                  <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>已存在同名本地分支</Text>
                </If>
              </View>

              <View class={layoutSpace.tightGap}>
                <Text class={`${typeClass.label} text-foreground`}>起点（可选）</Text>
                <AppSelect compact accessibilityLabel="选择分支起点"
                  disabled={writeBlocked()}
                  class="disabled:opacity-50"
                  items={startPointItems()} value={startPoint()}
                  onChange={e=>{if(!writeBlocked())startPoint.set(String(e.value??''));}}/>
              </View>

              <AppCheckbox compact={isTouch()} touch={isTouch()}
                checked={switchAfterCreate() || res().detached || !res().current}
                disabled={writeBlocked() || res().detached || !res().current}
                label={res().detached?'创建并切换（游离 HEAD 下自动切换）':'创建并切换到新分支'}
                onChange={e=>switchAfterCreate.set(e.checked)}/>

              <View class={`flex-row flex-wrap items-center justify-end ${layoutSpace.inlineGap}`}>
                <Action size={isTouch()?'md':'sm'} variant="ghost" touch={isTouch()} label="取消"
                  disabled={busyKey()==='create-branch'}
                  onPress={()=>createOpen.set(false)}/>
                <Action size={isTouch()?'md':'sm'} variant="primary" touch={isTouch()}
                  leadingIcon="plus"
                  label={switchAfterCreate() || res().detached?'创建并切换':'仅创建分支'}
                  disabled={!canCreate()}
                  busy={busyKey()==='create-branch'} busyLabel="创建中"
                  onPress={()=>void createBranch()}/>
              </View>
            </View>
          </If>

          <If when={showFilter()}>
            <AppInput autoCorrect={false} spellCheck={false}
              accessibilityLabel="筛选分支"
              placeholder="筛选本地或远程分支..."
              value={filterText()}
              onChange={e=>filterText.set(e.value)}/>
          </If>
        </View>

        <View testID="git-local-branches-card"
          class={`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.inlineGap}`}
          style={gitCardStyle(p.mobileGlass)}>
          <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
            <Text role="header" accessibilityLevel={3} class={headingClass}>本地分支</Text>
            <Text class={captionClass} style={tabular}>{filteredLocal().length+' 个'}</Text>
          </View>
          <If when={filteredLocal().length>0} else={
            <If when={!!normalizedFilter()} else={
              <EmptyState compact icon="branch"
                title="暂无本地分支"
                description="当前仓库尚无本地分支，可刷新或先提交改动。"
                actionLabel="刷新"
                actionVariant="secondary"
                actionBusy={branchesRes.loading()}
                onAction={()=>localSeq.update(n=>n+1)}/>
            }>
              <EmptyState compact icon="search"
                title="无匹配的本地分支"
                description="可调整关键词或清除筛选。"
                actionLabel="清除筛选"
                actionVariant="secondary"
                onAction={()=>filterText.set('')}/>
            </If>
          }>
            <View class={layoutSpace.inlineGap}>
              <Each of={filteredLocal()} key={b=>b.name}>{(branch,index)=>{
                const touchMinH=()=>isTouch()?mobileControlMetrics.md.minHeight:undefined;
                const checkoutBusy=()=>busyKey()==='checkout:'+branch().name;
                const deleteBusy=()=>busyKey()==='delete:'+branch().name;
                return <View testID={'git-local-branch-'+branch().name}
                  class={`${branchRowClass()} ${layoutSpace.tightGap}`} classList={{'border-t border-border/60 pt-2':r.mobile && index()>0}}
                  style={{minWidth:0,minHeight:touchMinH(),...branchRowStyle()}}>
                  <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
                    <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{minWidth:0,flexGrow:1,flexShrink:1,flexBasis:120}}>
                      <If when={!r.mobile && branch().isCurrent}>
                        <StatusDot tone="primary"/>
                      </If>
                      <Text class={`${typeClass.label} text-foreground`}
                        style={{...codeFont,fontWeight:branch().isCurrent?600:500,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {branch().name}
                      </Text>
                      <If when={branch().isCurrent}>
                        <View class={r.mobile?undefined:'px-2 py-1 rounded-md bg-action-soft'}>
                          <Text class={`${typeClass.micro} font-medium text-action-soft-foreground`}>当前</Text>
                        </View>
                      </If>
                      <If when={!!branch().worktreePath}>
                        <View class="px-2 py-1 rounded-md bg-warning/15">
                          <Text class={`${typeClass.micro} font-medium text-warning`}>worktree 占用</Text>
                        </View>
                      </If>
                    </View>
                    <View class={`shrink-0 flex-row items-center ${isTouch()?layoutSpace.inlineGap:layoutSpace.tightGap}`}>
                      <If when={!branch().isCurrent}>
                        <Action size="sm" compact={!isTouch()} variant="secondary" touch={isTouch()}
                          label="切换"
                          hint={branch().worktreePath?'该分支已被其他 worktree 占用':undefined}
                          disabled={writeBlocked() || !!branch().worktreePath}
                          busy={checkoutBusy()} busyLabel="切换中"
                          onPress={()=>checkoutLocal(branch())}/>
                      </If>
                      <If when={!r.mobile || !branch().isCurrent}>
                        <IconButton size="sm" compact={!isTouch()} touch={isTouch()} icon="trash" danger
                          label={'删除分支 '+branch().name}
                          hint={branch().canDelete?'删除分支 (-d)':(branch().deleteBlockedReason??'不可删除此分支')}
                          disabled={!branch().canDelete || writeBlocked()}
                          busy={deleteBusy()}
                          onPress={()=>void deleteBranch(branch())}/>
                      </If>
                    </View>
                  </View>

                  <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
                    <If when={!!branch().head}>
                      <Text class={captionClass} style={codeFont}>{branch().head.slice(0,7)}</Text>
                    </If>
                    <If when={!!branch().upstream}>
                      <Text class={captionClass} style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {(r.mobile?'':'-> ')+branch().upstream}
                      </Text>
                    </If>
                    <If when={branch().ahead>0}>
                      <Text class={`${typeClass.caption} text-primary font-medium`} style={tabular}>
                        {'↑'+branch().ahead}
                      </Text>
                    </If>
                    <If when={branch().behind>0}>
                      <Text class={`${typeClass.caption} text-warning font-medium`} style={tabular}>
                        {'↓'+branch().behind}
                      </Text>
                    </If>
                  </View>

                  <If when={!!branch().worktreePath}>
                    <Text class={`${typeClass.micro} text-muted-foreground`}
                      style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
                      {'占用目录：'+branch().worktreePath}
                    </Text>
                  </If>
                </View>;
              }}</Each>
            </View>
          </If>
        </View>

        <View testID="git-remote-branches-card"
          class={`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.inlineGap}`}
          style={gitCardStyle(p.mobileGlass)}>
          <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
            <Text role="header" accessibilityLevel={3} class={headingClass}>远程跟踪分支</Text>
            <Text class={captionClass} style={tabular}>{filteredRemote().length+' 个'}</Text>
          </View>
          <If when={filteredRemote().length>0} else={
            <If when={!!normalizedFilter()} else={
              <EmptyState compact icon="remote"
                title="暂无远程跟踪分支"
                description="配置远程仓库并执行 Fetch 后会显示在这里。"
                actionLabel="刷新"
                actionVariant="secondary"
                actionBusy={branchesRes.loading()}
                onAction={()=>localSeq.update(n=>n+1)}/>
            }>
              <EmptyState compact icon="search"
                title="无匹配的远程分支"
                description="可调整关键词或清除筛选。"
                actionLabel="清除筛选"
                actionVariant="secondary"
                onAction={()=>filterText.set('')}/>
            </If>
          }>
            <View class={layoutSpace.tightGap}>
              <Each of={filteredRemote()} key={rb=>rb.name}>{(rb,index)=>{
                const hasLocal=()=>localNames().has(rb().shortName);
                const rowBusy=()=>busyKey()==='checkout-remote:'+rb().name;
                return <View class={`${branchRowClass()} flex-row items-center justify-between ${layoutSpace.inlineGap}`}
                  classList={{'border-t border-border/60 pt-2':r.mobile && index()>0}}
                  style={{minWidth:0,...branchRowStyle()}}>
                  <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0}}>
                    <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
                      <View class={r.mobile?'shrink-0':'shrink-0 px-2 py-1 rounded-md bg-muted/80'}>
                        <Text class={`${typeClass.micro} text-muted-foreground`} style={codeFont}>
                          {rb().remote}
                        </Text>
                      </View>
                      <Text class={`${typeClass.label} text-foreground`}
                        style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {rb().shortName}
                      </Text>
                    </View>
                    <If when={!!rb().head}>
                      <Text class={captionClass} style={codeFont}>{rb().head.slice(0,7)}</Text>
                    </If>
                  </View>
                  <If when={!r.mobile || !hasLocal() || res().current!==rb().shortName}>
                    <Action size="sm" compact={!isTouch()} variant="ghost" touch={isTouch()}
                      label={hasLocal()?'切到本地':'检出'}
                      hint={hasLocal()?'切换到同名本地分支 '+rb().shortName:'创建并跟踪本地分支 '+rb().shortName}
                      disabled={writeBlocked()} busy={rowBusy()} busyLabel={hasLocal()?'切换中':'检出中'}
                      onPress={()=>checkoutRemote(rb())}/>
                  </If>
                </View>;
              }}</Each>
            </View>
          </If>
        </View>
      </>}
    </If>
  </AppScroll>;
}
