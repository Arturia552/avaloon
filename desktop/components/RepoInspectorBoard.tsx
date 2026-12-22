import {batch,computed,keyboardFrame,linkedSignal,localeSettings,platform,safeArea,signal,Text,untracked,View,type InputRef} from 'nsh';
import {Button} from 'nsh/base';
import {
  Action,AppInput,AppScroll,AppSelect,Glyph,IconButton,StatusDot,
  captionClass,chatType,codeFont,color,focusRingClass,formatMessageTime,hapticImpact,hapticSelection,
  layoutSpace,mobileGlassCardSurface,mobileMinimalCardSurface,mobileTouchSize,pressScale,pressTransition,
  radius,space,tabular,tooltip,typeClass,typeScale
} from '../../shared/ui';
import {ReportBody} from '../WorkbenchUI';
import {
  boardAuthorLabel,boardPostKindLabel,boardPostKindTone,canWakeSleepingTask,extractBoardMentions,
  filterBoardPosts,formatBoardMentionKey,getTaskSpec,isTaskSleeping,isWatchdogPausePost,
  matchesBoardFilter,pinnedActiveBoardPosts,supersededBoardPostMap,
  type BoardAuthorKind,type BoardFilterKind,type BoardPost,type BoardPostKind,type RepoStore,type TaskRow
} from '../store/repoStore';
import {InspectorAttentionBanner} from './inspectorShared';

const FILTER_OPTIONS:readonly {value:BoardFilterKind;label:string}[]=[
  {value:'all',label:'全部'},
  {value:'contract',label:'契约'},
  {value:'alert',label:'阻塞与告警'},
  {value:'handoff',label:'交接'}
];

const COMPOSER_KIND_ORDER:readonly BoardPostKind[]=[
  'notice','contract','decision','request','answer','question','blocker','handoff','status'
];
const COMPOSER_KIND_ITEMS:readonly {value:BoardPostKind;title:string}[]=
  COMPOSER_KIND_ORDER.map(value=>({value,title:boardPostKindLabel(value)}));

function authorPillClass(kind:BoardAuthorKind):{bg:string;text:string}{
  switch(kind){
    case 'coordinator':return {bg:'bg-lead-avatar',text:'text-lead-ink'};
    case 'worker':return {bg:'bg-task-avatar',text:'text-task-ink'};
    case 'user':return {bg:'bg-user-bubble',text:'text-foreground'};
    case 'system':return {bg:'bg-muted',text:'text-muted-foreground'};
  }
}

function kindBadgeClass(kind:BoardPostKind,authorKind:BoardAuthorKind):{bg:string;text:string}{
  const tone=boardPostKindTone(kind,authorKind);
  switch(tone){
    case 'danger':return {bg:'bg-destructive/12',text:'text-destructive'};
    case 'warning':return {bg:'bg-warning/15',text:'text-warning'};
    case 'success':return {bg:'bg-success/12',text:'text-success'};
    case 'primary':return {bg:'bg-action-soft',text:'text-action-soft-foreground'};
    case 'lead':return {bg:'bg-lead-avatar',text:'text-lead-ink'};
    default:return {bg:'bg-muted/80',text:'text-muted-foreground'};
  }
}

function mentionChipClass(key:string):{bg:string;text:string}{
  const lower=key.toLowerCase();
  if(lower==='user')return {bg:'bg-warning/15',text:'text-warning'};
  if(lower==='coordinator' || lower==='lead')return {bg:'bg-lead-avatar',text:'text-lead-ink'};
  if(lower==='all')return {bg:'bg-action-soft',text:'text-action-soft-foreground'};
  return {bg:'bg-muted/80',text:'text-foreground'};
}

type MentionOption={
  key:string;
  label:string;
  hint:string;
  sleeping:boolean;
};

export function RepoInspectorBoard(p:{
  repo:RepoStore;
  docked:boolean;
  mobileGlass?:boolean;
  topInset?:()=>number;
  bottomInset?:()=>number;
}){
  const r=p.repo;
  const compact=()=>!p.docked;
  const req=r.selectedRequirement;
  const timeZone=computed(()=>localeSettings().timeZone);
  const keyboardOpen=computed(()=>keyboardFrame().height>0);

  const filter=linkedSignal<BoardFilterKind>(()=>{void r.draftKey();return 'all';});
  const draftBody=linkedSignal(()=>{void r.draftKey();return '';});
  const postKind=linkedSignal<BoardPostKind>(()=>{void r.draftKey();return 'notice';});
  const pinOnSend=linkedSignal(()=>{void r.draftKey();return false;});
  const selectedMentions=linkedSignal<string[]>(()=>{void r.draftKey();return [];});
  const replyTarget=linkedSignal<BoardPost|null>(()=>{void r.draftKey();return null;});
  const composing=signal(false);
  let inputRef:InputRef|undefined;

  const snapshotTasks=computed(()=>r.snapshot()?.tasks);
  const tasks=computed(()=>(snapshotTasks()??[]).filter(t=>t.requirement===r.requirement()));
  const enabledTasks=computed(()=>tasks().filter(t=>!!t.enabled).sort((a,b)=>a.ordinal-b.ordinal));
  const posts=r.boardPosts;
  const postById=computed(()=>{
    const map=new Map<number,BoardPost>();
    for(const post of posts())map.set(post.id,post);
    return map;
  });
  const supersededByMap=computed(()=>supersededBoardPostMap(posts()));
  const pinnedActive=computed(()=>pinnedActiveBoardPosts(posts(),supersededByMap()));
  const filteredPosts=computed(()=>filterBoardPosts(posts(),filter()));
  const filterCounts=computed<Record<BoardFilterKind,number>>(()=>{
    const all=posts();
    let contract=0,alert=0,handoff=0;
    for(const post of all){
      if(matchesBoardFilter(post,'contract'))contract++;
      if(matchesBoardFilter(post,'alert'))alert++;
      if(matchesBoardFilter(post,'handoff'))handoff++;
    }
    return {all:all.length,contract,alert,handoff};
  });
  const highlightedPostId=computed(()=>r.activeInspector()?.kind==='board'?r.activeInspector()?.postId:undefined);

  const isDelivered=computed(()=>{
    const current=req();
    const exec=current?.executionState??current?.state;
    return exec==='merged' || exec==='applied';
  });
  const canMutate=computed(()=>!r.readOnly() && !r.sessionReadOnly() && !r.disconnected() && !isDelivered() && !!r.requirement());

  const mentionOptions=computed<MentionOption[]>(()=>{
    const opts:MentionOption[]=[];
    const seen=new Set<string>();
    for(const task of enabledTasks()){
      const key=task.plan_key.trim();
      if(!key || seen.has(key.toLowerCase()))continue;
      seen.add(key.toLowerCase());
      const title=getTaskSpec(task).title;
      const sleeping=isTaskSleeping(task.state);
      opts.push({
        key,
        label:'@'+key,
        hint:sleeping?`${title}（休眠中，@提及将唤醒）`:title,
        sleeping
      });
    }
    opts.push({key:'lead',label:'@lead',hint:'通知或升级给协调员',sleeping:false});
    opts.push({key:'all',label:'@all',hint:'通知全部运行中任务（不唤醒休眠任务）',sleeping:false});
    return opts;
  });

  const allowedMentionKeys=computed(()=>mentionOptions().map(item=>item.key));

  function toggleMention(key:string){
    hapticSelection();
    const lower=key.toLowerCase();
    const current=selectedMentions();
    if(current.some(item=>item.toLowerCase()===lower)){
      selectedMentions.set(current.filter(item=>item.toLowerCase()!==lower));
    }else{
      selectedMentions.set([...current,key]);
    }
  }

  function startReply(post:BoardPost){
    if(!canMutate())return;
    hapticSelection();
    const nextMentions=[...untracked(selectedMentions)];
    const addIfAbsent=(key:string)=>{
      if(!key || nextMentions.some(item=>item.toLowerCase()===key.toLowerCase()))return;
      nextMentions.push(key);
    };
    if(post.authorKind==='worker' && post.authorKey){
      addIfAbsent(post.authorKey);
    }else if(post.authorKind==='coordinator'){
      addIfAbsent('lead');
    }
    batch(()=>{
      replyTarget.set(post);
      selectedMentions.set(nextMentions);
      if(post.kind==='question')postKind.set('answer');
    });
    inputRef?.focus();
  }

  function clearReply(){
    replyTarget.set(null);
  }

  function onKindChange(nextKind:BoardPostKind){
    batch(()=>{
      postKind.set(nextKind);
      if(nextKind==='contract')pinOnSend.set(true);
    });
  }

  async function submitPost(){
    if(!canMutate() || r.actionBusy('board-post'))return;
    const body=draftBody().trim();
    if(!body)return;
    const mentions=extractBoardMentions(body,allowedMentionKeys(),selectedMentions());
    const reply=replyTarget();
    const ok=await r.postToBoard({
      kind:postKind(),
      body,
      mentions,
      replyTo:reply?.id??null,
      pinned:pinOnSend()
    });
    if(ok){
      hapticImpact('light');
      batch(()=>{
        draftBody.set('');
        selectedMentions.set([]);
        replyTarget.set(null);
        pinOnSend.set(false);
        if(postKind()==='answer')postKind.set('notice');
      });
    }
  }

  function findAuthorTask(post:BoardPost):TaskRow|undefined{
    if(post.authorKind!=='worker')return undefined;
    return tasks().find(t=>
      (post.authorTaskId && t.id===post.authorTaskId)
      || (!!t.enabled && t.plan_key===post.authorKey)
    );
  }

  const scrollContentStyle=()=>({
    ...(p.mobileGlass?{paddingTop:(p.topInset?.()??0)+space.sm}:{}),
    paddingBottom:canMutate()?space.md:(p.mobileGlass?(p.bottomInset?.()??0)+space.lg:space.lg)
  });

  const composerBottomPad=()=>p.mobileGlass && !keyboardOpen()?safeArea().bottom:0;

  function renderPostCard(postAcc:()=>BoardPost,pinnedBanner=false){
    const post=postAcc;
    const supersededBy=computed(()=>supersededByMap().get(post().id));
    const isSuperseded=computed(()=>supersededBy()!=null);
    const isHighlighted=computed(()=>!pinnedBanner && highlightedPostId()===post().id);
    const isBlocker=computed(()=>post().kind==='blocker');
    const isWatchdog=computed(()=>isWatchdogPausePost(post()));
    const authorPill=computed(()=>authorPillClass(post().authorKind));
    const kindPill=computed(()=>kindBadgeClass(post().kind,post().authorKind));
    const authorName=computed(()=>boardAuthorLabel(post(),tasks()));
    const authorTask=computed(()=>findAuthorTask(post()));
    const canWakeAuthor=computed(()=>canMutate() && canWakeSleepingTask(authorTask(),req()));
    const timeText=computed(()=>{
      const ts=post().createdAt;
      return typeof ts==='number' && Number.isFinite(ts) && ts>0
        ? formatMessageTime(ts,undefined,timeZone())
        : '';
    });
    const replyParent=computed(()=>{
      const rid=post().replyTo;
      return rid!=null?postById().get(rid):undefined;
    });
    const pinBusy=computed(()=>r.actionBusy('board-pin',r.activeRepo(),r.requirement(),String(post().id)));
    const wakeBusy=computed(()=>{
      const task=authorTask();
      return task?r.actionBusy('wake-task',r.activeRepo(),r.requirement(),task.id):false;
    });

    const cardSurface=()=>{
      if(pinnedBanner){
        if(p.mobileGlass)return mobileGlassCardSurface({tone:'default'});
        if(!platform.desktop)return mobileMinimalCardSurface({tone:'default',radius:16});
        return {borderWidth:1,borderColor:color.tintAccentBorder};
      }
      if(p.mobileGlass){
        if(isBlocker())return mobileGlassCardSurface({tone:'danger'});
        if(isWatchdog())return {backgroundColor:color.tintWarning,borderWidth:1,borderColor:color.tintWarningBorder};
        return mobileGlassCardSurface({tone:isSuperseded()?'muted':'default',variant:isSuperseded()?'clear':'regular'});
      }
      if(!platform.desktop){
        return mobileMinimalCardSurface({tone:isBlocker()?'danger':isSuperseded()?'muted':'default',radius:16});
      }
      if(isHighlighted())return {borderWidth:1.5,borderColor:color.focus};
      if(isBlocker())return {borderWidth:1,borderColor:color.tintDangerBorder};
      if(isWatchdog())return {borderWidth:1,borderColor:color.tintWarningBorder};
      return undefined;
    };

    const cardClass=()=>{
      const pad=pinnedBanner?layoutSpace.rowPad:layoutSpace.cardPad;
      if(p.mobileGlass)return `${pad} gap-2 rounded-xl`+(isSuperseded()?' opacity-70':'');
      if(!platform.desktop)return `${pad} gap-2`+(isSuperseded()?' opacity-70':'');
      if(pinnedBanner)return `${pad} gap-2 rounded-[10px] bg-action-soft/45`;
      if(isBlocker())return `${pad} gap-2 rounded-[10px] bg-destructive/[0.06]`;
      if(isWatchdog())return `${pad} gap-2 rounded-[10px] bg-warning/10`;
      if(isSuperseded())return `${pad} gap-2 rounded-[10px] bg-sidebar/45 border border-border/60 opacity-75`;
      return `${pad} gap-2 rounded-[10px] bg-card border border-border`;
    };

    return <View testID={pinnedBanner?'board-pinned-post-'+post().id:'board-post-'+post().id}
      class={cardClass()} style={{minWidth:0,...(cardSurface()??{})}}>
      <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
        <View class="flex-row flex-wrap items-center gap-1 flex-1" style={{minWidth:0}}>
          <Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,flexShrink:0}}>
            {'#'+post().id}
          </Text>
          <View class={`px-2 rounded ${authorPill().bg}`} style={{maxWidth:'100%',flexShrink:1}}>
            <Text class={`${typeClass.micro} font-semibold ${authorPill().text}`}
              style={{numberOfLines:1,textOverflow:'ellipsis'}}>
              {authorName()}
            </Text>
          </View>
          <If when={post().authorKind==='worker' && !!post().authorKey && post().authorKey!==authorName()}>
            <Text class={`${typeClass.micro} text-muted-foreground`} style={{...codeFont,flexShrink:0}}>
              {'@'+post().authorKey}
            </Text>
          </If>
          <View class={`px-2 rounded ${kindPill().bg}`} style={{flexShrink:0}}>
            <Text class={`${typeClass.micro} font-medium ${kindPill().text}`}>
              {boardPostKindLabel(post().kind)}
            </Text>
          </View>
          <If when={post().pinned && !pinnedBanner}>
            <View class="px-2 rounded bg-action-soft" style={{flexShrink:0}}>
              <Text class={`${typeClass.micro} font-medium text-action-soft-foreground`}>置顶</Text>
            </View>
          </If>
        </View>
        <If when={!!timeText()}>
          <Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,flexShrink:0}}>
            {timeText()}
          </Text>
        </If>
      </View>

      <If when={post().replyTo!=null || post().supersedes!=null || isSuperseded()}>
        <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
          <If when={post().replyTo!=null}>
            <View class="px-2 rounded bg-muted/75" style={{maxWidth:'100%'}}>
              <Text class={`${typeClass.micro} text-muted-foreground`} style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                {replyParent()
                  ? `回复 #${post().replyTo} · ${boardAuthorLabel(replyParent()!,tasks())}`
                  : `回复 #${post().replyTo}`}
              </Text>
            </View>
          </If>
          <If when={post().supersedes!=null}>
            <View class="px-2 rounded bg-muted/75">
              <Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>
                {'替代 #'+post().supersedes}
              </Text>
            </View>
          </If>
          <If when={supersededBy()!=null}>
            <View class="px-2 rounded bg-muted">
              <Text class={`${typeClass.micro} font-medium text-muted-foreground`} style={tabular}>
                {'已被 #'+supersededBy()+' 替代'}
              </Text>
            </View>
          </If>
        </View>
      </If>

      <View style={{minWidth:0}}>
        <ReportBody body={post().body} small/>
      </View>

      <If when={post().mentions.length>0}>
        <View class="flex-row flex-wrap items-center gap-1" style={{minWidth:0}}>
          <Each of={post().mentions} key={(m,idx)=>m+':'+idx}>{mention=>{
            const style=()=>mentionChipClass(mention());
            return <View class={`px-2 rounded-full ${style().bg}`}>
              <Text class={`${typeClass.micro} font-medium ${style().text}`} style={codeFont}>
                {formatBoardMentionKey(mention())}
              </Text>
            </View>;
          }}</Each>
        </View>
      </If>

      <If when={canMutate()}>
        <View class="flex-row flex-wrap items-center justify-between gap-2 pt-1 border-t border-border/50">
          <View class="flex-row flex-wrap items-center gap-1">
            <Action variant="ghost" size="sm" compact touch={compact()}
              label={post().pinned?'取消置顶':'置顶'}
              busy={pinBusy()} busyLabel={post().pinned?'取消中':'置顶中'}
              onPress={()=>void r.pinBoardPost(post().id,!post().pinned)}/>
            <Action variant="ghost" size="sm" compact touch={compact()}
              leadingIcon="chat" label="回复"
              onPress={()=>startReply(post())}/>
          </View>
          <If when={canWakeAuthor()?authorTask():undefined}>
            {task=><Action variant="tonal" size="sm" compact touch={compact()}
              label="唤醒"
              busy={wakeBusy()} busyLabel="唤醒中"
              onPress={()=>void r.wakeTask(task().id)}/>}
          </If>
        </View>
      </If>
    </View>;
  }

  return <View testID="repo-inspector-board" class="flex-1" style={{minHeight:0,flexDirection:'column'}}>
    <AppScroll class="flex-1" keyboardShouldPersistTaps={r.mobile?'handled':undefined} style={{minHeight:0}}>
      <View class={`${layoutSpace.cardPad} ${layoutSpace.cardGap}`} style={scrollContentStyle()}>
        <InspectorAttentionBanner repo={r} compact={compact()} mobileGlass={p.mobileGlass} inBoard onReplyToPost={startReply}/>

        <If when={r.sessionReadOnly() && posts().length>0}>
          <View testID="inspector-board-readonly-hint"
            class={`${layoutSpace.rowPad} flex-row items-center gap-2 `+(p.mobileGlass?'rounded-xl':'rounded-[10px] bg-sidebar/55 border border-border/70')}
            style={p.mobileGlass?mobileGlassCardSurface({tone:'muted',variant:'clear'}):undefined}>
            <View style={{flexShrink:0}}><StatusDot tone="lead"/></View>
            <Text class={`flex-1 ${typeClass.caption} text-muted-foreground`} style={{minWidth:0}}>
              原生对话模式下历史公告板仅只读查看
            </Text>
          </View>
        </If>

        <If when={pinnedActive().length>0}>
          <View testID="board-pinned-section" class="gap-2" style={{minWidth:0}}>
            <View class="flex-row items-center justify-between gap-2 px-1">
              <View class="flex-row items-center gap-2">
                <StatusDot tone="primary"/>
                <Text class={`${typeClass.micro} font-semibold text-foreground`}>置顶活跃契约</Text>
              </View>
              <Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>
                {pinnedActive().length+' 项'}
              </Text>
            </View>
            <Each of={pinnedActive()} key={post=>post.id}>
              {post=>renderPostCard(post,true)}
            </Each>
          </View>
        </If>

        <View testID="board-filter-bar" class="flex-row flex-wrap items-center gap-1" style={{minWidth:0}}>
          <Each of={FILTER_OPTIONS} key={opt=>opt.value}>{opt=>{
            const active=()=>filter()===opt().value;
            const count=()=>filterCounts()[opt().value];
            const isAlertWithItems=()=>opt().value==='alert' && count()>0 && !active();
            const touch=mobileTouchSize();
            const pillMinH=touch?30:26;
            const hitSlop=touch?{top:Math.ceil((touch-pillMinH)/2),bottom:Math.ceil((touch-pillMinH)/2),left:2,right:2}:undefined;
            return <Button testID={'board-filter-'+opt().value}
              accessibilityLabel={`筛选 ${opt().label} (${count()})`}
              selected={active()}
              hitSlop={hitSlop}
              onPress={()=>{hapticSelection();filter.set(opt().value);}}
              class={'flex-row items-center gap-1 px-2 py-1 rounded-lg border '+focusRingClass}
              classList={{
                'bg-accent border-border/80':active(),
                'bg-warning/10 border-warning/30 hover:bg-warning/15':isAlertWithItems(),
                'bg-muted/60 border-transparent hover:bg-muted':!active() && !isAlertWithItems()
              }}
              activeStyle={pressScale()}
              style={{minHeight:pillMinH,...pressTransition()}}>
              <Text class={active()?'text-foreground':isAlertWithItems()?'text-warning':'text-muted-foreground'}
                style={{...typeScale.caption,fontWeight:active()?600:500}}>
                {opt().label}
              </Text>
              <If when={count()>0}>
                <Text class={`${typeClass.micro} `+(active()?'text-foreground/80':isAlertWithItems()?'text-warning':'text-muted-foreground')}
                  style={tabular}>
                  {String(count())}
                </Text>
              </If>
            </Button>;
          }}</Each>
        </View>

        <If when={filteredPosts().length>0} else={
          <View testID="board-empty-state"
            class={!platform.desktop
              ? `${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`
              : `rounded-[10px] bg-sidebar/45 border border-border/70 ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`}
            style={!platform.desktop?mobileMinimalCardSurface({radius:20}):undefined}>
            <Text class="text-foreground" style={chatType.role}>
              {posts().length===0?'暂无公告板消息':'当前筛选下暂无帖子'}
            </Text>
            <Text class={captionClass}>
              {posts().length===0
                ? '协作期间，协调员与子任务会在此发布契约、阻塞告警与交接帖。你也可以在下方发帖并 @任务 唤醒协助。'
                : '可切换筛选条件查看其他类型的协作记录。'}
            </Text>
            <If when={posts().length>0 && filter()!=='all'}>
              <View class="flex-row items-center">
                <Action variant="subtle" size="sm" compact touch={compact()} label="查看全部帖子"
                  onPress={()=>filter.set('all')}/>
              </View>
            </If>
          </View>
        }>
          <View testID="board-post-list" class="gap-2" style={{minWidth:0}}>
            <Each of={filteredPosts()} key={post=>post.id}>
              {post=>renderPostCard(post,false)}
            </Each>
          </View>
        </If>
      </View>
    </AppScroll>

    <If when={canMutate()}>
      <View testID="board-composer"
        class={p.mobileGlass
          ? 'border-t border-border/60 bg-card/95 px-3 pt-2 gap-2'
          : 'border-t border-border/70 bg-card px-3 pt-2 pb-3 gap-2'}
        style={{
          flexShrink:0,
          ...(p.mobileGlass?{paddingBottom:space.md+composerBottomPad()}:{})
        }}>
        <If when={replyTarget()}>
          {target=><View testID="board-reply-context"
            class="flex-row items-center justify-between gap-2 px-2 py-1 rounded-lg bg-sidebar/70 border border-border/60"
            style={{minWidth:0}}>
            <Text class={`flex-1 ${typeClass.micro} text-muted-foreground`}
              style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {`回复 #${target().id} · ${boardAuthorLabel(target(),tasks())}：${target().body.replace(/\s+/g,' ').trim()}`}
            </Text>
            <IconButton size="sm" compact icon="close" label="取消回复" onPress={clearReply}/>
          </View>}
        </If>

        <View testID="board-mention-picker" class="flex-row flex-wrap items-center gap-1" style={{minWidth:0}}>
          <Each of={mentionOptions()} key={opt=>opt.key}>{opt=>{
            const picked=()=>selectedMentions().some(m=>m.toLowerCase()===opt().key.toLowerCase());
            const touch=mobileTouchSize();
            const chipMinH=touch?28:24;
            const hitSlop=touch?{top:Math.ceil((touch-chipMinH)/2),bottom:Math.ceil((touch-chipMinH)/2),left:2,right:2}:undefined;
            return <Button testID={'board-mention-chip-'+opt().key}
              accessibilityLabel={(picked()?'取消提及 ':'提及 ')+opt().label}
              accessibilityHint={opt().hint}
              tooltip={tooltip(opt().hint)}
              selected={picked()}
              hitSlop={hitSlop}
              onPress={()=>toggleMention(opt().key)}
              class={'flex-row items-center gap-1 px-2 rounded-full border '+focusRingClass}
              classList={{
                'bg-action-soft border-primary/35':picked(),
                'bg-muted/70 border-transparent hover:bg-muted':!picked()
              }}
              activeStyle={pressScale()}
              style={{minHeight:chipMinH,...pressTransition()}}>
              <If when={opt().sleeping}>
                <StatusDot tone="lead" activity="waiting"/>
              </If>
              <Text class={picked()?'text-action-soft-foreground':'text-muted-foreground'}
                style={{...codeFont,...typeScale.micro,fontWeight:picked()?600:500}}>
                {opt().label}
              </Text>
            </Button>;
          }}</Each>
        </View>

        <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
          <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
            <AppSelect compact accessibilityLabel="帖子类型"
              items={[...COMPOSER_KIND_ITEMS]}
              value={postKind()}
              minWidth={128}
              onChange={e=>{
                const val=String(e.value??'notice') as BoardPostKind;
                onKindChange(val);
              }}/>
            <Button testID="board-pin-toggle"
              accessibilityLabel={pinOnSend()?'取消发帖时置顶':'发帖时置顶'}
              selected={pinOnSend()}
              hitSlop={mobileTouchSize()?{top:8,bottom:8,left:4,right:4}:undefined}
              onPress={()=>{hapticSelection();pinOnSend.set(!pinOnSend());}}
              class={'flex-row items-center gap-1 px-2 py-1 rounded-lg border '+focusRingClass}
              classList={{
                'bg-action-soft border-primary/35':pinOnSend(),
                'bg-muted/60 border-transparent hover:bg-muted':!pinOnSend()
              }}
              activeStyle={pressScale()}
              style={{minHeight:mobileTouchSize()?30:26,...pressTransition()}}>
              <If when={pinOnSend()}>
                <Glyph name="check" size={12} tone="action-soft"/>
              </If>
              <Text class={pinOnSend()?'text-action-soft-foreground':'text-muted-foreground'}
                style={{...typeScale.caption,fontWeight:pinOnSend()?600:500}}>
                置顶
              </Text>
            </Button>
          </View>
          <If when={selectedMentions().length>0}>
            <Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,flexShrink:0}}>
              {'已选 '+selectedMentions().length+' 个提及'}
            </Text>
          </If>
        </View>

        <View class="flex-row items-end gap-2" style={{minWidth:0}}>
          <View class="flex-1 bg-background border border-input focus-within:border-ring px-3 py-2"
            style={{minWidth:0,borderRadius:radius.composerInner}}>
            <AppInput variant="plain" multiline
              ref={el=>{inputRef=el;}}
              accessibilityLabel="公告板消息内容"
              placeholder="发帖同步进展、契约，或 @任务 唤醒休眠任务…"
              submitBehavior={r.mobile?'newline':'submit'}
              value={draftBody()}
              onCompositionChange={e=>composing.set(e.composing)}
              onChange={e=>draftBody.set(e.value)}
              onSubmit={()=>{if(!composing())void submitPost();}}
              class={`bg-transparent text-foreground ${typeClass.label}`}
              style={{minHeight:r.mobile?40:36,maxHeight:120}}/>
          </View>
          <Action variant="primary" shape="composer" centered touch={r.mobile || compact()}
            icon="send"
            label="发送公告"
            hint={r.mobile?undefined:'发送公告 (Enter)'}
            busy={r.actionBusy('board-post')}
            disabled={!draftBody().trim() || r.actionBusy('board-post') || composing()}
            onPress={()=>void submitPost()}/>
        </View>
      </View>
    </If>
  </View>;
}
