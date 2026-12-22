import {
  batch,computed,effect,Image,keyboardFrame,linkedSignal,localeSettings,platform,safeArea,
  signal,Text,untracked,View,type InputRef
} from 'nsh';
import {Button} from 'nsh/base';
import {
  Action,AppInput,AppScroll,AppSelect,Glyph,IconButton,Spinner,StatusDot,
  captionClass,chatType,codeFont,color,focusRingClass,formatMessageTime,hapticImpact,hapticSelection,
  layoutSpace,mobileGlassCardSurface,mobileMinimalCardSurface,mobileTouchSize,pressScale,pressTransition,
  radius,softShadow,space,tabular,tooltip,typeClass,typeScale
} from '../../shared/ui';
import {ReportBody} from '../WorkbenchUI';
import type {OpenPreviewFn,PreviewImage} from './AttachmentPreviewDialog';
import {ComposerAttachments,ComposerUploadStatus} from './ComposerAttachments';
import {
  MEDIA_GRID_GAP,MEDIA_GRID_OUTER_RADIUS,computeMediaGridLayout,mediaTileBorderColor,
  type MediaTileLayout
} from './MessageAttachments';
import {fileUriToPath} from '../store/pasteImage';
import {
  boardAuthorLabel,boardPostKindLabel,boardPostKindTone,canWakeSleepingTask,canonicalAttachmentPath,
  extractBoardMentions,filterBoardPosts,formatAttachmentSize,formatBoardMentionKey,
  getBoardPostAttachments,getTaskSpec,isBoardImageAttachment,isTaskSleeping,isWatchdogPausePost,
  matchesBoardFilter,pinnedActiveBoardPosts,supersededBoardPostMap,
  type BoardAuthorKind,type BoardFilterKind,type BoardPost,type BoardPostAttachment,
  type BoardPostKind,type RepoStore,type TaskRow
} from '../store/repoStore';
import {InspectorAttentionBanner} from './inspectorShared';

const FILTER_OPTIONS:readonly {value:BoardFilterKind;label:string}[]=[
  {value:'all',label:'全部'},
  {value:'visual',label:'附件/视觉'},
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

function BoardMediaTile(p:{
  tile:()=>MediaTileLayout;
  postId:()=>number;
  repo:RepoStore;
  onPress:(index:number)=>void;
}){
  const canonical=()=>canonicalAttachmentPath(p.tile().item.path);
  const src=()=>p.repo.boardAttachments.previews()[canonical()];
  const failed=linkedSignal(()=>{
    void src();
    return false;
  });
  effect(()=>{
    const path=canonical();
    if(p.repo.disconnected())return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled || untracked(p.repo.disconnected))return;
      p.repo.boardAttachments.loadPreview(path);
    });
    return ()=>{cancelled=true;};
  });
  const usableSrc=()=>failed()?undefined:src();
  const loading=()=>p.repo.boardAttachments.previewLoading(canonical());
  const compactTile=()=>p.tile().width<110 || p.tile().height<96;
  const showOverflow=()=>p.tile().overflow>0;
  const fallbackLabel=()=>{
    const name=p.tile().item.name;
    return loading()?name:name+' (图片不可用)';
  };

  return <Button
    testID={`board-media-tile-${p.postId()}-${p.tile().index}`}
    accessibilityLabel={'预览公告板图片 '+p.tile().item.name}
    accessibilityHint={showOverflow()?`另有 ${p.tile().overflow} 张，点击查看全部`:undefined}
    tooltip={tooltip('预览 '+p.tile().item.name)}
    onPress={()=>p.onPress(p.tile().index)}
    class={'items-center justify-center overflow-hidden '+focusRingClass}
    activeStyle={pressScale()}
    style={{
      position:'relative',
      width:p.tile().width,
      height:p.tile().height,
      ...p.tile().corners,
      borderWidth:1,
      borderColor:mediaTileBorderColor(),
      backgroundColor:color.source,
      ...(p.tile().single?{boxShadow:softShadow()}:{}),
      ...pressTransition()
    }}>
    <If when={usableSrc()} else={
      <View class="w-full h-full items-center justify-center"
        style={{
          paddingHorizontal:compactTile()?space.xs:space.sm,
          paddingVertical:compactTile()?space.xs:space.sm,
          gap:space.xs
        }}>
        <If when={loading()} else={<Glyph name="image" size={compactTile()?16:18} tone="muted"/>}>
          <Spinner size={compactTile()?14:18} intensity={compactTile()?'subtle':'strong'} tone="muted"/>
        </If>
        <Text class="text-muted-foreground"
          style={{
            ...(compactTile()?typeScale.micro:typeScale.caption),
            textAlign:'center',
            maxWidth:'100%',
            numberOfLines:compactTile()?1:2,
            textOverflow:'ellipsis'
          }}>
          {fallbackLabel()}
        </Text>
      </View>
    }>
      {url=><Image
        src={url()}
        onError={()=>failed.set(true)}
        style={{width:'100%',height:'100%',objectFit:'cover'}}
      />}
    </If>
    <If when={showOverflow()}>
      <View
        testID={`board-media-overflow-${p.postId()}-${p.tile().index}`}
        class="items-center justify-center"
        style={{
          position:'absolute',
          top:0,right:0,bottom:0,left:0,
          backgroundColor:color.mediaOverflowScrim,
          pointerEvents:'none'
        }}>
        <Text style={{
          color:color.mediaOverlayInk,
          ...(compactTile()?typeScale.title:typeScale.display),
          fontWeight:700,
          ...tabular
        }}>
          {'+'+p.tile().overflow}
        </Text>
      </View>
    </If>
  </Button>;
}

function BoardPostAttachmentsView(p:{
  repo:RepoStore;
  post:()=>BoardPost;
  compact:()=>boolean;
  availableWidth:()=>number;
  onOpenPreview?:OpenPreviewFn;
}){
  const attachments=computed(()=>getBoardPostAttachments(p.post()));
  const images=computed<BoardPostAttachment[]>(()=>attachments().filter(isBoardImageAttachment));
  const files=computed<BoardPostAttachment[]>(()=>attachments().filter(item=>!isBoardImageAttachment(item)));
  const gridLayout=computed(()=>computeMediaGridLayout(images(),p.availableWidth(),{
    compact:p.compact(),
    mobile:p.repo.mobile,
    outgoing:false
  }));
  const postId=()=>p.post().id;

  function openImagePreview(index:number){
    if(!p.onOpenPreview)return;
    const list=images();
    if(index<0 || index>=list.length)return;
    const cache=p.repo.boardAttachments.previews();
    const previewImages:PreviewImage[]=list.map(att=>({
      name:att.name,
      path:att.path,
      thumbnail:cache[canonicalAttachmentPath(att.path)]
    }));
    p.onOpenPreview(previewImages,index);
  }

  return <If when={images().length>0 || files().length>0}>
    <View testID={'board-post-attachments-'+postId()} class="gap-2" style={{minWidth:0,maxWidth:'100%'}}>
      <If when={gridLayout()}>
        {layout=>{
          const isSingle=()=>layout().kind==='single';
          const isMosaic3=()=>layout().kind==='mosaic3';
          const singleList=()=>{
            const cur=layout();
            return cur.kind==='single'?[cur.tile]:[];
          };
          const leadList=()=>{
            const cur=layout();
            return cur.kind==='mosaic3'?[cur.lead]:[];
          };
          const sideList=()=>{
            const cur=layout();
            return cur.kind==='mosaic3'?cur.side:[];
          };
          const sideWidth=()=>{
            const cur=layout();
            return cur.kind==='mosaic3'?cur.side[0].width:0;
          };
          const rowsList=()=>{
            const cur=layout();
            return cur.kind==='rows'?cur.rows:[];
          };
          return <View testID={'board-post-media-grid-'+postId()}
            style={{width:layout().width,maxWidth:'100%',borderRadius:MEDIA_GRID_OUTER_RADIUS}}>
            <If when={isSingle()} else={
              <If when={isMosaic3()} else={
                <View style={{gap:MEDIA_GRID_GAP,width:layout().width,maxWidth:'100%'}}>
                  <Each of={rowsList()} key={row=>row.key}>{row=>
                    <View class="flex-row" style={{gap:MEDIA_GRID_GAP,width:layout().width,maxWidth:'100%'}}>
                      <Each of={row().tiles} key={t=>t.key}>{tile=>
                        <BoardMediaTile tile={tile} postId={postId} repo={p.repo} onPress={openImagePreview}/>
                      }</Each>
                    </View>
                  }</Each>
                </View>
              }>
                <View class="flex-row" style={{gap:MEDIA_GRID_GAP,width:layout().width,maxWidth:'100%'}}>
                  <Each of={leadList()} key={t=>t.key}>{tile=>
                    <BoardMediaTile tile={tile} postId={postId} repo={p.repo} onPress={openImagePreview}/>
                  }</Each>
                  <View style={{gap:MEDIA_GRID_GAP,width:sideWidth()}}>
                    <Each of={sideList()} key={t=>t.key}>{tile=>
                      <BoardMediaTile tile={tile} postId={postId} repo={p.repo} onPress={openImagePreview}/>
                    }</Each>
                  </View>
                </View>
              </If>
            }>
              <Each of={singleList()} key={t=>t.key}>{tile=>
                <BoardMediaTile tile={tile} postId={postId} repo={p.repo} onPress={openImagePreview}/>
              }</Each>
            </If>
          </View>;
        }}
      </If>

      <If when={files().length>0}>
        <View testID={'board-post-files-'+postId()} class="flex-row flex-wrap items-center gap-2" style={{minWidth:0,maxWidth:'100%'}}>
          <Each of={files()} key={(item,idx)=>item.path+':'+idx}>{(item,idx)=>{
            const sizeText=()=>formatAttachmentSize(item().bytes);
            return <View testID={`board-post-file-${postId()}-${idx()}`}
              class="flex-row items-center gap-1 px-2 py-1 rounded-[9px] bg-secondary border border-border/70"
              style={{maxWidth:'100%',minWidth:0,minHeight:26}}>
              <View style={{flexShrink:0}}><Glyph name="file" size={12} tone="muted"/></View>
              <Text tooltip={tooltip(item().name)} class={`${typeClass.caption} font-medium text-foreground/90`}
                style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                {item().name}
              </Text>
              <If when={!!sizeText()}>
                <Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,flexShrink:0}}>
                  {sizeText()}
                </Text>
              </If>
            </View>;
          }}</Each>
        </View>
      </If>
    </View>
  </If>;
}

export function RepoInspectorBoard(p:{
  repo:RepoStore;
  docked:boolean;
  mobileGlass?:boolean;
  topInset?:()=>number;
  bottomInset?:()=>number;
  onOpenPreview?:OpenPreviewFn;
  pendingMemoryCount?:()=>number;
  onOpenRepoMemory?:()=>void;
  onPromoteToMemory?:(post:BoardPost)=>void;
}){
  const r=p.repo;
  const boardAtt=r.boardAttachments;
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
  const dragOver=signal(false);
  const boardWidth=signal(0);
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
    let visual=0,contract=0,alert=0,handoff=0;
    for(const post of all){
      if(matchesBoardFilter(post,'visual'))visual++;
      if(matchesBoardFilter(post,'contract'))contract++;
      if(matchesBoardFilter(post,'alert'))alert++;
      if(matchesBoardFilter(post,'handoff'))handoff++;
    }
    return {all:all.length,visual,contract,alert,handoff};
  });
  const highlightedPostId=computed(()=>r.activeInspector()?.kind==='board'?r.activeInspector()?.postId:undefined);

  const isDelivered=computed(()=>{
    const current=req();
    const exec=current?.executionState??current?.state;
    return exec==='merged' || exec==='applied';
  });
  const canMutate=computed(()=>!r.readOnly() && !r.sessionReadOnly() && !r.disconnected() && !isDelivered() && !!r.requirement());
  const canQuote=computed(()=>!r.readOnly() && !r.disconnected() && !!r.requirement());
  const canPromote=computed(()=>!!p.onPromoteToMemory && !r.readOnly() && !r.disconnected());
  const mediaAvailableWidth=computed(()=>{
    const measured=boardWidth();
    const base=measured>0?measured:(p.docked?340:360);
    return Math.max(168,Math.min(340,base-56));
  });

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
    if(!canMutate() || r.actionBusy('board-post') || boardAtt.picking() || boardAtt.pasting())return;
    const body=draftBody().trim();
    if(!body)return;
    const key=r.draftKey();
    const mentions=extractBoardMentions(body,allowedMentionKeys(),selectedMentions());
    const reply=replyTarget();
    const attachments=boardAtt.draftFiles().slice();
    const ok=await r.postToBoard({
      kind:postKind(),
      body,
      mentions,
      replyTo:reply?.id??null,
      pinned:pinOnSend(),
      ...(attachments.length?{attachments}:{})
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
      boardAtt.clearDraft(key,false);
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
  const composerSendDisabled=()=>
    !draftBody().trim() || r.actionBusy('board-post') || boardAtt.picking() || boardAtt.pasting() || composing();
  const composerPlaceholder=()=>{
    const count=boardAtt.draftFiles().length;
    if(count>0)return `输入说明文字后发送（已附带 ${count} 个附件）…`;
    return r.mobile
      ? '发帖同步进展、契约，或 @任务 唤醒休眠任务…'
      : '发帖同步进展、契约，可粘贴/拖拽截图或 @任务 唤醒…';
  };
  const pendingMem=()=>Math.max(0,Math.trunc(p.pendingMemoryCount?.()??0));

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
    const postImages=computed(()=>getBoardPostAttachments(post()).filter(isBoardImageAttachment));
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
    const quoteBusy=computed(()=>boardAtt.quotingPostId()===post().id);
    const quoteDisabled=computed(()=>boardAtt.quotingPostId()!==null && !quoteBusy());
    const showActionRow=computed(()=>canMutate() || canQuote() || canPromote());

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

      <BoardPostAttachmentsView
        repo={r}
        post={post}
        compact={compact}
        availableWidth={mediaAvailableWidth}
        onOpenPreview={p.onOpenPreview}
      />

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

      <If when={showActionRow()}>
        <View class="flex-row flex-wrap items-center justify-between gap-2 pt-1 border-t border-border/50">
          <View class="flex-row flex-wrap items-center gap-1">
            <If when={canMutate()}>
              <Action variant="ghost" size="sm" compact touch={compact()}
                label={post().pinned?'取消置顶':'置顶'}
                busy={pinBusy()} busyLabel={post().pinned?'取消中':'置顶中'}
                onPress={()=>void r.pinBoardPost(post().id,!post().pinned)}/>
              <Action variant="ghost" size="sm" compact touch={compact()}
                leadingIcon="chat" label="回复"
                onPress={()=>startReply(post())}/>
            </If>
            <If when={canQuote()}>
              <View testID={'board-quote-post-'+post().id}>
                <Action variant="ghost" size="sm" compact touch={compact()}
                  leadingIcon="quote" label="引用到对话"
                  hint={postImages().length>0?'将帖子内容与截图附带到对话输入栏以便返修':'将帖子内容引用到对话输入栏'}
                  busy={quoteBusy()} busyLabel="准备中"
                  disabled={quoteDisabled()}
                  onPress={()=>{
                    hapticSelection();
                    void boardAtt.quotePost(post(),{
                      authorName:authorName(),
                      mode:'reference',
                      onDone:()=>{if(!p.docked)r.closeInspector();}
                    });
                  }}/>
              </View>
            </If>
            <If when={canPromote()}>
              <View testID={'board-promote-memory-'+post().id}>
                <Action variant="ghost" size="sm" compact touch={compact()}
                  leadingIcon="skill" label="沉淀为记忆"
                  hint="将该帖子沉淀为仓库长期记忆"
                  onPress={()=>{
                    hapticSelection();
                    p.onPromoteToMemory?.(post());
                  }}/>
              </View>
            </If>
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

  return <View testID="repo-inspector-board" class="flex-1"
    style={{minHeight:0,flexDirection:'column'}}
    onLayout={e=>{
      const w=e.bounds.size.width;
      if(w>0 && Math.abs(w-boardWidth())>0.5)boardWidth.set(w);
    }}
    onFileDragEnter={()=>{if(canMutate())dragOver.set(true);}}
    onFileDragLeave={()=>dragOver.set(false)}
    onFileDrop={e=>{
      dragOver.set(false);
      if(!canMutate())return;
      boardAtt.attachPaths(e.uris.map(fileUriToPath).filter(Boolean));
    }}>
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

        <View testID="board-filter-bar" class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
          <View class="flex-row flex-wrap items-center gap-1" style={{minWidth:0}}>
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

          <If when={!!p.onOpenRepoMemory}>
            {(()=>{
              const touch=mobileTouchSize();
              const pillMinH=touch?30:26;
              const hitSlop=touch?{top:Math.ceil((touch-pillMinH)/2),bottom:Math.ceil((touch-pillMinH)/2),left:4,right:4}:undefined;
              return <Button testID="board-open-repo-memory"
                accessibilityLabel={pendingMem()>0?`仓库记忆（${pendingMem()} 条待审核）`:'仓库记忆'}
                tooltip={tooltip('查看和管理当前仓库的长期记忆')}
                hitSlop={hitSlop}
                onPress={()=>{hapticSelection();p.onOpenRepoMemory?.();}}
                class={'flex-row items-center gap-1 px-2 py-1 rounded-lg border '+focusRingClass}
                classList={{
                  'bg-warning/10 border-warning/30 hover:bg-warning/15':pendingMem()>0,
                  'bg-secondary/80 border-border/70 hover:bg-muted':pendingMem()===0
                }}
                activeStyle={pressScale()}
                style={{minHeight:pillMinH,flexShrink:0,...pressTransition()}}>
                <Glyph name="skill" size={12} tone={pendingMem()>0?'warning':'muted'}/>
                <Text class={pendingMem()>0?'text-warning':'text-foreground/90'}
                  style={{...typeScale.caption,fontWeight:500}}>
                  仓库记忆
                </Text>
                <If when={pendingMem()>0}>
                  <View testID="board-pending-memory-badge" class="px-1 rounded bg-warning/20">
                    <Text class={`${typeClass.micro} font-semibold text-warning`} style={tabular}>
                      {String(pendingMem())}
                    </Text>
                  </View>
                </If>
              </Button>;
            })()}
          </If>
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
                ? '协作期间，协调员与子任务会在此发布契约、视觉截图、阻塞告警与交接帖。你也可以在下方发帖附图并 @任务 唤醒协助。'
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
        classList={{'bg-secondary/50 border-ring':dragOver()}}
        style={{
          flexShrink:0,
          ...(p.mobileGlass?{paddingBottom:space.md+composerBottomPad()}:{})
        }}>
        <If when={dragOver()}>
          <Text testID="board-drop-hint" class={`${typeClass.caption} font-medium text-ring px-1`}>
            松开添加公告板附件
          </Text>
        </If>

        <If when={boardAtt.draftError()}>
          {err=><Text testID="board-attachment-error" accessibilityLiveRegion="polite"
            class={`${typeClass.caption} text-destructive px-1`}>
            {err()}
          </Text>}
        </If>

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

        <ComposerUploadStatus
          active={boardAtt.picking}
          status={boardAtt.pickStatus}
          touch={()=>r.mobile || compact()}
          onCancel={()=>boardAtt.cancelPick()}/>

        <ComposerAttachments
          files={boardAtt.draftFiles}
          previews={boardAtt.draftPreviews}
          compact={compact}
          disabled={()=>r.actionBusy('board-post') || boardAtt.picking()}
          onPreview={(imgs,idx)=>p.onOpenPreview?.(imgs,idx)}
          onRemove={file=>boardAtt.removeAttachment(file)}/>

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
          <View class="flex-row items-center gap-2" style={{flexShrink:0}}>
            <If when={boardAtt.pasting()}>
              <View accessibilityLiveRegion="polite" class="flex-row items-center gap-1">
                <Spinner size={12}/>
                <Text class={`${typeClass.micro} text-muted-foreground`}>粘贴中</Text>
              </View>
            </If>
            <If when={selectedMentions().length>0}>
              <Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,flexShrink:0}}>
                {'已选 '+selectedMentions().length+' 个提及'}
              </Text>
            </If>
          </View>
        </View>

        <View class="flex-row items-end gap-2" style={{minWidth:0}}>
          <View testID="board-attach-button" style={{flexShrink:0}}>
            <Action variant="ghost" shape="composer" centered touch={r.mobile || compact()}
              icon="attach"
              label="添加附件"
              hint={r.mobile?'选择相册图片或文件上传':'添加图片或文件（支持粘贴或拖拽）'}
              busy={boardAtt.picking()}
              busyLabel={boardAtt.pickStatus()}
              disabled={boardAtt.picking() || r.actionBusy('board-post') || r.disconnected()}
              onPress={()=>void boardAtt.pickFiles()}/>
          </View>
          <View class="flex-1 bg-background border border-input focus-within:border-ring px-3 py-2"
            style={{minWidth:0,borderRadius:radius.composerInner}}>
            <AppInput variant="plain" multiline
              ref={el=>{inputRef=el;}}
              accessibilityLabel="公告板消息内容"
              placeholder={composerPlaceholder()}
              submitBehavior={r.mobile?'newline':'submit'}
              value={draftBody()}
              onCompositionChange={e=>composing.set(e.composing)}
              onPaste={e=>void boardAtt.pasteFromEvent(e)}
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
            disabled={composerSendDisabled()}
            onPress={()=>void submitPost()}/>
        </View>
      </View>
    </If>
  </View>;
}
