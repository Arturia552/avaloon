import {batch,cleanup,Clipboard,computed,effect,linkedSignal,localeSettings,platform,resource,signal,Text,untracked,View} from 'nsh';
import {Button} from 'nsh/base';
import type {GitCommitDiffResponse,GitCommitItem,GitDiffFileStat} from '../../../shared/git';
import {formatAccessError} from '../../../shared/request';
import {
  Action,AppProgress,AppScroll,Glyph,IconButton,Spinner,
  captionClass,codeFont,focusRingClass,hapticImpact,hapticSelection,
  mobileTouchSize,pressScale,pressTransition,pushToast,space,tabular,typeClass
} from '../../../shared/ui';
import type {RepoStore} from '../../store/repoStore';
import {splitPathParts} from '../inspectorShared';
import {GitDiffViewer,GitNoticeBanner,GitStatPair,formatIsoTime,gitCardClass,gitCardStyle,gitSubCardClass,gitSubCardStyle} from './gitShared';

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
    batch(()=>{
      if(append)loadingMore.set(true);
      else{
        loadingInitial.set(true);
        commits.set([]);
        hasMore.set(false);
      }
      logError.set('');
    });
    try{
      const res=await r.git.log({root,limit:LOG_PAGE_SIZE,skip},{signal:abort.signal});
      if(disposed || gen!==loadGen || abort.signal.aborted)return;
      batch(()=>{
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
        loadingInitial.set(false);
        loadingMore.set(false);
      });
      return;
    }
    void fetchLogPage(root,0,false);
  });

  const commitDiffKey=computed(()=>{
    const sha=selectedSha();
    if(!sha || !p.root || r.disconnected())return false as const;
    return {
      key:`${p.root}\0${sha}\0${diffTick()}`,
      root:p.root,
      sha
    };
  });

  const commitDiffRes=resource(
    commitDiffKey,
    async(req,{signal:abort}):Promise<{key:string;data:GitCommitDiffResponse}>=>{
      const data=await r.git.commitDiff({root:req.root,sha:req.sha},{signal:abort});
      return {key:req.key,data};
    }
  );

  const commitDetail=computed<GitCommitDiffResponse|undefined>(()=>{
    const req=commitDiffKey();
    const res=commitDiffRes();
    if(!req || !res || res.key!==req.key)return undefined;
    return res.data;
  });

  const fileDiffKey=computed(()=>{
    const sha=selectedSha();
    const file=selectedFile();
    if(!sha || !file || !p.root || r.disconnected())return false as const;
    return {
      key:`${p.root}\0${sha}\0${file}\0${diffTick()}`,
      root:p.root,
      sha,
      file
    };
  });

  const fileDiffRes=resource(
    fileDiffKey,
    async(req,{signal:abort}):Promise<{key:string;data:GitCommitDiffResponse}>=>{
      const data=await r.git.commitDiff({root:req.root,sha:req.sha,file:req.file},{signal:abort});
      return {key:req.key,data};
    }
  );

  const activeFileDiff=computed<GitCommitDiffResponse|undefined>(()=>{
    const req=fileDiffKey();
    const res=fileDiffRes();
    if(!req || !res || res.key!==req.key)return undefined;
    return res.data;
  });

  const selectedCommitSummary=computed(()=>commits().find(c=>c.sha===selectedSha()));
  const visiblePatch=computed(()=>selectedFile()?(activeFileDiff()?.diff??''):(commitDetail()?.diff??''));
  const visibleTruncated=computed(()=>selectedFile()?!!activeFileDiff()?.truncated:!!commitDetail()?.truncated);
  const diffLoading=computed(()=>selectedFile()?(fileDiffRes.loading() && !activeFileDiff()):(commitDiffRes.loading() && !commitDetail()));
  const diffError=computed(()=>{
    const err=selectedFile()?fileDiffRes.error():commitDiffRes.error();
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
      class={'w-full rounded-lg px-3 py-2 gap-1 border '+focusRingClass}
      classList={{
        'bg-accent/80 border-ring/40':active(),
        'bg-card border-border/70 hover:bg-muted/60':!active() && platform.desktop,
        'bg-card/85 border-border/50':!active() && !platform.desktop
      }}
      activeStyle={pressScale()}
      style={{minWidth:0,minHeight:touchMinH(),alignItems:'stretch',...pressTransition()}}>
      <Text class={`${typeClass.label} text-foreground`}
        style={{fontWeight:active()?600:500,minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
        {item().subject || '(无提交说明)'}
      </Text>

      <If when={item().refs.length>0}>
        <View class="flex-row flex-wrap items-center gap-1" style={{minWidth:0}}>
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

      <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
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

  function renderListPane(){
    return <AppScroll testID="git-history-list" class="flex-1" style={{minWidth:0,minHeight:0}}
      contentStyle={{
        paddingBottom:(p.mobileGlass?(p.bottomInset?.()??0):0)+space.xl,
        gap:space.sm
      }}>
      <If when={loadingInitial() && commits().length===0}>
        <View class="p-4 gap-2">
          <Text class={captionClass}>正在加载提交历史...</Text>
          <AppProgress class="w-full" indeterminate accessibilityLabel="正在加载提交历史"/>
        </View>
      </If>

      <If when={!!logError() && !loadingInitial()}>
        <GitNoticeBanner tone="danger" compact={p.compact} text={logError()}
          actionLabel="重试" onAction={()=>localSeq.update(n=>n+1)}/>
      </If>

      <If when={r.disconnected() && commits().length===0}>
        <GitNoticeBanner tone="muted" compact={p.compact}
          text="连接已中断，恢复连接后可查看提交历史。"/>
      </If>

      <If when={!r.disconnected() && !loadingInitial() && !logError() && commits().length===0}>
        <View class={`${gitCardClass(p.mobileGlass,p.compact)} gap-1`} style={gitCardStyle(p.mobileGlass,'muted')}>
          <Text class={`${typeClass.heading} text-foreground`}>暂无提交历史</Text>
          <Text class={captionClass}>当前分支尚未创建任何提交。</Text>
        </View>
      </If>

      <If when={commits().length>0}>
        <View class="gap-2" style={{minWidth:0}}>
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
    return <View class="flex-row items-center gap-1 rounded-lg px-2 py-1"
      classList={{'bg-accent':active(),'hover:bg-muted/70':!active()}}
      style={{minWidth:0,minHeight:touchMinH()}}>
      <Button accessibilityLabel={'查看文件差异 '+f().path}
        selected={active()}
        onPress={()=>{hapticSelection();selectedFile.set(active()?'':f().path);}}
        class={'flex-1 flex-row items-center justify-between gap-2 '+focusRingClass}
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

    return <View testID="git-history-detail" class="flex-1 gap-2" style={{minWidth:0,minHeight:0}}>
      <If when={!!selectedSha()} else={
        <View class="flex-1 items-center justify-center p-6 rounded-[10px] border border-border/70 bg-sidebar/35">
          <Text class={captionClass}>选择左侧提交记录查看详情、改动文件与代码差异</Text>
        </View>
      }>
        <View class={`${gitCardClass(p.mobileGlass,p.compact)} gap-2`} style={{flexShrink:0,...gitCardStyle(p.mobileGlass)}}>
          <View class="flex-row items-start justify-between gap-2" style={{minWidth:0}}>
            <View class="flex-1 flex-row items-start gap-2" style={{minWidth:0}}>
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

          <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
            <Text class={captionClass}>{displayAuthor()}</Text>
            <If when={!!displayTime()}>
              <Text class={captionClass} style={tabular}>{displayTime()}</Text>
            </If>
            <If when={detail()}>
              {d=><View class="flex-row items-center gap-2">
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
            <View class="gap-1 pt-1 border-t border-border/60" style={{minWidth:0}}>
              <View class="flex-row items-center justify-between gap-2">
                <Button accessibilityLabel={(filesExpanded()?'收起':'展开')+'变更文件列表'}
                  expanded={filesExpanded()}
                  onPress={()=>{hapticSelection();filesExpanded.set(!filesExpanded());}}
                  class={'flex-row items-center gap-1 rounded px-1 py-0.5 hover:bg-muted/60 '+focusRingClass}>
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
                  <View class="gap-1" style={{minWidth:0}}>
                    <Each of={files()} key={f=>f.path}>
                      {f=>renderFileChip(f)}
                    </Each>
                  </View>
                </AppScroll>
              </If>
            </View>
          </If>
        </View>

        <If when={fileDiffRes.loading() && !!selectedFile()}>
          <View class="flex-row items-center gap-2 px-1" style={{flexShrink:0}}>
            <Spinner size={12} tone="muted"/>
            <Text class={captionClass}>{'正在读取 '+selectedFile()}</Text>
          </View>
        </If>

        <GitDiffViewer
          repo={r}
          patch={visiblePatch()}
          path={selectedFile() || undefined}
          loading={diffLoading()}
          error={diffError()}
          truncated={visibleTruncated()}
          emptyText="该提交暂无可展示的文本差异"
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
      <View class="flex-1 flex-row gap-3" style={{minWidth:0,minHeight:0}}>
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
