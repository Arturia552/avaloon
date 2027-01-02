import {computed,effect,Image,linkedSignal,Text,untracked,View} from 'nsh';
import {Button} from 'nsh/base';
import {
  Action,Glyph,Spinner,captionClass,color,controlMetrics,createDelayedReveal,focusRingClass,hapticSelection,
  mobileControlMetrics,pressScale,pressTransition,space,tabular,tooltip,typeClass,typeScale,withAlpha
} from '../../shared/ui';
import type {OpenPreviewFn,PreviewImage} from './AttachmentPreviewDialog';
import {
  boardAuthorLabel,canonicalAttachmentPath,type CandidateVisualEvidenceGroup,
  type RepoStore,type VisualEvidenceItem
} from '../store/repoStore';

export type CandidateVisualEvidenceProps={
  repo:RepoStore;
  compact:boolean;
  evidence:CandidateVisualEvidenceGroup;
  onPreview?:OpenPreviewFn;
  allowRework?:boolean;
};

function EvidenceThumbTile(p:{
  item:()=>VisualEvidenceItem;
  index:()=>number;
  size:()=>number;
  showPostTag:()=>boolean;
  overflow:()=>number;
  repo:RepoStore;
  onPress:(index:number)=>void;
}){
  const canonical=()=>canonicalAttachmentPath(p.item().attachment.path);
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
  const showSpinner=createDelayedReveal(loading);
  const label=()=>`预览 #${p.item().post.id} · ${p.item().attachment.name}`;

  return <Button
    testID={'candidate-visual-thumb-'+p.index()}
    accessibilityLabel={label()}
    accessibilityHint={p.overflow()>0?`另有 ${p.overflow()} 张视觉证据，点击查看全部`:'点击打开大图灯箱'}
    tooltip={tooltip(label())}
    onPress={()=>p.onPress(p.index())}
    class={'items-center justify-center rounded-lg overflow-hidden '+focusRingClass}
    hoverStyle={p.repo.mobile?undefined:{borderColor:color.focus}}
    activeStyle={pressScale()}
    style={{
      position:'relative',
      width:p.size(),
      height:p.size(),
      flexShrink:0,
      borderWidth:1,
      borderColor:color.surfaceHairlineStrong,
      backgroundColor:color.source,
      ...pressTransition()
    }}>
    <If when={usableSrc()} else={
      <View class="w-full h-full items-center justify-center p-1">
        <If when={loading()} else={<Glyph name="image" size={16} tone="default" animate={false}/>}>
          <If when={showSpinner()}>
            <Spinner size={14} intensity="subtle" tone="default"/>
          </If>
        </If>
      </View>
    }>
      {url=><Image
        src={url()}
        onError={()=>failed.set(true)}
        style={{width:'100%',height:'100%',objectFit:'cover'}}
      />}
    </If>
    <If when={p.showPostTag() && p.overflow()===0}>
      <View class="px-1 rounded"
        style={{
          position:'absolute',
          left:space.xs,
          bottom:space.xs,
          pointerEvents:'none',
          backgroundColor:withAlpha(color.paper,0.92),
          borderWidth:1,
          borderColor:color.surfaceHairlineStrong
        }}>
        <Text class={`${typeClass.micro} font-medium`} style={{color:color.ink,...tabular}}>
          {'#'+p.item().post.id}
        </Text>
      </View>
    </If>
    <If when={p.overflow()>0}>
      <View testID="candidate-visual-overflow" class="items-center justify-center"
        style={{
          position:'absolute',top:0,right:0,bottom:0,left:0,
          backgroundColor:color.mediaOverflowScrim,
          pointerEvents:'none'
        }}>
        <Text style={{color:color.mediaOverlayInk,...typeScale.label,fontWeight:600,...tabular}}>
          {'+'+p.overflow()}
        </Text>
      </View>
    </If>
  </Button>;
}

/** Non-blocking compact visual evidence strip shown on candidate cards when current rev has image board posts. */
export function CandidateVisualEvidence(p:CandidateVisualEvidenceProps){
  const r=p.repo;
  const boardAtt=r.boardAttachments;
  const items=()=>p.evidence.items;
  const posts=()=>p.evidence.posts;
  const latestPost=computed(()=>posts()[0]??null);
  const tasks=r.sessionTasks;
  const compactThumb=()=>p.compact || r.mobile;
  const thumbSize=()=>compactThumb()?60:56;
  const maxVisible=()=>compactThumb()?4:6;
  const visibleItems=computed(()=>items().slice(0,maxVisible()));
  const overflowCount=computed(()=>Math.max(0,items().length-maxVisible()));
  const isTerminal=computed(()=>{
    const current=r.selectedRequirement();
    const exec=current?.executionState??current?.state;
    return exec==='merged' || exec==='applied' || current?.state==='merged' || current?.state==='applied';
  });
  const canRework=computed(()=>
    (p.allowRework??true)
    && !isTerminal()
    && !r.readOnly()
    && !r.disconnected()
    && !!latestPost()
  );
  const latestAuthor=computed(()=>{
    const post=latestPost();
    return post?boardAuthorLabel(post,tasks()):'';
  });
  const latestExcerpt=computed(()=>{
    const post=latestPost();
    if(!post)return '';
    return post.body.replace(/\s+/g,' ').trim();
  });
  const captionText=computed(()=>{
    const post=latestPost();
    if(!post)return '';
    return `#${post.id} ${latestAuthor()}${latestExcerpt()?'：'+latestExcerpt():''}`;
  });
  const reworkBusy=computed(()=>{
    const post=latestPost();
    return !!post && boardAtt.quotingPostId()===post.id;
  });
  const reworkDisabled=computed(()=>boardAtt.quotingPostId()!==null && !reworkBusy());
  const countSummary=()=>posts().length>1
    ? `${items().length} 张 · ${posts().length} 帖`
    : `${items().length} 张`;

  function openLightbox(index:number){
    if(!p.onPreview)return;
    const all=items();
    if(index<0 || index>=all.length)return;
    const cache=boardAtt.previews();
    const previewImages:PreviewImage[]=all.map(entry=>({
      name:`#${entry.post.id} · ${entry.attachment.name}`,
      path:entry.attachment.path,
      thumbnail:cache[canonicalAttachmentPath(entry.attachment.path)]
    }));
    p.onPreview(previewImages,index);
  }

  function jumpToLatestPost(){
    const post=latestPost();
    if(!post)return;
    hapticSelection();
    r.openBoardInspector(post.id);
  }

  function startRework(){
    const post=latestPost();
    if(!post || !canRework())return;
    hapticSelection();
    void boardAtt.quotePost(post,{
      authorName:latestAuthor(),
      mode:'rework'
    });
  }

  return <If when={items().length>0}>
    <View testID="candidate-visual-evidence" class="gap-1.5" style={{minWidth:0}}>
      <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
        <View class="flex-row items-center gap-1 flex-1" style={{minWidth:0}}>
          <View style={{flexShrink:0}}><Glyph name="image" size={13} tone="muted" animate={false}/></View>
          <Text class={`${typeClass.caption} font-semibold text-foreground`}
            style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
            视觉证据
          </Text>
          <Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,flexShrink:0,numberOfLines:1}}>
            {'· '+countSummary()}
          </Text>
        </View>
        <View class="flex-row items-center gap-1 shrink-0">
          <View testID="candidate-visual-jump-post">
            <Action variant="ghost" size="sm" compact={!r.mobile} centered touch={r.mobile}
              label={posts().length===1 && latestPost()?`查看 #${latestPost()!.id}`:'查看原帖'}
              hint="在公告板定位视觉证据原帖"
              onPress={jumpToLatestPost}/>
          </View>
          <If when={canRework()}>
            <View testID="candidate-visual-rework">
              <Action variant="tonal" size="sm" compact={!r.mobile} centered touch={r.mobile}
                leadingIcon="quote" label="带图返修"
                hint="带原帖说明与视觉截图填入对话输入栏"
                busy={reworkBusy()} busyLabel="准备中"
                disabled={reworkDisabled()}
                onPress={startRework}/>
            </View>
          </If>
        </View>
      </View>

      <View testID="candidate-visual-strip" class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
        <Each of={visibleItems()} key={entry=>entry.key}>{(entry,idx)=>
          <EvidenceThumbTile
            item={entry}
            index={idx}
            size={thumbSize}
            showPostTag={()=>posts().length>1}
            overflow={()=>idx()===visibleItems().length-1?overflowCount():0}
            repo={r}
            onPress={openLightbox}
          />
        }</Each>
      </View>

      <If when={latestPost()}>{post=>
        <Button testID="candidate-visual-caption"
          accessibilityLabel={`查看原帖 #${post().id} ${latestAuthor()}`}
          tooltip={tooltip(captionText())}
          onPress={jumpToLatestPost}
          class={'flex-row items-center gap-1 rounded-md hover:bg-muted/60 active:bg-muted px-1 py-1 '+focusRingClass}
          style={{minWidth:0,minHeight:r.mobile?mobileControlMetrics.sm.minHeight:controlMetrics.sm.minHeight,alignSelf:'flex-start',maxWidth:'100%',...pressTransition()}}>
          <Text class={captionClass}
            style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis',paddingRight:space.xs}}>
            {captionText()}
          </Text>
          <View style={{flexShrink:0}}><Glyph name="chevronRight" size={11} tone="muted" animate={false}/></View>
        </Button>
      }</If>
    </View>
  </If>;
}
