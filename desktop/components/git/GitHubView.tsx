import {batch,cleanup,computed,effect,linkedSignal,localeSettings,platform,resource,signal,Text,untracked,View} from 'nsh';
import {Button} from 'nsh/base';
import type {
  GitHubAuthSource,GitHubAuthStatus,GitHubBranchStatusResponse,
  GitHubCheckOverall,GitHubIssueDetailResponse,GitHubIssueSummary,
  GitHubItemStateFilter,GitHubLabel,GitHubPullDetailResponse,
  GitHubPullSummary,GitHubRateLimit,GitHubRepoResponse
} from '../../../shared/git';
import {formatAccessError} from '../../../shared/request';
import {
  Action,AppProgress,AppScroll,AppSelect,AppTab,AppTabs,Glyph,IconButton,StatusDot,
  captionClass,codeFont,focusRingClass,formatMessageTime,hapticSelection,
  mobileTouchSize,pressScale,pressTransition,space,tabular,typeClass,
  type SemanticTone
} from '../../../shared/ui';
import type {RepoStore} from '../../store/repoStore';
import {ReportBody,openExternalLink} from '../../WorkbenchUI';
import {GitNoticeBanner,GitStatPair,formatIsoTime,gitCardClass,gitCardStyle,gitSubCardClass,gitSubCardStyle,quoteTextToChat} from './gitShared';

type GitHubTabKind='pulls'|'issues';
type SelectedDetail={kind:'pull'|'issue';number:number}|null;

const LIST_PER_PAGE=20;

const STATE_OPTIONS:readonly {value:GitHubItemStateFilter;label:string}[]=[
  {value:'open',label:'开放'},
  {value:'closed',label:'已关闭'},
  {value:'all',label:'全部'}
];

function validHexColor(raw?:string):string|null{
  if(!raw)return null;
  const clean=raw.trim().replace(/^#/,'');
  return /^[0-9a-fA-F]{6}$/.test(clean)?'#'+clean:null;
}

function authSourceMeta(source:GitHubAuthSource):{label:string;tone:SemanticTone}{
  if(source==='pat')return {label:'PAT 凭据',tone:'success'};
  if(source==='gh_cli')return {label:'gh CLI',tone:'success'};
  return {label:'匿名只读',tone:'muted'};
}

function checkTone(status:string,conclusion?:string):SemanticTone{
  const c=(conclusion || '').toLowerCase();
  const s=(status || '').toLowerCase();
  if(c==='success')return 'success';
  if(['failure','timed_out','cancelled','action_required','startup_failure'].includes(c))return 'danger';
  if(['neutral','skipped','stale'].includes(c))return 'muted';
  if(['queued','in_progress','pending','waiting','requested'].includes(s))return 'primary';
  return 'muted';
}

function overallCheckMeta(overall:GitHubCheckOverall):{label:string;tone:SemanticTone}{
  switch(overall){
    case 'success':return {label:'CI 通过',tone:'success'};
    case 'failure':return {label:'CI 失败',tone:'danger'};
    case 'pending':return {label:'CI 运行中',tone:'primary'};
    case 'neutral':return {label:'CI 中性',tone:'muted'};
    default:return {label:'无检查项',tone:'muted'};
  }
}

function pullStateBadge(item:Pick<GitHubPullSummary,'state'|'draft'|'merged'>):{label:string;bg:string;text:string}{
  if(item.merged)return {label:'已合并',bg:'bg-lead-avatar',text:'text-lead-ink'};
  if(item.draft)return {label:'草稿',bg:'bg-muted/80',text:'text-muted-foreground'};
  if(item.state.toLowerCase()==='open')return {label:'开放',bg:'bg-success/12',text:'text-success'};
  return {label:'已关闭',bg:'bg-destructive/12',text:'text-destructive'};
}

function issueStateBadge(state:string,reason?:string):{label:string;bg:string;text:string}{
  if(state.toLowerCase()==='open')return {label:'开放',bg:'bg-success/12',text:'text-success'};
  if(reason==='not_planned')return {label:'不计划处理',bg:'bg-muted/80',text:'text-muted-foreground'};
  return {label:'已关闭',bg:'bg-lead-avatar',text:'text-lead-ink'};
}

function reviewStateMeta(state?:string):{label:string;bg:string;text:string}|null{
  if(!state)return null;
  const upper=state.toUpperCase();
  if(upper==='APPROVED')return {label:'已批准',bg:'bg-success/12',text:'text-success'};
  if(upper==='CHANGES_REQUESTED')return {label:'请求修改',bg:'bg-destructive/12',text:'text-destructive'};
  if(upper==='COMMENTED')return {label:'评审评论',bg:'bg-action-soft',text:'text-action-soft-foreground'};
  if(upper==='DISMISSED')return {label:'已撤回',bg:'bg-muted/80',text:'text-muted-foreground'};
  return {label:state,bg:'bg-muted/80',text:'text-muted-foreground'};
}

function pullFileStatusBadge(status:string):{label:string;bg:string;text:string}{
  const lower=status.toLowerCase();
  if(lower==='added')return {label:'新增',bg:'bg-success/12',text:'text-success'};
  if(lower==='removed')return {label:'删除',bg:'bg-destructive/12',text:'text-destructive'};
  if(lower==='renamed')return {label:'重命名',bg:'bg-primary/12',text:'text-primary'};
  return {label:'修改',bg:'bg-warning/12',text:'text-warning'};
}

function LabelChips(p:{labels:readonly GitHubLabel[]}){
  return <If when={p.labels.length>0}>
    <View class="flex-row flex-wrap items-center gap-1" style={{minWidth:0}}>
      <Each of={p.labels} key={l=>l.name}>{label=>{
        const dotColor=()=>validHexColor(label().color);
        return <View class="flex-row items-center gap-1 px-1.5 py-0.5 rounded bg-muted/75 border border-border/60">
          <If when={dotColor()}>
            {hex=><View accessible={false} class="w-[7px] h-[7px] rounded-full" style={{backgroundColor:hex()}}/>}
          </If>
          <Text class={`${typeClass.micro} text-foreground/90`} style={{numberOfLines:1}}>
            {label().name}
          </Text>
        </View>;
      }}</Each>
    </View>
  </If>;
}

export function GitHubView(p:{
  repo:RepoStore;
  root:string;
  refreshSeq:()=>number;
  branchStatus:()=>GitHubBranchStatusResponse|null;
  initialPullNumber?:()=>number|null;
  onClearInitialPull?:()=>void;
  wideSplit:()=>boolean;
  compact?:boolean;
  mobileGlass?:boolean;
  bottomInset?:()=>number;
  onOpenSettings?:()=>void;
}){
  const r=p.repo;
  const timeZone=computed(()=>localeSettings().timeZone);
  const localSeq=signal(0);
  const forceRefreshFlag=signal(false);
  const selectedRemote=linkedSignal(()=>{void p.root;return '';});
  const tabKind=linkedSignal<GitHubTabKind>(()=>{void p.root;return 'pulls';});
  const stateFilter=linkedSignal<GitHubItemStateFilter>(()=>{void p.root;return 'open';});
  const selectedDetail=linkedSignal<SelectedDetail>(()=>{void p.root;return null;});
  const detailTick=signal(0);
  const detailForceRefresh=signal(false);
  const expandedPatchFiles=linkedSignal<Set<string>>(()=>{void p.root;void selectedDetail();return new Set();});

  const pullsList=signal<GitHubPullSummary[]>([]);
  const pullsHasMore=signal(false);
  const pullsPage=signal(1);
  const issuesList=signal<GitHubIssueSummary[]>([]);
  const issuesHasMore=signal(false);
  const issuesPage=signal(1);
  const listLoading=signal(false);
  const listLoadingMore=signal(false);
  const listError=signal('');
  const latestRateLimit=signal<GitHubRateLimit|undefined>(undefined);

  let loadedPullsScope='';
  let loadedIssuesScope='';
  let listGen=0;
  let listAbort:AbortController|null=null;
  let disposed=false;
  cleanup(()=>{
    disposed=true;
    listAbort?.abort();
  });

  // Reset list cache and cancel in-flight requests when switching repositories.
  effect(()=>{
    void p.root;
    listAbort?.abort();
    listGen++;
    loadedPullsScope='';
    loadedIssuesScope='';
    batch(()=>{
      pullsList.set([]);
      pullsHasMore.set(false);
      pullsPage.set(1);
      issuesList.set([]);
      issuesHasMore.set(false);
      issuesPage.set(1);
      listLoading.set(false);
      listLoadingMore.set(false);
      listError.set('');
    });
  });

  // Jump directly to a PR when opened from top sync bar's CI / open PR badge.
  effect(()=>{
    const prNum=p.initialPullNumber?.();
    if(prNum!=null && prNum>0){
      batch(()=>{
        tabKind.set('pulls');
        selectedDetail.set({kind:'pull',number:prNum});
      });
      p.onClearInitialPull?.();
    }
  });

  // Repo detection resource.
  const repoReqKey=computed(()=>{
    if(!p.root || r.disconnected())return false as const;
    return {
      key:`${p.root}\0${selectedRemote()}\0${p.refreshSeq()}\0${localSeq()}`,
      root:p.root,
      remote:selectedRemote() || undefined
    };
  });

  const repoRes=resource(
    repoReqKey,
    async(req,{signal:abort}):Promise<{key:string;data:GitHubRepoResponse}>=>{
      const data=await r.git.github.repo({
        root:req.root,
        ...(req.remote?{remote:req.remote}:{})
      },{signal:abort});
      return {key:req.key,data};
    }
  );

  const repoInfo=computed<GitHubRepoResponse|undefined>(()=>{
    const req=repoReqKey();
    const res=repoRes();
    if(!req || !res || res.key!==req.key)return undefined;
    return res.data;
  });

  const activeRemote=computed(()=>selectedRemote() || repoInfo()?.remoteName || '');

  // Auth status resource.
  const authReqKey=computed(()=>{
    if(r.disconnected())return false as const;
    return {
      key:`${p.refreshSeq()}\0${localSeq()}`,
      forceRefresh:untracked(forceRefreshFlag)
    };
  });

  const authRes=resource(
    authReqKey,
    async(req,{signal:abort}):Promise<{key:string;data:GitHubAuthStatus}>=>{
      const data=await r.git.github.authStatus({forceRefresh:req.forceRefresh},{signal:abort});
      return {key:req.key,data};
    }
  );

  const authStatus=computed<GitHubAuthStatus|undefined>(()=>{
    const req=authReqKey();
    const res=authRes();
    if(!req || !res || res.key!==req.key)return undefined;
    return res.data;
  });

  const effectiveRateLimit=computed<GitHubRateLimit|undefined>(()=>
    latestRateLimit() ?? p.branchStatus()?.rateLimit ?? authStatus()?.rateLimit
  );

  async function fetchItems(
    root:string,
    remote:string,
    kind:GitHubTabKind,
    state:GitHubItemStateFilter,
    page:number,
    append:boolean,
    forceRefresh:boolean
  ){
    if(!root || r.disconnected())return;
    listAbort?.abort();
    const abort=new AbortController();
    listAbort=abort;
    const gen=++listGen;
    const scope=`${root}\0${remote}\0${state}`;
    batch(()=>{
      if(append)listLoadingMore.set(true);
      else{
        listLoading.set(true);
        if(kind==='pulls' && loadedPullsScope!==scope){
          pullsList.set([]);
          pullsHasMore.set(false);
          pullsPage.set(1);
        }else if(kind==='issues' && loadedIssuesScope!==scope){
          issuesList.set([]);
          issuesHasMore.set(false);
          issuesPage.set(1);
        }
      }
      listError.set('');
    });
    try{
      if(kind==='pulls'){
        const res=await r.git.github.pulls({
          root,
          ...(remote?{remote}:{}),
          state,
          page,
          perPage:LIST_PER_PAGE,
          forceRefresh
        },{signal:abort.signal});
        if(disposed || gen!==listGen || abort.signal.aborted)return;
        loadedPullsScope=scope;
        batch(()=>{
          if(append){
            const prev=untracked(pullsList);
            const seen=new Set(prev.map(i=>i.number));
            pullsList.set([...prev,...res.items.filter(i=>!seen.has(i.number))]);
          }else{
            pullsList.set(res.items);
          }
          pullsHasMore.set(!!res.hasMore);
          pullsPage.set(page);
          if(res.rateLimit)latestRateLimit.set(res.rateLimit);
        });
      }else{
        const res=await r.git.github.issues({
          root,
          ...(remote?{remote}:{}),
          state,
          page,
          perPage:LIST_PER_PAGE,
          forceRefresh
        },{signal:abort.signal});
        if(disposed || gen!==listGen || abort.signal.aborted)return;
        loadedIssuesScope=scope;
        batch(()=>{
          if(append){
            const prev=untracked(issuesList);
            const seen=new Set(prev.map(i=>i.number));
            issuesList.set([...prev,...res.items.filter(i=>!seen.has(i.number))]);
          }else{
            issuesList.set(res.items);
          }
          issuesHasMore.set(!!res.hasMore);
          issuesPage.set(page);
          if(res.rateLimit)latestRateLimit.set(res.rateLimit);
        });
      }
    }catch(e){
      if(disposed || gen!==listGen || abort.signal.aborted)return;
      listError.set(formatAccessError(e,kind==='pulls'?'获取 Pull Requests 失败':'获取 Issues 失败'));
    }finally{
      if(!disposed && gen===listGen){
        batch(()=>{
          listLoading.set(false);
          listLoadingMore.set(false);
          if(untracked(forceRefreshFlag))forceRefreshFlag.set(false);
        });
      }
    }
  }

  effect(()=>{
    const info=repoInfo();
    const kind=tabKind();
    const st=stateFilter();
    const remote=activeRemote();
    const root=p.root;
    void p.refreshSeq();
    void localSeq();
    if(!info?.connected || !root || r.disconnected())return;
    const force=untracked(forceRefreshFlag);
    void fetchItems(root,remote,kind,st,1,false,force);
  });

  // PR Detail resource.
  const pullDetailKey=computed(()=>{
    const sel=selectedDetail();
    const info=repoInfo();
    if(!sel || sel.kind!=='pull' || !info?.connected || !p.root || r.disconnected())return false as const;
    return {
      key:`${p.root}\0${activeRemote()}\0pull\0${sel.number}\0${detailTick()}`,
      root:p.root,
      remote:activeRemote() || undefined,
      number:sel.number,
      forceRefresh:untracked(detailForceRefresh)
    };
  });

  const pullDetailRes=resource(
    pullDetailKey,
    async(req,{signal:abort}):Promise<{key:string;data:GitHubPullDetailResponse}>=>{
      try{
        const data=await r.git.github.pullDetail({
          root:req.root,
          ...(req.remote?{remote:req.remote}:{}),
          number:req.number,
          forceRefresh:req.forceRefresh
        },{signal:abort});
        if(!abort.aborted && data.rateLimit)latestRateLimit.set(data.rateLimit);
        return {key:req.key,data};
      }finally{
        if(!abort.aborted && untracked(detailForceRefresh))detailForceRefresh.set(false);
      }
    }
  );

  const pullDetail=computed<GitHubPullDetailResponse|undefined>(()=>{
    const req=pullDetailKey();
    const res=pullDetailRes();
    if(!req || !res || res.key!==req.key)return undefined;
    return res.data;
  });

  // Issue Detail resource.
  const issueDetailKey=computed(()=>{
    const sel=selectedDetail();
    const info=repoInfo();
    if(!sel || sel.kind!=='issue' || !info?.connected || !p.root || r.disconnected())return false as const;
    return {
      key:`${p.root}\0${activeRemote()}\0issue\0${sel.number}\0${detailTick()}`,
      root:p.root,
      remote:activeRemote() || undefined,
      number:sel.number,
      forceRefresh:untracked(detailForceRefresh)
    };
  });

  const issueDetailRes=resource(
    issueDetailKey,
    async(req,{signal:abort}):Promise<{key:string;data:GitHubIssueDetailResponse}>=>{
      try{
        const data=await r.git.github.issueDetail({
          root:req.root,
          ...(req.remote?{remote:req.remote}:{}),
          number:req.number,
          forceRefresh:req.forceRefresh
        },{signal:abort});
        if(!abort.aborted && data.rateLimit)latestRateLimit.set(data.rateLimit);
        return {key:req.key,data};
      }finally{
        if(!abort.aborted && untracked(detailForceRefresh))detailForceRefresh.set(false);
      }
    }
  );

  const issueDetail=computed<GitHubIssueDetailResponse|undefined>(()=>{
    const req=issueDetailKey();
    const res=issueDetailRes();
    if(!req || !res || res.key!==req.key)return undefined;
    return res.data;
  });

  function refreshAll(){
    hapticSelection();
    forceRefreshFlag.set(true);
    localSeq.update(n=>n+1);
    if(selectedDetail()){
      detailForceRefresh.set(true);
      detailTick.update(n=>n+1);
    }
  }

  function refreshDetail(){
    hapticSelection();
    detailForceRefresh.set(true);
    detailTick.update(n=>n+1);
  }

  function toggleFilePatch(filename:string){
    hapticSelection();
    const next=new Set(expandedPatchFiles());
    if(next.has(filename))next.delete(filename);
    else next.add(filename);
    expandedPatchFiles.set(next);
  }

  function renderAuthBar(){
    const auth=authStatus;
    const source=():GitHubAuthSource=>auth()?.source ?? repoInfo()?.authSource ?? 'anonymous';
    const meta=computed(()=>authSourceMeta(source()));
    const rl=effectiveRateLimit;
    const rateTone=computed<SemanticTone>(()=>{
      const cur=rl();
      if(!cur)return 'muted';
      if(cur.remaining===0)return 'danger';
      if(cur.remaining<=10)return 'warning';
      return 'muted';
    });
    const resetLabel=computed(()=>{
      const cur=rl();
      if(!cur || !cur.resetAt || cur.remaining>10)return '';
      const formatted=formatMessageTime(cur.resetAt,undefined,timeZone());
      return formatted?' · 重置 '+formatted:'';
    });

    return <View testID="github-auth-bar"
      class="flex-row flex-wrap items-center justify-between gap-2 pt-2 border-t border-border/60"
      style={{minWidth:0}}>
      <View class="flex-1 flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
        <View class="flex-row items-center gap-1.5">
          <StatusDot tone={meta().tone}/>
          <Text class={`${typeClass.caption} font-medium text-foreground`}>{meta().label}</Text>
          <If when={!!auth()?.user?.login}>
            <Text class={captionClass} style={codeFont}>{'@'+auth()!.user!.login}</Text>
          </If>
        </View>
        <If when={rl()}>
          {limit=><Text class={`${typeClass.caption} `+(rateTone()==='danger'?'text-destructive font-medium':rateTone()==='warning'?'text-warning font-medium':'text-muted-foreground')}
            style={tabular}>
            {`API 限额 ${limit().remaining}/${limit().limit}${resetLabel()}`}
          </Text>}
        </If>
        <If when={!!auth()?.error}>
          <Text class={`${typeClass.caption} text-warning`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
            {auth()!.error}
          </Text>
        </If>
      </View>
      <If when={!!p.onOpenSettings}>
        <Action size="sm" compact variant="ghost" touch={p.compact}
          leadingIcon="settings" label={auth()?.hasPat?'管理 PAT':'配置 PAT'}
          onPress={()=>p.onOpenSettings?.()}/>
      </If>
    </View>;
  }

  function renderHeaderCard(infoAcc:()=>GitHubRepoResponse){
    const info=infoAcc;
    const remoteItems=computed(()=>info().remotes.map(rm=>({
      value:rm.name,
      title:`${rm.name} · ${rm.owner}/${rm.repo}`
    })));
    const newPrUrl=()=>p.branchStatus()?.newPrUrl || '';

    return <View testID="github-repo-header"
      class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`}
      style={{flexShrink:0,...gitCardStyle(p.mobileGlass)}}>
      <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
        <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
          <Glyph name="remote" size={15} tone="muted"/>
          <If when={info().remotes.length>1} else={
            <Text class={`${typeClass.heading} text-foreground`}
              style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {info().owner && info().repo?`${info().owner}/${info().repo}`:'GitHub 仓库'}
            </Text>
          }>
            <AppSelect compact accessibilityLabel="切换 GitHub 远端"
              items={remoteItems()} value={activeRemote()}
              onChange={e=>{
                selectedRemote.set(String(e.value??''));
                selectedDetail.set(null);
              }}/>
          </If>
        </View>
        <View class="shrink-0 flex-row flex-wrap items-center gap-1">
          <If when={!!newPrUrl()}>
            <Action size="sm" compact variant="tonal" touch={p.compact}
              leadingIcon="plus" label="新建 PR"
              hint="在 GitHub 浏览器中创建 Pull Request"
              onPress={()=>void openExternalLink(newPrUrl())}/>
          </If>
          <If when={!!info().htmlUrl}>
            <IconButton size="sm" compact touch={p.compact} icon="expand" iconSize={13}
              label="在 GitHub 打开仓库" hint="在浏览器中打开 GitHub 仓库"
              onPress={()=>void openExternalLink(info().htmlUrl!)}/>
          </If>
          <IconButton size="sm" compact touch={p.compact} icon="refresh" iconSize={13}
            label="刷新 GitHub 数据" busy={listLoading() || repoRes.loading()}
            onPress={refreshAll}/>
        </View>
      </View>

      {renderAuthBar()}
    </View>;
  }

  function renderPullRow(itemAcc:()=>GitHubPullSummary){
    const item=itemAcc;
    const badge=computed(()=>pullStateBadge(item()));
    const active=computed(()=>selectedDetail()?.kind==='pull' && selectedDetail()?.number===item().number);
    const updated=computed(()=>formatIsoTime(item().updatedAt,timeZone()));
    const touchMinH=()=>p.compact || !platform.desktop?(mobileTouchSize()??44):undefined;

    return <View testID={'github-pr-row-'+item().number}
      class={'rounded-lg border p-3 gap-2 '+(active()?'bg-accent/75 border-ring/40':'bg-card border-border/75')}
      style={{minWidth:0}}>
      <Button accessibilityLabel={`查看 Pull Request #${item().number} ${item().title}`}
        selected={active()}
        onPress={()=>{hapticSelection();detailForceRefresh.set(false);selectedDetail.set({kind:'pull',number:item().number});}}
        class={'w-full gap-1.5 '+focusRingClass}
        activeStyle={pressScale()}
        style={{minWidth:0,minHeight:touchMinH(),alignItems:'stretch',...pressTransition()}}>
        <View class="flex-row items-start gap-2" style={{minWidth:0}}>
          <View class={`shrink-0 px-1.5 py-0.5 rounded ${badge().bg}`}>
            <Text class={`${typeClass.micro} font-medium ${badge().text}`}>{badge().label}</Text>
          </View>
          <Text class={`flex-1 ${typeClass.label} text-foreground`}
            style={{fontWeight:active()?600:500,minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
            {`#${item().number} ${item().title}`}
          </Text>
        </View>

        <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
          <Text class={`${typeClass.micro} text-muted-foreground`}
            style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
            {`${item().headRef} -> ${item().baseRef}`}
          </Text>
        </View>

        <LabelChips labels={item().labels}/>

        <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
          <Text class={captionClass} style={codeFont}>{'@'+item().author.login}</Text>
          <If when={!!updated()}>
            <Text class={captionClass} style={tabular}>{updated()}</Text>
          </If>
          <If when={item().commentsCount>0}>
            <Text class={captionClass} style={tabular}>{item().commentsCount+' 条评论'}</Text>
          </If>
        </View>
      </Button>

      <View class="flex-row flex-wrap items-center justify-end gap-1 pt-1 border-t border-border/50">
        <Action size="sm" compact variant="ghost" touch={p.compact}
          leadingIcon="quote" label="引用到对话"
          disabled={r.readOnly() || !item().quoteText}
          onPress={()=>quoteTextToChat(r,item().quoteText,p.compact)}/>
        <Action size="sm" compact variant="ghost" touch={p.compact}
          leadingIcon="expand" label="在 GitHub 打开"
          onPress={()=>void openExternalLink(item().htmlUrl)}/>
      </View>
    </View>;
  }

  function renderIssueRow(itemAcc:()=>GitHubIssueSummary){
    const item=itemAcc;
    const badge=computed(()=>issueStateBadge(item().state));
    const active=computed(()=>selectedDetail()?.kind==='issue' && selectedDetail()?.number===item().number);
    const updated=computed(()=>formatIsoTime(item().updatedAt,timeZone()));
    const touchMinH=()=>p.compact || !platform.desktop?(mobileTouchSize()??44):undefined;

    return <View testID={'github-issue-row-'+item().number}
      class={'rounded-lg border p-3 gap-2 '+(active()?'bg-accent/75 border-ring/40':'bg-card border-border/75')}
      style={{minWidth:0}}>
      <Button accessibilityLabel={`查看 Issue #${item().number} ${item().title}`}
        selected={active()}
        onPress={()=>{hapticSelection();detailForceRefresh.set(false);selectedDetail.set({kind:'issue',number:item().number});}}
        class={'w-full gap-1.5 '+focusRingClass}
        activeStyle={pressScale()}
        style={{minWidth:0,minHeight:touchMinH(),alignItems:'stretch',...pressTransition()}}>
        <View class="flex-row items-start gap-2" style={{minWidth:0}}>
          <View class={`shrink-0 px-1.5 py-0.5 rounded ${badge().bg}`}>
            <Text class={`${typeClass.micro} font-medium ${badge().text}`}>{badge().label}</Text>
          </View>
          <Text class={`flex-1 ${typeClass.label} text-foreground`}
            style={{fontWeight:active()?600:500,minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
            {`#${item().number} ${item().title}`}
          </Text>
        </View>

        <LabelChips labels={item().labels}/>

        <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
          <Text class={captionClass} style={codeFont}>{'@'+item().author.login}</Text>
          <If when={!!updated()}>
            <Text class={captionClass} style={tabular}>{updated()}</Text>
          </If>
          <If when={item().commentsCount>0}>
            <Text class={captionClass} style={tabular}>{item().commentsCount+' 条评论'}</Text>
          </If>
          <If when={item().assignees.length>0}>
            <Text class={captionClass} style={{...codeFont,numberOfLines:1}}>
              {'指派: '+item().assignees.map(a=>'@'+a.login).join(', ')}
            </Text>
          </If>
        </View>
      </Button>

      <View class="flex-row flex-wrap items-center justify-end gap-1 pt-1 border-t border-border/50">
        <Action size="sm" compact variant="ghost" touch={p.compact}
          leadingIcon="quote" label="引用到对话"
          disabled={r.readOnly() || !item().quoteText}
          onPress={()=>quoteTextToChat(r,item().quoteText,p.compact)}/>
        <Action size="sm" compact variant="ghost" touch={p.compact}
          leadingIcon="expand" label="在 GitHub 打开"
          onPress={()=>void openExternalLink(item().htmlUrl)}/>
      </View>
    </View>;
  }

  function renderListPane(){
    const isPulls=()=>tabKind()==='pulls';
    const hasMore=()=>isPulls()?pullsHasMore():issuesHasMore();
    const curPage=()=>isPulls()?pullsPage():issuesPage();
    const count=()=>isPulls()?pullsList().length:issuesList().length;

    return <View class="flex-1 gap-2" style={{minWidth:0,minHeight:0}}>
      <View class="flex-row flex-wrap items-center justify-between gap-2" style={{flexShrink:0,minWidth:0}}>
        <AppTabs variant="segmented" compact orientation="horizontal" accessibilityLabel="GitHub 列表类型">
          <AppTab label="Pull Requests" selected={isPulls()}
            onPress={()=>{hapticSelection();tabKind.set('pulls');}}/>
          <AppTab label="Issues" selected={!isPulls()}
            onPress={()=>{hapticSelection();tabKind.set('issues');}}/>
        </AppTabs>

        <View class="flex-row items-center gap-1">
          <Each of={STATE_OPTIONS} key={opt=>opt.value}>{opt=>{
            const active=()=>stateFilter()===opt().value;
            return <Action size="sm" compact
              variant={active()?'tonal':'ghost'}
              touch={p.compact}
              selected={active()}
              label={opt().label}
              onPress={()=>{hapticSelection();stateFilter.set(opt().value);}}/>;
          }}</Each>
        </View>
      </View>

      <AppScroll testID="github-items-list" class="flex-1" style={{minWidth:0,minHeight:0}}
        contentStyle={{
          paddingBottom:(p.mobileGlass?(p.bottomInset?.()??0):0)+space.xl,
          gap:space.sm
        }}>
        <If when={listLoading() && count()===0}>
          <View class="p-4 gap-2">
            <Text class={captionClass}>{isPulls()?'正在加载 Pull Requests...':'正在加载 Issues...'}</Text>
            <AppProgress class="w-full" indeterminate accessibilityLabel="正在加载列表"/>
          </View>
        </If>

        <If when={!!listError() && !listLoading()}>
          <GitNoticeBanner tone="danger" compact={p.compact} text={listError()}
            actionLabel="重试" onAction={refreshAll}/>
        </If>

        <If when={!listLoading() && !listError() && count()===0}>
          <View class={`${gitCardClass(p.mobileGlass,p.compact)} gap-1`} style={gitCardStyle(p.mobileGlass,'muted')}>
            <Text class={`${typeClass.heading} text-foreground`}>
              {isPulls()?'暂无匹配的 Pull Request':'暂无匹配的 Issue'}
            </Text>
            <Text class={captionClass}>可切换状态筛选（开放 / 已关闭 / 全部）或刷新查看。</Text>
          </View>
        </If>

        <If when={isPulls()} else={
          <View class="gap-2" style={{minWidth:0}}>
            <Each of={issuesList()} key={i=>i.number}>
              {item=>renderIssueRow(item)}
            </Each>
          </View>
        }>
          <View class="gap-2" style={{minWidth:0}}>
            <Each of={pullsList()} key={pr=>pr.number}>
              {item=>renderPullRow(item)}
            </Each>
          </View>
        </If>

        <If when={hasMore()}>
          <View class="pt-2 items-center">
            <Action size="sm" variant="secondary" touch={p.compact}
              label="加载更多"
              busy={listLoadingMore()} busyLabel="加载中"
              disabled={listLoadingMore() || listLoading()}
              onPress={()=>void fetchItems(p.root,activeRemote(),tabKind(),stateFilter(),curPage()+1,true,false)}/>
          </View>
        </If>
      </AppScroll>
    </View>;
  }

  function renderPullDetail(showBack:boolean){
    const d=pullDetail;
    return <AppScroll testID="github-pull-detail" class="flex-1" style={{minWidth:0,minHeight:0}}
      contentStyle={{
        paddingBottom:(p.mobileGlass?(p.bottomInset?.()??0):0)+space.xl,
        gap:space.md
      }}>
      <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
        <View class="flex-row items-center gap-1">
          <If when={showBack}>
            <Action size="sm" compact variant="ghost" touch={p.compact}
              leadingIcon="back" label="返回列表"
              onPress={()=>{hapticSelection();selectedDetail.set(null);}}/>
          </If>
          <IconButton size="sm" compact touch={p.compact} icon="refresh" iconSize={13}
            label="刷新 PR 详情" busy={pullDetailRes.loading()}
            onPress={refreshDetail}/>
        </View>
        <If when={d()}>
          {res=><View class="flex-row flex-wrap items-center gap-1">
            <Action size="sm" compact variant="tonal" touch={p.compact}
              leadingIcon="quote" label="引用到对话"
              disabled={r.readOnly() || !(res().quoteText || res().pull.quoteText)}
              onPress={()=>quoteTextToChat(r,res().quoteText || res().pull.quoteText || '',p.compact)}/>
            <Action size="sm" compact variant="secondary" touch={p.compact}
              leadingIcon="expand" label="在 GitHub 打开"
              onPress={()=>void openExternalLink(res().pull.htmlUrl)}/>
          </View>}
        </If>
      </View>

      <If when={pullDetailRes.loading() && !d()}>
        <View class="p-4 gap-2">
          <Text class={captionClass}>正在加载 Pull Request 详情...</Text>
          <AppProgress class="w-full" indeterminate accessibilityLabel="正在加载 PR 详情"/>
        </View>
      </If>

      <If when={!!pullDetailRes.error() && !d() && !pullDetailRes.loading()}>
        <GitNoticeBanner tone="danger" compact={p.compact}
          text={formatAccessError(pullDetailRes.error(),'读取 PR 详情失败')}
          actionLabel="重试" onAction={refreshDetail}/>
      </If>

      <If when={d()}>
        {res=>{
          const pr=()=>res().pull;
          const checks=()=>res().checks;
          const badge=computed(()=>pullStateBadge(pr()));
          const overall=computed(()=>overallCheckMeta(checks().overall));
          return <>
            <View class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`} style={gitCardStyle(p.mobileGlass)}>
              <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
                <View class={`shrink-0 px-1.5 py-0.5 rounded ${badge().bg}`}>
                  <Text class={`${typeClass.micro} font-medium ${badge().text}`}>{badge().label}</Text>
                </View>
                <Text class={captionClass} style={tabular}>{'#'+pr().number}</Text>
                <Text class={captionClass} style={codeFont}>{'@'+pr().author.login}</Text>
                <Text class={captionClass} style={tabular}>{formatIsoTime(pr().updatedAt,timeZone())}</Text>
              </View>
              <Text class={`${typeClass.heading} text-foreground`} style={{userSelect:'text'}}>
                {pr().title}
              </Text>
              <Text class={captionClass} style={codeFont}>
                {`${pr().headRef} -> ${pr().baseRef}`}
              </Text>
              <LabelChips labels={pr().labels}/>
              <View class="flex-row flex-wrap items-center gap-2 pt-1 border-t border-border/50">
                <Text class={captionClass} style={tabular}>{pr().commitsCount+' 次提交'}</Text>
                <Text class={captionClass} style={tabular}>{pr().changedFiles+' 个文件'}</Text>
                <GitStatPair added={pr().additions} removed={pr().deletions} compact={p.compact}/>
                <If when={!!pr().mergeableState}>
                  <View class="px-1.5 py-0.5 rounded bg-muted/80">
                    <Text class={`${typeClass.micro} text-muted-foreground`}>{pr().mergeableState}</Text>
                  </View>
                </If>
              </View>
            </View>

            <If when={checks().total>0 || checks().overall!=='none'}>
              <View testID="github-pull-checks"
                class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`}
                style={gitCardStyle(p.mobileGlass)}>
                <View class="flex-row flex-wrap items-center justify-between gap-2">
                  <View class="flex-row items-center gap-2">
                    <StatusDot tone={overall().tone} activity={checks().overall==='pending'?'running':'static'}/>
                    <Text class={`${typeClass.heading} text-foreground`}>{overall().label}</Text>
                  </View>
                  <Text class={captionClass} style={tabular}>
                    {`通过 ${checks().passed} · 失败 ${checks().failed} · 进行中 ${checks().pending}`}
                  </Text>
                </View>
                <View class="gap-1">
                  <Each of={checks().items} key={(c,idx)=>c.name+':'+idx}>{item=>{
                    const tone=()=>checkTone(item().status,item().conclusion);
                    const stateText=()=>item().conclusion || item().status;
                    return <View class="flex-row items-center justify-between gap-2 rounded-lg px-2 py-1.5 bg-sidebar/40 border border-border/50"
                      style={{minWidth:0}}>
                      <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
                        <StatusDot tone={tone()} activity={tone()==='primary'?'running':'static'}/>
                        <View class="flex-1" style={{minWidth:0}}>
                          <Text class={`${typeClass.caption} font-medium text-foreground`}
                            style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                            {item().name}
                          </Text>
                          <If when={!!item().appName}>
                            <Text class={`${typeClass.micro} text-muted-foreground`}>{item().appName}</Text>
                          </If>
                        </View>
                      </View>
                      <View class="shrink-0 flex-row items-center gap-1">
                        <Text class={captionClass}>{stateText()}</Text>
                        <If when={!!item().htmlUrl}>
                          <IconButton size="sm" compact touch={p.compact} icon="expand" iconSize={12}
                            label={'查看检查详情 '+item().name} hint="在 GitHub 打开检查日志"
                            onPress={()=>void openExternalLink(item().htmlUrl!)}/>
                        </If>
                      </View>
                    </View>;
                  }}</Each>
                </View>
              </View>
            </If>

            <View class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`} style={gitCardStyle(p.mobileGlass)}>
              <Text class={`${typeClass.heading} text-foreground`}>说明</Text>
              <If when={!!pr().body.trim()} else={
                <Text class={captionClass}>无正文说明</Text>
              }>
                <ReportBody body={pr().body} small repo={r} repoRoot={p.root}/>
              </If>
            </View>

            <If when={res().files.length>0}>
              <View testID="github-pull-files"
                class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`}
                style={gitCardStyle(p.mobileGlass)}>
                <View class="flex-row items-center justify-between gap-2">
                  <Text class={`${typeClass.heading} text-foreground`}>变更文件</Text>
                  <Text class={captionClass} style={tabular}>{res().files.length+' 个'}</Text>
                </View>
                <View class="gap-1.5">
                  <Each of={res().files} key={f=>f.filename}>{file=>{
                    const stBadge=computed(()=>pullFileStatusBadge(file().status));
                    const expanded=computed(()=>expandedPatchFiles().has(file().filename));
                    return <View class="rounded-lg border border-border/60 bg-sidebar/35 p-2 gap-1.5" style={{minWidth:0}}>
                      <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                        <View class="flex-1 flex-row items-center gap-1.5" style={{minWidth:0}}>
                          <View class={`shrink-0 px-1.5 py-0.5 rounded ${stBadge().bg}`}>
                            <Text class={`${typeClass.micro} font-medium ${stBadge().text}`}>{stBadge().label}</Text>
                          </View>
                          <Text class={`flex-1 ${typeClass.caption} text-foreground`}
                            style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
                            {file().filename}
                          </Text>
                        </View>
                        <View class="shrink-0 flex-row items-center gap-1">
                          <GitStatPair added={file().additions} removed={file().deletions} compact={p.compact}/>
                          <If when={file().status.toLowerCase()!=='removed'}>
                            <IconButton size="sm" compact touch={p.compact} icon="fileCode" iconSize={13}
                              label={'查看全文 '+file().filename} hint="查看本地工作区全文"
                              onPress={()=>r.openFilePreview(file().filename,undefined,{workspaceOnly:true})}/>
                          </If>
                          <If when={!!file().patch}>
                            <IconButton size="sm" compact touch={p.compact}
                              icon={expanded()?'chevronUp':'chevronDown'} iconSize={13}
                              label={(expanded()?'收起':'展开')+'补丁 '+file().filename}
                              onPress={()=>toggleFilePatch(file().filename)}/>
                          </If>
                        </View>
                      </View>
                      <If when={expanded() && !!file().patch}>
                        <View class="rounded-md bg-card border border-border/60 p-2">
                          <Text class={`${typeClass.micro} text-foreground/90`} style={codeFont}>
                            {file().patch}
                          </Text>
                        </View>
                      </If>
                    </View>;
                  }}</Each>
                </View>
              </View>
            </If>

            <View testID="github-pull-comments"
              class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`}
              style={gitCardStyle(p.mobileGlass)}>
              <View class="flex-row items-center justify-between gap-2">
                <Text class={`${typeClass.heading} text-foreground`}>评审与讨论</Text>
                <Text class={captionClass} style={tabular}>{res().comments.length+' 条'}</Text>
              </View>
              <If when={res().comments.length>0} else={
                <Text class={captionClass}>暂无评审或评论记录</Text>
              }>
                <View class="gap-2">
                  <Each of={res().comments} key={c=>c.kind+':'+c.id}>{comment=>{
                    const revBadge=computed(()=>reviewStateMeta(comment().state));
                    return <View class={`${gitSubCardClass(p.mobileGlass)} gap-1.5`} style={gitSubCardStyle(p.mobileGlass)}>
                      <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
                        <View class="flex-row flex-wrap items-center gap-1.5" style={{minWidth:0}}>
                          <Text class={`${typeClass.caption} font-semibold text-foreground`} style={codeFont}>
                            {'@'+comment().author.login}
                          </Text>
                          <If when={revBadge()}>
                            {rb=><View class={`px-1.5 py-0.5 rounded ${rb().bg}`}>
                              <Text class={`${typeClass.micro} font-medium ${rb().text}`}>{rb().label}</Text>
                            </View>}
                          </If>
                          <If when={comment().kind==='review_comment' && !!comment().path}>
                            <Action size="sm" compact variant="subtle" touch={p.compact}
                              label={comment().path!+(comment().line?':L'+comment().line:'')}
                              onPress={()=>r.openFilePreview(comment().path!,comment().line,{workspaceOnly:true})}/>
                          </If>
                          <Text class={captionClass} style={tabular}>
                            {formatIsoTime(comment().createdAt,timeZone())}
                          </Text>
                        </View>
                        <If when={!!comment().htmlUrl}>
                          <IconButton size="sm" compact touch={p.compact} icon="expand" iconSize={12}
                            label="在 GitHub 查看评论"
                            onPress={()=>void openExternalLink(comment().htmlUrl!)}/>
                        </If>
                      </View>
                      <If when={!!comment().body.trim()}>
                        <ReportBody body={comment().body} small repo={r} repoRoot={p.root}/>
                      </If>
                    </View>;
                  }}</Each>
                </View>
              </If>
            </View>
          </>;
        }}
      </If>
    </AppScroll>;
  }

  function renderIssueDetail(showBack:boolean){
    const d=issueDetail;
    return <AppScroll testID="github-issue-detail" class="flex-1" style={{minWidth:0,minHeight:0}}
      contentStyle={{
        paddingBottom:(p.mobileGlass?(p.bottomInset?.()??0):0)+space.xl,
        gap:space.md
      }}>
      <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
        <View class="flex-row items-center gap-1">
          <If when={showBack}>
            <Action size="sm" compact variant="ghost" touch={p.compact}
              leadingIcon="back" label="返回列表"
              onPress={()=>{hapticSelection();selectedDetail.set(null);}}/>
          </If>
          <IconButton size="sm" compact touch={p.compact} icon="refresh" iconSize={13}
            label="刷新 Issue 详情" busy={issueDetailRes.loading()}
            onPress={refreshDetail}/>
        </View>
        <If when={d()}>
          {res=><View class="flex-row flex-wrap items-center gap-1">
            <Action size="sm" compact variant="tonal" touch={p.compact}
              leadingIcon="quote" label="引用到对话"
              disabled={r.readOnly() || !(res().quoteText || res().issue.quoteText)}
              onPress={()=>quoteTextToChat(r,res().quoteText || res().issue.quoteText || '',p.compact)}/>
            <Action size="sm" compact variant="secondary" touch={p.compact}
              leadingIcon="expand" label="在 GitHub 打开"
              onPress={()=>void openExternalLink(res().issue.htmlUrl)}/>
          </View>}
        </If>
      </View>

      <If when={issueDetailRes.loading() && !d()}>
        <View class="p-4 gap-2">
          <Text class={captionClass}>正在加载 Issue 详情...</Text>
          <AppProgress class="w-full" indeterminate accessibilityLabel="正在加载 Issue 详情"/>
        </View>
      </If>

      <If when={!!issueDetailRes.error() && !d() && !issueDetailRes.loading()}>
        <GitNoticeBanner tone="danger" compact={p.compact}
          text={formatAccessError(issueDetailRes.error(),'读取 Issue 详情失败')}
          actionLabel="重试" onAction={refreshDetail}/>
      </If>

      <If when={d()}>
        {res=>{
          const issue=()=>res().issue;
          const badge=computed(()=>issueStateBadge(issue().state,issue().stateReason));
          return <>
            <View class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`} style={gitCardStyle(p.mobileGlass)}>
              <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
                <View class={`shrink-0 px-1.5 py-0.5 rounded ${badge().bg}`}>
                  <Text class={`${typeClass.micro} font-medium ${badge().text}`}>{badge().label}</Text>
                </View>
                <Text class={captionClass} style={tabular}>{'#'+issue().number}</Text>
                <Text class={captionClass} style={codeFont}>{'@'+issue().author.login}</Text>
                <Text class={captionClass} style={tabular}>{formatIsoTime(issue().updatedAt,timeZone())}</Text>
              </View>
              <Text class={`${typeClass.heading} text-foreground`} style={{userSelect:'text'}}>
                {issue().title}
              </Text>
              <LabelChips labels={issue().labels}/>
              <If when={issue().assignees.length>0}>
                <Text class={captionClass} style={codeFont}>
                  {'指派给：'+issue().assignees.map(a=>'@'+a.login).join(', ')}
                </Text>
              </If>
            </View>

            <View class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`} style={gitCardStyle(p.mobileGlass)}>
              <Text class={`${typeClass.heading} text-foreground`}>正文</Text>
              <If when={!!issue().body.trim()} else={
                <Text class={captionClass}>无正文说明</Text>
              }>
                <ReportBody body={issue().body} small repo={r} repoRoot={p.root}/>
              </If>
            </View>

            <View testID="github-issue-comments"
              class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`}
              style={gitCardStyle(p.mobileGlass)}>
              <View class="flex-row items-center justify-between gap-2">
                <Text class={`${typeClass.heading} text-foreground`}>评论</Text>
                <Text class={captionClass} style={tabular}>{res().comments.length+' 条'}</Text>
              </View>
              <If when={res().comments.length>0} else={
                <Text class={captionClass}>暂无评论</Text>
              }>
                <View class="gap-2">
                  <Each of={res().comments} key={c=>c.id}>{comment=><View
                    class={`${gitSubCardClass(p.mobileGlass)} gap-1.5`} style={gitSubCardStyle(p.mobileGlass)}>
                    <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                      <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
                        <Text class={`${typeClass.caption} font-semibold text-foreground`} style={codeFont}>
                          {'@'+comment().author.login}
                        </Text>
                        <Text class={captionClass} style={tabular}>
                          {formatIsoTime(comment().createdAt,timeZone())}
                        </Text>
                      </View>
                      <If when={!!comment().htmlUrl}>
                        <IconButton size="sm" compact touch={p.compact} icon="expand" iconSize={12}
                          label="在 GitHub 查看评论"
                          onPress={()=>void openExternalLink(comment().htmlUrl!)}/>
                      </If>
                    </View>
                    <If when={!!comment().body.trim()}>
                      <ReportBody body={comment().body} small repo={r} repoRoot={p.root}/>
                    </If>
                  </View>}</Each>
                </View>
              </If>
            </View>
          </>;
        }}
      </If>
    </AppScroll>;
  }

  function renderDetailPane(showBack:boolean){
    const sel=selectedDetail;
    return <If when={sel()} else={
      <View class="flex-1 items-center justify-center p-6 rounded-[10px] border border-border/70 bg-sidebar/35">
        <Text class={captionClass}>选择左侧 Pull Request 或 Issue 查看详情与讨论</Text>
      </View>
    }>
      {item=><If when={item().kind==='pull'} else={renderIssueDetail(showBack)}>
        {renderPullDetail(showBack)}
      </If>}
    </If>;
  }

  return <View testID="git-github-view" class="flex-1 gap-2" style={{minWidth:0,minHeight:0}}>
    <If when={r.disconnected() && !repoInfo()}>
      <GitNoticeBanner tone="muted" compact={p.compact}
        text="连接已中断，恢复连接后可查看 GitHub PR、Issue 与检查状态。"/>
    </If>

    <If when={repoRes.loading() && !repoInfo()}>
      <View class="p-4 gap-2">
        <Text class={captionClass}>正在识别 GitHub 远程仓库...</Text>
        <AppProgress class="w-full" indeterminate accessibilityLabel="正在识别 GitHub 仓库"/>
      </View>
    </If>

    <If when={!!repoRes.error() && !repoInfo() && !repoRes.loading()}>
      <GitNoticeBanner tone="danger" compact={p.compact}
        text={formatAccessError(repoRes.error(),'读取 GitHub 仓库信息失败')}
        actionLabel="重试" onAction={refreshAll}/>
    </If>

    <If when={repoInfo()}>
      {info=><If when={info().connected} else={
        <AppScroll class="flex-1" contentStyle={{paddingBottom:(p.mobileGlass?(p.bottomInset?.()??0):0)+space.xl,gap:space.md}}>
          <View testID="github-no-remote-empty"
            class={`${gitCardClass(p.mobileGlass,p.compact)} gap-3`}
            style={gitCardStyle(p.mobileGlass)}>
            <View class="flex-row items-center gap-2">
              <Glyph name="remote" size={16} tone="muted"/>
              <Text class={`${typeClass.heading} text-foreground`}>未检测到 GitHub 远程仓库</Text>
            </View>
            <Text class={captionClass}>
              当前仓库未配置 github.com 远端地址。配置 GitHub remote 后，可在此只读查看 Pull Requests、Issues 与 CI 检查状态，并一键引用到对话。
            </Text>
            <View class="flex-row flex-wrap items-center gap-2">
              <Action size="sm" variant="secondary" touch={p.compact}
                leadingIcon="refresh" label="重新检测"
                onPress={refreshAll}/>
              <If when={!!p.onOpenSettings}>
                <Action size="sm" variant="ghost" touch={p.compact}
                  leadingIcon="settings" label="GitHub 凭据设置"
                  onPress={()=>p.onOpenSettings?.()}/>
              </If>
            </View>
            {renderAuthBar()}
          </View>
        </AppScroll>
      }>
        <>
          {renderHeaderCard(info)}

          <View class="flex-1" style={{minWidth:0,minHeight:0}}>
            <If when={p.wideSplit()} else={
              <If when={!!selectedDetail()} else={renderListPane()}>
                {renderDetailPane(true)}
              </If>
            }>
              <View class="flex-1 flex-row gap-3" style={{minWidth:0,minHeight:0}}>
                <View style={{width:310,flexShrink:0,minHeight:0}}>
                  {renderListPane()}
                </View>
                <View class="flex-1" style={{minWidth:0,minHeight:0}}>
                  {renderDetailPane(false)}
                </View>
              </View>
            </If>
          </View>
        </>
      </If>}
    </If>
  </View>;
}
