import {batch,cleanup,Clipboard,computed,effect,linkedSignal,localeSettings,platform,resource,signal,Text,untracked,View} from 'nsh';
import {Button} from 'nsh/base';
import type {GitCommitDiffResponse,GitCommitItem,GitDiffFileStat} from '../../../shared/git';
import {formatAccessError} from '../../../shared/request';
import {
  Action,AppScroll,EmptyState,Glyph,IconButton,SkeletonBlock,Spinner,
  captionClass,codeFont,createDelayedReveal,focusRingClass,hapticImpact,hapticSelection,
  layoutSpace,mobileTouchSize,pressScale,pressTransition,pushToast,space,tabular,typeClass
} from '../../../shared/ui';
import type {RepoStore} from '../../store/repoStore';
import {splitPathParts} from '../inspectorShared';
import {
  GitDiffViewer,GitNoticeBanner,GitStatPair,formatIsoTime,
  gitCardClass,gitCardStyle,gitListCardClass,gitListCardStyle,gitSubCardClass,gitSubCardStyle
} from './gitShared';

const LOG_PAGE_SIZE=30;

export function GitHistoryView(p:{
  repo:RepoStore;
  root:string;
  refreshSeq:()=>number;
  wideSplit:()=>boolean;
  compact?:boolean;
  mobileGlass?:boolean;
  bottomInset?:()=>number;
}){
  const r=p.repo;
  const timeZone=computed(()=>localeSettings().timeZone);
  const localSeq=signal(0);
  const commits=signal<GitCommitItem[]>([]);
  const loadedRoot=signal('');
  const hasMore=signal(false);
  const loadingInitial=signal(false);
  const loadingMore=signal(false);
  const logError=signal('');

  const selectedSha=linkedSignal(()=>{void p.root;return '';});
  const selectedFile=linkedSignal(()=>{void p.root;void selectedSha();return '';});
  const filesExpanded=linkedSignal(()=>{void p.root;void selectedSha();return true;});
  const diffTick=signal(0);

  let loadGen=0;
  let activeAbort:AbortController|null=null;
  let disposed=false;
  cleanup(()=>{
    disposed=true;
    activeAbort?.abort();
  });

  async function fetchLogPage(root:string,skip:number,append:boolean){
    if(!root || r.disconnected())return;
    activeAbort?.abort();
    const abort=new AbortController();
    activeAbort=abort;
    const gen=++loadGen;
    const sameRepo=untracked(loadedRoot)===root;
    batch(()=>{
      if(append)loadingMore.set(true);
      else{
        loadingInitial.set(true);
        // Only clear existing list when switching repositories; same-repo refresh preserves scroll and rows.
        if(!sameRepo){
          commits.set([]);
          hasMore.set(false);
        }
      }
      logError.set('');
    });
    try{
      const res=await r.git.log({root,limit:LOG_PAGE_SIZE,skip},{signal:abort.signal});
      if(disposed || gen!==loadGen || abort.signal.aborted)return;
      batch(()=>{
        loadedRoot.set(root);
        if(append){
          const prev=untracked(commits);
          const seen=new Set(prev.map(c=>c.sha));
          const merged=[...prev];
          for(const item of res.commits){
            if(!seen.has(item.sha)){
              seen.add(item.sha);
              merged.push(item);
            }
          }
          commits.set(merged);
        }else{
          commits.set(res.commits);
        }
        hasMore.set(!!res.hasMore);
      });
    }catch(e){
      if(disposed || gen!==loadGen || abort.signal.aborted)return;
      logError.set(formatAccessError(e,'读取提交历史失败'));
    }finally{
      if(!disposed && gen===loadGen){
        batch(()=>{
          loadingInitial.set(false);
          loadingMore.set(false);
        });
      }
    }
  }

  effect(()=>{
    const root=p.root;
    void p.refreshSeq();
    void localSeq();
    const offline=r.disconnected();
    if(!root || offline){
      activeAbort?.abort();
      activeAbort=null;
      loadGen++;
      batch(()=>{
        if(untracked(loadedRoot)!==root){
          commits.set([]);
          hasMore.set(false);
          loadedRoot.set('');
        }
        loadingInitial.set(false);
        loadingMore.set(false);
      });
      return;
    }
    void fetchLogPage(root,0,false);
  });

  const commitTargetKey=computed(()=>{
    const sha=selectedSha();
    return sha && p.root?`${p.root}\0${sha}`:'';
  });

  const commitDiffKey=computed(()=>{
    const sha=selectedSha();
    if(!sha || !p.root || r.disconnected())return false as const;
    return {
      key:`${p.root}\0${sha}\0${diffTick()}`,
      targetKey:`${p.root}\0${sha}`,
      root:p.root,
      sha
    };
  });

  const commitDiffRes=resource(
    commitDiffKey,
    async(req,{signal:abort}):Promise<{key:string;targetKey:string;data:GitCommitDiffResponse}>=>{
      const data=await r.git.commitDiff({root:req.root,sha:req.sha},{signal:abort});
      return {key:req.key,targetKey:req.targetKey,data};
    }
  );

  const retainedCommitDetail=linkedSignal<GitCommitDiffResponse|undefined>(()=>{
    void commitTargetKey();
    return undefined;
  });

  let lastAppliedCommitDiffRes:{key:string;targetKey:string;data:GitCommitDiffResponse}|undefined;
  effect(()=>{
    const req=commitDiffKey();
    const res=commitDiffRes();
    if(!req || !res || res===lastAppliedCommitDiffRes || res.key!==req.key || res.targetKey!==commitTargetKey())return;
    lastAppliedCommitDiffRes=res;
    retainedCommitDetail.set(res.data);
  });

  const commitDetail=computed<GitCommitDiffResponse|undefined>(()=>retainedCommitDetail());

  const fileTargetKey=computed(()=>{
    const sha=selectedSha();
    const file=selectedFile();
    return sha && file && p.root?`${p.root}\0${sha}\0${file}`:'';
  });

  const fileDiffKey=computed(()=>{
    const sha=selectedSha();
    const file=selectedFile();
    if(!sha || !file || !p.root || r.disconnected())return false as const;
    return {
      key:`${p.root}\0${sha}\0${file}\0${diffTick()}`,
      targetKey:`${p.root}\0${sha}\0${file}`,
      root:p.root,
      sha,
      file
    };
  });

  const fileDiffRes=resource(
    fileDiffKey,
    async(req,{signal:abort}):Promise<{key:string;targetKey:string;data:GitCommitDiffResponse}>=>{
      const data=await r.git.commitDiff({root:req.root,sha:req.sha,file:req.file},{signal:abort});
      return {key:req.key,targetKey:req.targetKey,data};
    }
  );

  const retainedFileDiff=linkedSignal<GitCommitDiffResponse|undefined>(()=>{
    void fileTargetKey();
    return undefined;
  });

  let lastAppliedFileDiffRes:{key:string;targetKey:string;data:GitCommitDiffResponse}|undefined;
  effect(()=>{
    const req=fileDiffKey();
    const res=fileDiffRes();
    if(!req || !res || res===lastAppliedFileDiffRes || res.key!==req.key || res.targetKey!==fileTargetKey())return;
    lastAppliedFileDiffRes=res;
    retainedFileDiff.set(res.data);
  });

  const activeFileDiff=computed<GitCommitDiffResponse|undefined>(()=>retainedFileDiff());

  const hasLoadedCommits=computed(()=>!!p.root && loadedRoot()===p.root);
  const showInitialSkeleton=createDelayedReveal(()=>
    !r.disconnected() && !!p.root && (loadingInitial() || !hasLoadedCommits()) && !logError() && commits().length===0
  );
  const showFileRefreshHint=createDelayedReveal(()=>
    fileDiffRes.loading() && !!selectedFile() && !!activeFileDiff()
  );

  const selectedCommitSummary=computed(()=>commits().find(c=>c.sha===selectedSha()));
  const visiblePatch=computed(()=>selectedFile()?(activeFileDiff()?.diff??''):(commitDetail()?.diff??''));
  const visibleTruncated=computed(()=>selectedFile()?!!activeFileDiff()?.truncated:!!commitDetail()?.truncated);
  const diffLoading=computed(()=>selectedFile()?(fileDiffRes.loading() && !activeFileDiff()):(commitDiffRes.loading() && !commitDetail()));
  const diffError=computed(()=>{
    const err=selectedFile()
      ? (fileDiffRes.loading()?null:fileDiffRes.error())
      : (commitDiffRes.loading()?null:commitDiffRes.error());
    return err?formatAccessError(err,'读取提交差异失败'):'';
  });

  async function copySha(sha:string){
    if(!sha)return;
    hapticImpact('light');
    try{
      await Clipboard.writeText(sha);
      pushToast('已复制提交哈希：'+sha.slice(0,10),'default');
    }catch{
      pushToast('复制哈希失败','warning');
    }
  }

  function renderCommitRow(itemAcc:()=>GitCommitItem){
    const item=itemAcc;
    const active=computed(()=>selectedSha()===item().sha);
    const timeText=computed(()=>formatIsoTime(item().authoredAt,timeZone()));
    const touchMinH=()=>p.compact || !platform.desktop?(mobileTouchSize()??44):undefined;

    return <Button testID={'git-commit-row-'+item().shortSha}
      accessibilityLabel={`查看提交 ${item().shortSha} ${item().subject}`}
      selected={active()}
      onPress={()=>{hapticSelection();selectedSha.set(item().sha);}}
      class={`w-full ${gitListCardClass(p.mobileGlass,active(),true)} ${layoutSpace.tightGap} `+focusRingClass}
      activeStyle={pressScale()}
      style={{minWidth:0,minHeight:touchMinH(),alignItems:'stretch',...gitListCardStyle(p.mobileGlass,active()),...pressTransition()}}>
      <Text class={`${typeClass.label} text-foreground`}
        style={{fontWeight:active()?600:500,minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
        {item().subject || '(无提交说明)'}
      </Text>

      <If when={item().refs.length>0}>
        <View class={`flex-row flex-wrap items-center ${layoutSpace.tightGap}`} style={{minWidth:0}}>
          <Each of={item().refs} key={ref=>ref}>{ref=>{
            const isHead=()=>ref().includes('HEAD');
            return <View class={'px-1.5 py-0.5 rounded '+(isHead()?'bg-action-soft':'bg-muted/80')}>
              <Text class={`${typeClass.micro} font-medium `+(isHead()?'text-action-soft-foreground':'text-muted-foreground')}
                style={{...codeFont,numberOfLines:1}}>
                {ref()}
              </Text>
            </View>;
          }}</Each>
        </View>
      </If>

      <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
        <Text class={`${typeClass.caption} text-link font-medium`} style={codeFont}>
          {item().shortSha}
        </Text>
        <Text class={captionClass} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
          {item().authorName}
        </Text>
        <If when={!!timeText()}>
          <Text class={captionClass} style={tabular}>{timeText()}</Text>
        </If>
      </View>
    </Button>;
  }

  function renderHistorySkeleton(){
    return <View testID="git-history-loading" class={layoutSpace.inlineGap} style={{minWidth:0}}>
      <Each of={['82%','68%','90%','74%','60%'] as const} key={w=>w}>{w=><View
        class={`${gitListCardClass(p.mobileGlass)} ${layoutSpace.inlineGap}`}
        style={{minWidth:0,...gitListCardStyle(p.mobileGlass)}}>
        <SkeletonBlock width={w()} height={16}/>
        <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
          <SkeletonBlock width={54} height={13}/>
          <SkeletonBlock width={72} height={13}/>
          <SkeletonBlock width={64} height={13}/>
        </View>
      </View>}</Each>
    </View>;
  }

  function renderListPane(){
    return <AppScroll testID="git-history-list" class="flex-1" style={{minWidth:0,minHeight:0}}
      contentStyle={{
        paddingBottom:(p.mobileGlass?(p.bottomInset?.()??0):0)+space.xl,
        gap:space.sm
      }}>
      <If when={showInitialSkeleton()}>
        {renderHistorySkeleton()}
      </If>

      <If when={!!logError() && !loadingInitial()}>
        <GitNoticeBanner tone="danger" compact={p.compact} text={logError()}
          actionLabel="重试" onAction={()=>localSeq.update(n=>n+1)}/>
      </If>

      <If when={r.disconnected() && commits().length===0}>
        <GitNoticeBanner tone="muted" compact={p.compact}
          text="当前离线，重连后可查看提交历史。"/>
      </If>

      <If when={!r.disconnected() && hasLoadedCommits() && !loadingInitial() && !logError() && commits().length===0}>
        <View class={gitCardClass(p.mobileGlass,p.compact)} style={gitCardStyle(p.mobileGlass,'muted')}>
          <EmptyState testID="git-history-empty" compact
            icon="branch"
            title="暂无提交历史"
            description="当前分支尚无提交记录，提交改动后会显示在这里。"
            actionLabel="刷新"
            actionVariant="secondary"
            actionBusy={loadingInitial()}
            onAction={()=>localSeq.update(n=>n+1)}/>
        </View>
      </If>

      <If when={commits().length>0}>
        <View class={layoutSpace.inlineGap} style={{minWidth:0}}>
          <Each of={commits()} key={c=>c.sha}>
            {item=>renderCommitRow(item)}
          </Each>
        </View>
      </If>

      <If when={hasMore()}>
        <View class="pt-2 items-center">
          <Action size="sm" variant="secondary" touch={p.compact}
            label="加载更多提交"
            busy={loadingMore()} busyLabel="加载中"
            disabled={loadingMore() || loadingInitial()}
            onPress={()=>void fetchLogPage(p.root,commits().length,true)}/>
        </View>
      </If>
    </AppScroll>;
  }

  function renderFileChip(fileAcc:()=>GitDiffFileStat){
    const f=fileAcc;
    const parts=computed(()=>splitPathParts(f().path));
    const active=computed(()=>selectedFile()===f().path);
    const touchMinH=()=>p.compact || !platform.desktop?(mobileTouchSize()??44):30;
    return <View class={`flex-row items-center ${layoutSpace.tightGap} rounded-lg px-2 py-1`}
      classList={{'bg-accent':active(),'hover:bg-muted/70':!active()}}
      style={{minWidth:0,minHeight:touchMinH()}}>
      <Button accessibilityLabel={'查看文件差异 '+f().path}
        selected={active()}
        onPress={()=>{hapticSelection();selectedFile.set(active()?'':f().path);}}
        class={`flex-1 flex-row items-center justify-between ${layoutSpace.inlineGap} `+focusRingClass}
        activeStyle={pressScale()}
        style={{minWidth:0,minHeight:touchMinH()-4,...pressTransition()}}>
        <View class="flex-1 gap-0.5" style={{minWidth:0}}>
          <Text class={`${typeClass.caption} text-foreground`}
            style={{...codeFont,fontWeight:active()?600:400,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
            {parts().name}
          </Text>
          <If when={!!parts().dir}>
            <Text class={`${typeClass.micro} text-muted-foreground`}
              style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
              {parts().dir}
            </Text>
          </If>
        </View>
        <GitStatPair added={f().added} removed={f().removed} binary={f().binary} compact={p.compact}/>
      </Button>
      <IconButton size="sm" compact touch={p.compact} icon="fileCode" iconSize={13}
        label={'查看全文 '+f().path} hint="查看当前文件全文"
        onPress={()=>r.openFilePreview(f().path,undefined,{workspaceOnly:true})}/>
    </View>;
  }

  function renderDetailPane(showBack:boolean){
    const detail=commitDetail;
    const summary=selectedCommitSummary;
    const displaySubject=()=>detail()?.subject || summary()?.subject || '';
    const displayShortSha=()=>detail()?.shortSha || summary()?.shortSha || selectedSha().slice(0,7);
    const displayAuthor=()=>detail()?.authorName || summary()?.authorName || '';
    const displayTime=()=>formatIsoTime(detail()?.authoredAt || summary()?.authoredAt,timeZone());
    const displayBody=()=>detail()?.body?.trim() || summary()?.body?.trim() || '';
    const files=()=>detail()?.files??[];

    return <View testID="git-history-detail" class={`flex-1 ${layoutSpace.inlineGap}`} style={{minWidth:0,minHeight:0}}>
      <If when={!!selectedSha()} else={
        <View class={`flex-1 items-center justify-center ${gitCardClass(p.mobileGlass,p.compact)}`}
          style={gitCardStyle(p.mobileGlass,'muted')}>
          <EmptyState compact icon="fileDiff"
            title="未选择提交"
            description="从左侧选择提交查看改动文件与代码差异。"/>
        </View>
      }>
        <View class={`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.inlineGap}`} style={{flexShrink:0,...gitCardStyle(p.mobileGlass)}}>
          <View class={`flex-row items-start justify-between ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
            <View class={`flex-1 flex-row items-start ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
              <If when={showBack}>
                <IconButton size="sm" compact touch={p.compact} icon="back" label="返回提交历史"
                  onPress={()=>{hapticSelection();selectedSha.set('');}}/>
              </If>
              <Text class={`flex-1 ${typeClass.heading} text-foreground`} style={{minWidth:0,userSelect:'text'}}>
                {displaySubject() || '(无提交说明)'}
              </Text>
            </View>
            <Action size="sm" compact variant="ghost" touch={p.compact}
              leadingIcon="copy" label={displayShortSha()}
              hint="复制完整提交哈希"
              onPress={()=>void copySha(selectedSha())}/>
          </View>

          <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
            <Text class={captionClass}>{displayAuthor()}</Text>
            <If when={!!displayTime()}>
              <Text class={captionClass} style={tabular}>{displayTime()}</Text>
            </If>
            <If when={detail()}>
              {d=><View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
                <Text class={captionClass} style={tabular}>{d().files.length+' 个文件'}</Text>
                <GitStatPair added={d().totalAdded} removed={d().totalRemoved} compact={p.compact}/>
              </View>}
            </If>
          </View>

          <If when={!!displayBody()}>
            <View class={gitSubCardClass(p.mobileGlass)} style={gitSubCardStyle(p.mobileGlass)}>
              <Text class={`${typeClass.caption} text-foreground/90`} style={{userSelect:'text'}}>
                {displayBody()}
              </Text>
            </View>
          </If>

          <If when={files().length>0}>
            <View class={`${layoutSpace.tightGap} pt-1 border-t border-border/60`} style={{minWidth:0}}>
              <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
                <Button accessibilityLabel={(filesExpanded()?'收起':'展开')+'变更文件列表'}
                  expanded={filesExpanded()}
                  onPress={()=>{hapticSelection();filesExpanded.set(!filesExpanded());}}
                  class={`flex-row items-center ${layoutSpace.tightGap} rounded px-1 py-0.5 hover:bg-muted/60 `+focusRingClass}>
                  <Glyph name={filesExpanded()?'chevronDown':'chevronRight'} size={12} tone="muted"/>
                  <Text class={`${typeClass.caption} font-medium text-foreground`} style={tabular}>
                    {'变更文件 ('+files().length+')'}
                  </Text>
                </Button>
                <If when={!!selectedFile()}>
                  <Action size="sm" compact variant="ghost" touch={p.compact}
                    leadingIcon="files" label="查看全部文件"
                    onPress={()=>selectedFile.set('')}/>
                </If>
              </View>
              <If when={filesExpanded()}>
                <AppScroll style={{maxHeight:p.compact?150:180}}>
                  <View class={layoutSpace.tightGap} style={{minWidth:0}}>
                    <Each of={files()} key={f=>f.path}>
                      {f=>renderFileChip(f)}
                    </Each>
                  </View>
                </AppScroll>
              </If>
            </View>
          </If>
        </View>

        <If when={showFileRefreshHint()}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap} px-1`} style={{flexShrink:0}}>
            <Spinner size={12} tone="muted"/>
            <Text class={captionClass}>{'正在刷新 '+selectedFile()}</Text>
          </View>
        </If>

        <GitDiffViewer
          repo={r}
          patch={visiblePatch()}
          path={selectedFile() || undefined}
          loading={diffLoading()}
          error={diffError()}
          truncated={visibleTruncated()}
          emptyText="该提交暂无文本差异"
          compact={p.compact}
          mobileGlass={p.mobileGlass}
          bottomInset={p.bottomInset}
          onRetry={()=>diffTick.update(n=>n+1)}
          onOpenFullFile={path=>r.openFilePreview(path,undefined,{workspaceOnly:true})}/>
      </If>
    </View>;
  }

  return <View testID="git-history-view" class="flex-1" style={{minWidth:0,minHeight:0}}>
    <If when={p.wideSplit()} else={
      <If when={!!selectedSha()} else={renderListPane()}>
        {renderDetailPane(true)}
      </If>
    }>
      <View class={`flex-1 flex-row ${layoutSpace.cardGap}`} style={{minWidth:0,minHeight:0}}>
        <View style={{width:290,flexShrink:0,minHeight:0}}>
          {renderListPane()}
        </View>
        <View class="flex-1" style={{minWidth:0,minHeight:0}}>
          {renderDetailPane(false)}
        </View>
      </View>
    </If>
  </View>;
}
