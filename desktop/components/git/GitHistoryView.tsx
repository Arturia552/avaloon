import {Clipboard,computed,linkedSignal,localeSettings,platform,reduceMotion,resource,signal,Text,View} from 'nsh';
import {Button} from 'nsh/base';
import type {GitCommitDiffResponse,GitCommitItem,GitDiffFileStat} from '../../../shared/git';
import {formatAccessError} from '../../../shared/request';
import {
  Action,AppScroll,Collapsible,EmptyState,IconButton,ResizablePanel,SkeletonBlock,Spinner,SplitGroup,
  captionClass,codeFont,createDelayedReveal,focusRingClass,hapticImpact,hapticSelection,
  headingClass,layoutSpace,mobileControlMetrics,pressTransition,pushToast,space,spring,tabular,textScale,typeClass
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
  const isTouch=()=>r.mobile || !platform.desktop;
  const listWidth=signal(288);
  const timeZone=computed(()=>localeSettings().timeZone);
  const localSeq=signal(0);
  const logRequest=linkedSignal(()=>{
    void p.refreshSeq();
    void localSeq();
    if(!p.root || r.disconnected())return null;
    return {root:p.root,previous:[] as GitCommitItem[]};
  });
  const logRes=resource(logRequest,async({root,previous},{signal})=>{
    const page=await r.git.log({root,limit:LOG_PAGE_SIZE,skip:previous.length},{signal});
    const commits=[...previous];
    const seen=new Set(previous.map(c=>c.sha));
    for(const item of page.commits){
      if(seen.has(item.sha))continue;
      seen.add(item.sha);
      commits.push(item);
    }
    return {root,commits,hasMore:page.hasMore};
  });
  const log=computed(()=>{
    const result=logRes();
    return result?.root===p.root?result:undefined;
  });
  const commits=()=>log()?.commits??[];
  const hasMore=()=>!!log()?.hasMore;
  const loadingMore=()=>logRes.loading() && !!logRequest()?.previous.length;
  const loadingInitial=()=>logRes.loading() && !loadingMore();
  const logError=computed(()=>{
    const err=logRes.error();
    return logRequest() && !logRes.loading() && err?formatAccessError(err,'读取提交历史失败'):'';
  });

  const selectedSha=linkedSignal(()=>{void p.root;return '';});
  const selectedFile=linkedSignal(()=>{void p.root;void selectedSha();return '';});
  const filesExpanded=linkedSignal(()=>{void p.root;void selectedSha();return !r.mobile;});
  const diffTick=signal(0);

  const commitTargetKey=computed(()=>{
    const sha=selectedSha();
    return sha && p.root?`${p.root}\0${sha}`:'';
  });

  const commitDiffKey=computed(()=>{
    const sha=selectedSha();
    if(!sha || !p.root || r.disconnected())return false as const;
    return {
      refresh:diffTick(),
      targetKey:commitTargetKey(),
      root:p.root,
      sha
    };
  });

  const commitDiffRes=resource(
    commitDiffKey,
    async(req,{signal:abort}):Promise<{targetKey:string;data:GitCommitDiffResponse}>=>{
      const data=await r.git.commitDiff({root:req.root,sha:req.sha},{signal:abort});
      return {targetKey:req.targetKey,data};
    }
  );

  const commitDetail=computed(()=>{
    const result=commitDiffRes();
    return result && result.targetKey===commitTargetKey()?result.data:undefined;
  });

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
      refresh:diffTick(),
      targetKey:fileTargetKey(),
      root:p.root,
      sha,
      file
    };
  });

  const fileDiffRes=resource(
    fileDiffKey,
    async(req,{signal:abort}):Promise<{targetKey:string;data:GitCommitDiffResponse}>=>{
      const data=await r.git.commitDiff({root:req.root,sha:req.sha,file:req.file},{signal:abort});
      return {targetKey:req.targetKey,data};
    }
  );

  const activeFileDiff=computed(()=>{
    const result=fileDiffRes();
    return result && result.targetKey===fileTargetKey()?result.data:undefined;
  });

  const hasLoadedCommits=computed(()=>!!log());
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

  const historyClass=()=>r.mobile?'px-4':layoutSpace.inlineGap;
  const historyStyle=()=>r.mobile?gitCardStyle(p.mobileGlass):undefined;

  function renderCommitRow(itemAcc:()=>GitCommitItem,index:()=>number){
    const item=itemAcc;
    const active=computed(()=>selectedSha()===item().sha);
    const timeText=computed(()=>formatIsoTime(item().authoredAt,timeZone()));
    const touchMinH=()=>isTouch()?mobileControlMetrics.md.minHeight:undefined;

    return <Button testID={'git-commit-row-'+item().shortSha}
      accessibilityLabel={`查看提交 ${item().shortSha} ${item().subject}`}
      selected={active()}
      onPress={()=>{hapticSelection();selectedSha.set(item().sha);}}
      class={`w-full ${r.mobile?'py-3':gitListCardClass(p.mobileGlass,active(),true)} ${layoutSpace.tightGap} `+focusRingClass}
      classList={{'border-t border-border/60':r.mobile && index()>0}}
      activeStyle={{opacity:0.78}}
      style={{minWidth:0,minHeight:touchMinH(),alignItems:'stretch',...(r.mobile?undefined:gitListCardStyle(p.mobileGlass,active())),...pressTransition()}}>
      <Text class={`${typeClass.label} text-foreground`}
        style={{fontWeight:active()?600:500,minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
        {item().subject || '(无提交说明)'}
      </Text>

      <If when={item().refs.length>0}>
        <View class={`flex-row flex-wrap items-center ${layoutSpace.tightGap}`} style={{minWidth:0}}>
          <Each of={item().refs} key={ref=>ref}>{ref=>{
            const isHead=()=>ref().includes('HEAD');
            return <View class={'px-2 py-1 rounded-md '+(isHead()?'bg-action-soft':'bg-muted/80')}>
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
    return <View testID="git-history-loading" class={historyClass()} style={{minWidth:0,...historyStyle()}}>
      <Each of={['82%','68%','90%','74%','60%'] as const} key={w=>w}>{w=><View
        class={`${r.mobile?'py-3':gitListCardClass(p.mobileGlass)} ${layoutSpace.inlineGap}`}
        style={{minWidth:0,...(r.mobile?undefined:gitListCardStyle(p.mobileGlass))}}>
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
    return <AppScroll testID="git-history-list" class="flex-1"
      style={{minWidth:0,minHeight:0,display:r.mobile && !p.wideSplit() && selectedSha()?'none':undefined}}
      contentStyle={{
        paddingBottom:(p.mobileGlass?(p.bottomInset?.()??0):0)+space.xl,
        gap:space.sm
      }}>
      <If when={showInitialSkeleton()}>
        {renderHistorySkeleton()}
      </If>

      <If when={!!logError() && !loadingInitial()}>
        <GitNoticeBanner tone="danger" compact={p.compact} mobileGlass={p.mobileGlass} text={logError()}
          actionLabel="重试" onAction={()=>localSeq.update(n=>n+1)}/>
      </If>

      <If when={r.disconnected() && commits().length===0}>
        <GitNoticeBanner tone="muted" compact={p.compact} mobileGlass={p.mobileGlass}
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
        <View class={historyClass()} style={{minWidth:0,...historyStyle()}}>
          <Each of={commits()} key={c=>c.sha}>
            {(item,index)=>renderCommitRow(item,index)}
          </Each>
        </View>
      </If>

      <If when={hasMore()}>
        <View class="pt-2 items-center">
          <Action size={isTouch()?'md':'sm'} variant="secondary" touch={isTouch()}
            label="加载更多提交"
            busy={loadingMore()} busyLabel="加载中"
            disabled={loadingMore() || loadingInitial()}
            onPress={()=>logRequest.set({root:p.root,previous:commits()})}/>
        </View>
      </If>
    </AppScroll>;
  }

  function renderFileChip(fileAcc:()=>GitDiffFileStat){
    const f=fileAcc;
    const parts=computed(()=>splitPathParts(f().path));
    const active=computed(()=>selectedFile()===f().path);
    const touchMinH=()=>isTouch()?mobileControlMetrics.md.minHeight:30;
    return <View class={`flex-row items-center ${layoutSpace.tightGap} rounded-lg px-2 py-1 hover:bg-muted/70`}
      style={{minWidth:0,minHeight:touchMinH()}}>
      <Button accessibilityLabel={'查看文件差异 '+f().path}
        selected={active()}
        onPress={()=>{hapticSelection();selectedFile.set(active()?'':f().path);}}
        class={`flex-1 flex-row items-center justify-between ${layoutSpace.inlineGap} `+focusRingClass}
        activeStyle={{opacity:0.78}}
        style={{minWidth:0,minHeight:isTouch()?touchMinH():touchMinH()-4,...pressTransition()}}>
        <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0}}>
          <Text class={typeClass.caption+' '+(active()?'text-action-soft-foreground':'text-foreground')}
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
      <IconButton size="sm" compact={!isTouch()} touch={isTouch()} icon="fileCode" iconSize={13}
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
    const copyCommit=()=><Action size="sm" compact={!isTouch()} variant="ghost" touch={isTouch()}
      mono tabular leadingIcon="copy" label={displayShortSha()}
      accessibilityLabel={`复制提交哈希 ${displayShortSha()}`} hint="复制完整提交哈希"
      onPress={()=>void copySha(selectedSha())}/>;


    return <View testID="git-history-detail" class={`flex-1 ${layoutSpace.inlineGap}`} style={{minWidth:0,minHeight:0}}>
      <If when={!!selectedSha()} else={
        <View class={`flex-1 items-center justify-center ${gitCardClass(p.mobileGlass,p.compact)}`}
          style={gitCardStyle(p.mobileGlass,'muted')}>
          <EmptyState compact icon="fileDiff"
            title="未选择提交"
            description="从左侧选择提交查看改动文件与代码差异。"/>
        </View>
      }>
        <View class={r.mobile?'px-4 py-2 gap-1':`${gitCardClass(p.mobileGlass,p.compact)} ${layoutSpace.inlineGap}`} style={{flexShrink:0,...gitCardStyle(p.mobileGlass)}}>
          <View class={`flex-row items-start justify-between ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
            <View class={`flex-1 flex-row items-start ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
              <If when={showBack}>
                <IconButton size="sm" compact={!isTouch()} touch={isTouch()} icon="back" label="返回提交历史"
                  onPress={()=>{hapticSelection();selectedSha.set('');}}/>
              </If>
              <Text role="header" accessibilityLevel={3} class={`flex-1 ${headingClass}`} style={{minWidth:0,userSelect:'text'}}>
                {displaySubject() || '(无提交说明)'}
              </Text>
            </View>
            <If when={!r.mobile}>{copyCommit()}</If>
          </View>

          <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
            <If when={r.mobile}>{copyCommit()}</If>
            <Text class={captionClass} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {displayAuthor()}
            </Text>
            <If when={!!displayTime()}>
              <Text class={captionClass} style={tabular}>{displayTime()}</Text>
            </If>
            <If when={detail()}>
              {d=><View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
                <If when={!r.mobile}><Text class={captionClass} style={tabular}>{d().files.length+' 个文件'}</Text></If>
                <GitStatPair added={d().totalAdded} removed={d().totalRemoved} compact={p.compact}/>
              </View>}
            </If>
          </View>

          <If when={!!displayBody()}>
            <View class={gitSubCardClass(p.mobileGlass)} style={gitSubCardStyle(p.mobileGlass)}>
              <AppScroll style={{maxHeight:Math.round((isTouch()?96:120)*textScale())}}>
                <Text class={`${typeClass.caption} text-foreground/90`} style={{userSelect:'text'}}>
                  {displayBody()}
                </Text>
              </AppScroll>
            </View>
          </If>

          <If when={files().length>0}>
            <View class="pt-1 border-t border-border/60" style={{minWidth:0}}>
              <Collapsible open={filesExpanded()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                <View class="pt-1" style={{minWidth:0}}>
                  <AppScroll style={{maxHeight:Math.round((p.compact?152:180)*textScale())}}>
                    <View class={layoutSpace.tightGap} style={{minWidth:0}}>
                      <Each of={files()} key={f=>f.path}>
                        {f=>renderFileChip(f)}
                      </Each>
                    </View>
                  </AppScroll>
                </View>
              }>
                <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
                  <Action size="sm" compact={!isTouch()} variant="ghost" touch={isTouch()}
                    tabular
                    leadingIcon={filesExpanded()?'chevronDown':'chevronRight'}
                    label={'变更文件 ('+files().length+')'}
                    accessibilityLabel={(filesExpanded()?'收起':'展开')+'变更文件列表'}
                    expanded={filesExpanded()}
                    onPress={()=>{hapticSelection();filesExpanded.set(!filesExpanded());}}/>
                  <If when={!!selectedFile()}>
                    <Action size="sm" compact={!isTouch()} variant="ghost" touch={isTouch()}
                      leadingIcon="files" label="查看全部文件"
                      onPress={()=>selectedFile.set('')}/>
                  </If>
                </View>
              </Collapsible>
            </View>
          </If>
        </View>

        <If when={showFileRefreshHint()}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap} px-1`} style={{flexShrink:0,minWidth:0}}>
            <Spinner size={12} tone="muted"/>
            <Text accessibilityLiveRegion="polite" class={`flex-1 ${captionClass}`}
              style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {'正在刷新 '+selectedFile()}
            </Text>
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
      <>
        <If when={r.mobile || !selectedSha()}>{renderListPane()}</If>
        <If when={!!selectedSha()}>{renderDetailPane(true)}</If>
      </>
    }>
      <SplitGroup axis="horizontal" class="flex-1" subtleHandle
        handleAccessibilityLabel="调整提交列表宽度" onReset={()=>listWidth.set(288)}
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
