import {computed,effect,Image,inputModality,linkedSignal,signal,Text,untracked,View,type ViewRef,type ViewStyle} from 'nsh';
import {Button,Slider} from 'nsh/base';
import {Action,Glyph,Spinner,color,controlMetrics,createDelayedReveal,focusRingClass,layoutSpace,mobileControlMetrics,mobileTouchSize,pressScale,pressTransition,radius,softShadow,space,tabular,typeClass,typeScale} from '../../shared/ui';
import type {MessagePreviewScope,RepoMessage,RepoMessageAttachment,RepoStore} from '../store/repoStore';
import {
  buildMessageImagePreviewRequest,buildMessageMediaModels,buildMessageMediaPreviewRequest,
  createAudioPlaybackController,isMessageImageAttachment,partitionMessageAttachments,
  type MessageMediaCardModel,type OpenPreviewFn
} from '../store/mediaPlayback';

export {isMessageImageAttachment,partitionMessageAttachments};

export const MEDIA_GRID_OUTER_RADIUS=12;
export const MEDIA_GRID_INNER_RADIUS=3;
export const MEDIA_GRID_GAP=space.xs;
export const MEDIA_GRID_MAX_VISIBLE=9;

export type ImageDimensions={width:number;height:number};
export type TileCornerRadii={
  borderTopLeftRadius:number;
  borderTopRightRadius:number;
  borderBottomLeftRadius:number;
  borderBottomRightRadius:number;
};
export type MediaTileLayout={
  key:string;
  index:number;
  item:RepoMessageAttachment;
  width:number;
  height:number;
  corners:TileCornerRadii;
  overflow:number;
  single:boolean;
};
export type MediaGridLayout=
  | {kind:'single';width:number;height:number;tile:MediaTileLayout}
  | {kind:'mosaic3';width:number;height:number;lead:MediaTileLayout;side:[MediaTileLayout,MediaTileLayout]}
  | {kind:'rows';width:number;height:number;rows:{key:string;tiles:MediaTileLayout[]}[]};

function tileKey(path:string,index:number):string{
  return `${path}\u0000${index}`;
}

function makeCorners(tl:boolean,tr:boolean,bl:boolean,br:boolean):TileCornerRadii{
  return {
    borderTopLeftRadius:tl?MEDIA_GRID_OUTER_RADIUS:MEDIA_GRID_INNER_RADIUS,
    borderTopRightRadius:tr?MEDIA_GRID_OUTER_RADIUS:MEDIA_GRID_INNER_RADIUS,
    borderBottomLeftRadius:bl?MEDIA_GRID_OUTER_RADIUS:MEDIA_GRID_INNER_RADIUS,
    borderBottomRightRadius:br?MEDIA_GRID_OUTER_RADIUS:MEDIA_GRID_INNER_RADIUS
  };
}

export function mediaTileBorderColor(_scheme?:'light'|'dark'):string{
  return color.mediaTileBorder;
}

function mediaTileSurfaceColor(outgoing:boolean,_scheme?:'light'|'dark'):string{
  return outgoing?color.mediaTileSurface:color.source;
}

function overflowScrimColor(_scheme?:'light'|'dark'):string{
  return color.mediaOverflowScrim;
}

function fileCapsuleStyle(outgoing:boolean,_scheme?:'light'|'dark'):ViewStyle{
  return {
    maxWidth:'100%',
    minWidth:0,
    minHeight:26,
    paddingHorizontal:space.sm,
    paddingVertical:space.xs,
    borderRadius:radius.md,
    borderWidth:1,
    borderColor:outgoing?color.codeBlockBorder:color.mediaTileBorder,
    backgroundColor:outgoing?color.codeBlockSurface:color.source
  };
}

export function fitSingleImageSize(
  _natural:ImageDimensions|undefined,
  availableWidth:number,
  compact:boolean,
  outgoing=false
):ImageDimensions{
  const maxSide=outgoing?(compact?140:148):(compact?180:200);
  const side=Math.max(1,Math.min(maxSide,Math.floor(availableWidth)));
  return {width:side,height:side};
}

function mediaGridGap(outgoing:boolean):number{
  return outgoing?2:MEDIA_GRID_GAP;
}

function resolveGridMaxWidth(availableWidth:number,compact:boolean,mobile:boolean,outgoing:boolean):number{
  if(outgoing)return Math.max(10,Math.min(220,Math.floor(availableWidth)));
  const safeAvail=Math.max(156,Math.floor(availableWidth));
  const cap=mobile && compact?300:compact?320:356;
  return Math.max(156,Math.min(safeAvail,cap));
}

export function computeMediaGridLayout(
  images:readonly RepoMessageAttachment[],
  availableWidth:number,
  options:{compact:boolean;mobile:boolean;outgoing?:boolean;singleNaturalSize?:ImageDimensions}
):MediaGridLayout|null{
  const total=images.length;
  if(total===0)return null;
  const {compact,mobile,outgoing=false}=options;
  const gap=mediaGridGap(outgoing);

  if(total===1){
    const size=fitSingleImageSize(undefined,availableWidth,compact,outgoing);
    const item=images[0];
    return {
      kind:'single',
      width:size.width,
      height:size.height,
      tile:{
        key:tileKey(item.path,0),
        index:0,
        item,
        width:size.width,
        height:size.height,
        corners:makeCorners(true,true,true,true),
        overflow:0,
        single:true
      }
    };
  }

  const gridMax=resolveGridMaxWidth(availableWidth,compact,mobile,outgoing);

  if(total===2){
    const colW=Math.floor((gridMax-gap)/2);
    const tileH=Math.min(colW,compact?148:160);
    const width=colW*2+gap;
    return {
      kind:'rows',
      width,
      height:tileH,
      rows:[{
        key:'row-0',
        tiles:[
          {key:tileKey(images[0].path,0),index:0,item:images[0],width:colW,height:tileH,corners:makeCorners(true,false,true,false),overflow:0,single:false},
          {key:tileKey(images[1].path,1),index:1,item:images[1],width:colW,height:tileH,corners:makeCorners(false,true,false,true),overflow:0,single:false}
        ]
      }]
    };
  }

  if(total===3){
    const rightW=Math.floor((gridMax-gap)*0.38);
    const leftW=gridMax-gap-rightW;
    const smallH=Math.min(rightW,compact?114:122);
    const heroH=smallH*2+gap;
    const width=leftW+gap+rightW;
    return {
      kind:'mosaic3',
      width,
      height:heroH,
      lead:{
        key:tileKey(images[0].path,0),
        index:0,
        item:images[0],
        width:leftW,
        height:heroH,
        corners:makeCorners(true,false,true,false),
        overflow:0,
        single:false
      },
      side:[
        {
          key:tileKey(images[1].path,1),
          index:1,
          item:images[1],
          width:rightW,
          height:smallH,
          corners:makeCorners(false,true,false,false),
          overflow:0,
          single:false
        },
        {
          key:tileKey(images[2].path,2),
          index:2,
          item:images[2],
          width:rightW,
          height:smallH,
          corners:makeCorners(false,false,false,true),
          overflow:0,
          single:false
        }
      ]
    };
  }

  if(total===4){
    const colW=Math.floor((gridMax-gap)/2);
    const tileH=Math.min(colW,compact?136:148);
    const width=colW*2+gap;
    const height=tileH*2+gap;
    return {
      kind:'rows',
      width,
      height,
      rows:[
        {
          key:'row-0',
          tiles:[
            {key:tileKey(images[0].path,0),index:0,item:images[0],width:colW,height:tileH,corners:makeCorners(true,false,false,false),overflow:0,single:false},
            {key:tileKey(images[1].path,1),index:1,item:images[1],width:colW,height:tileH,corners:makeCorners(false,true,false,false),overflow:0,single:false}
          ]
        },
        {
          key:'row-1',
          tiles:[
            {key:tileKey(images[2].path,2),index:2,item:images[2],width:colW,height:tileH,corners:makeCorners(false,false,true,false),overflow:0,single:false},
            {key:tileKey(images[3].path,3),index:3,item:images[3],width:colW,height:tileH,corners:makeCorners(false,false,false,true),overflow:0,single:false}
          ]
        }
      ]
    };
  }

  if(total===5){
    // Force even 3-column cell width so the 2-column top row splits the total width evenly.
    const rawCell3=Math.floor((gridMax-gap*2)/3);
    const cell3W=rawCell3-(rawCell3%2);
    const width=cell3W*3+gap*2;
    const topW=(width-gap)/2;
    const topH=Math.min(topW,Math.round(cell3W*1.24));
    const bottomH=cell3W;
    return {
      kind:'rows',
      width,
      height:topH+gap+bottomH,
      rows:[
        {
          key:'row-0',
          tiles:[
            {key:tileKey(images[0].path,0),index:0,item:images[0],width:topW,height:topH,corners:makeCorners(true,false,false,false),overflow:0,single:false},
            {key:tileKey(images[1].path,1),index:1,item:images[1],width:topW,height:topH,corners:makeCorners(false,true,false,false),overflow:0,single:false}
          ]
        },
        {
          key:'row-1',
          tiles:[
            {key:tileKey(images[2].path,2),index:2,item:images[2],width:cell3W,height:bottomH,corners:makeCorners(false,false,true,false),overflow:0,single:false},
            {key:tileKey(images[3].path,3),index:3,item:images[3],width:cell3W,height:bottomH,corners:makeCorners(false,false,false,false),overflow:0,single:false},
            {key:tileKey(images[4].path,4),index:4,item:images[4],width:cell3W,height:bottomH,corners:makeCorners(false,false,false,true),overflow:0,single:false}
          ]
        }
      ]
    };
  }

  const visible=images.slice(0,MEDIA_GRID_MAX_VISIBLE);
  const overflowCount=Math.max(0,total-MEDIA_GRID_MAX_VISIBLE);
  const cellW=Math.floor((gridMax-gap*2)/3);
  const width=cellW*3+gap*2;
  const rowSlices:RepoMessageAttachment[][]=[];
  for(let i=0;i<visible.length;i+=3){
    rowSlices.push(visible.slice(i,i+3));
  }
  const rows=rowSlices.map((slice,rowIndex)=>{
    const isFirstRow=rowIndex===0;
    const isLastRow=rowIndex===rowSlices.length-1;
    const shorterRowBelow=!isLastRow && rowSlices[rowIndex+1].length<slice.length;
    return {
      key:'row-'+rowIndex,
      tiles:slice.map((item,colIndex)=>{
        const index=rowIndex*3+colIndex;
        const isFirstCol=colIndex===0;
        const isLastInRow=colIndex===slice.length-1;
        const blExposed=isFirstCol && (isLastRow || (outgoing && shorterRowBelow));
        const brExposed=isLastInRow && (isLastRow || (!outgoing && shorterRowBelow));
        const overflow=index===MEDIA_GRID_MAX_VISIBLE-1?overflowCount:0;
        return {
          key:tileKey(item.path,index),
          index,
          item,
          width:cellW,
          height:cellW,
          corners:makeCorners(isFirstRow && isFirstCol,isFirstRow && isLastInRow,blExposed,brExposed),
          overflow,
          single:false
        };
      })
    };
  });
  const height=rows.length*cellW+(rows.length-1)*gap;
  return {kind:'rows',width,height,rows};
}

function MediaTile(p:{
  tile:()=>MediaTileLayout;
  messageKey:()=>string;
  repo:RepoStore;
  saved:()=>boolean;
  outgoing:()=>boolean;
  onPress:(index:number)=>void;
  onLongPress?:()=>void;
}){
  const src=()=>{
    const path=p.tile().item.path;
    return p.repo.messagePreviews()[path]??p.repo.imagePreviews()[path];
  };
  const failed=linkedSignal(()=>{
    void src();
    return false;
  });
  effect(()=>{
    const path=p.tile().item.path;
    if(p.repo.disconnected() || (!p.saved() && untracked(p.repo.imagePreviews)[path]))return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled)return;
      if(!untracked(p.repo.disconnected) && (untracked(p.saved) || !untracked(p.repo.imagePreviews)[path])){
        p.repo.loadMessagePreview(path);
      }
    });
    return ()=>{cancelled=true;};
  });
  const usableSrc=()=>failed()?undefined:src();
  const loading=()=>p.repo.messagePreviewLoading(p.tile().item.path);
  const showSpinner=createDelayedReveal(loading);
  const compactTile=()=>p.tile().width<110 || p.tile().height<96;
  const fallbackLabel=()=>{
    const name=p.tile().item.name;
    if(loading())return name;
    return p.saved()?name+' (图片不可用)':name;
  };
  const showOverflow=()=>p.tile().overflow>0;
  let button:ViewRef|undefined;
  const focused=signal(false);
  effect(()=>{
    // TODO(longbridge/nsh): a pointer click on blank space can leave a closed dialog's restored keyboard focus on this tile.
    if(p.repo.mobile || !focused() || inputModality()!=='pointer')return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled)return;
      if(!p.repo.mobile && untracked(focused) && untracked(inputModality)==='pointer'){
        button?.blur();
      }
    });
    return ()=>{cancelled=true;};
  });

  // TODO(longbridge/nsh): nsh/base ButtonProps lacks onLongPress; keep View role="button" with focusable until Button supports onLongPress.
  const tileId=()=>p.messageKey()?p.messageKey()+'-'+p.tile().index:String(p.tile().index);
  return <View
    ref={view=>{button=view;}}
    role="button"
    focusable
    testID={'message-media-tile-'+tileId()}
    accessibilityLabel={'查看截图 '+p.tile().item.name}
    accessibilityState={{busy:loading() && !usableSrc()}}
    accessibilityHint={showOverflow()?`另有 ${p.tile().overflow} 张，查看全部`:undefined}
    onFocus={()=>focused.set(true)}
    onBlur={()=>focused.set(false)}
    onPress={()=>p.onPress(p.tile().index)}
    onLongPress={p.onLongPress}
    class={'items-center justify-center overflow-hidden '+focusRingClass}
    activeStyle={pressScale()}
    style={{
      position:'relative',
      width:p.tile().width,
      height:p.tile().height,
      ...p.tile().corners,
      borderWidth:1,
      borderColor:mediaTileBorderColor(),
      backgroundColor:mediaTileSurfaceColor(p.outgoing()),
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
          <If when={showSpinner()}>
            <Spinner size={compactTile()?14:20} intensity={compactTile()?'subtle':'strong'} tone="muted"/>
          </If>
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
        testID={'message-media-overflow-'+tileId()}
        class="items-center justify-center"
        style={{
          position:'absolute',
          top:0,
          right:0,
          bottom:0,
          left:0,
          backgroundColor:overflowScrimColor(),
          pointerEvents:'none'
        }}>
        <Text style={{
          color:color.mediaOverlayInk,
          ...(compactTile()?typeScale.title:typeScale.display),
          fontWeight:600,
          ...tabular
        }}>
          {'+'+p.tile().overflow}
        </Text>
      </View>
    </If>
  </View>;
}

function MessageVideoCard(p:{
  model:()=>MessageMediaCardModel;
  messageKey:()=>string;
  outgoing:()=>boolean;
  compact:()=>boolean;
  maxWidth:()=>number;
  onPress:(index:number)=>void;
  onLongPress?:()=>void;
}){
  const cardId=()=>p.messageKey()?p.messageKey()+'-'+p.model().index:String(p.model().index);
  const cardWidth=()=>{
    const avail=Math.max(1,Math.floor(p.maxWidth()));
    const cap=p.outgoing()?(p.compact()?236:256):(p.compact()?268:296);
    return Math.min(avail,cap);
  };
  const posterHeight=()=>p.compact()?112:124;

  return <View
    role="button"
    focusable
    testID={'message-video-card-'+cardId()}
    accessibilityLabel={p.model().accessibilityLabel}
    onPress={()=>p.onPress(p.model().index)}
    onLongPress={p.onLongPress}
    class={'overflow-hidden '+focusRingClass}
    activeStyle={pressScale()}
    style={{
      width:cardWidth(),
      maxWidth:'100%',
      borderRadius:MEDIA_GRID_OUTER_RADIUS,
      borderWidth:1,
      borderColor:p.outgoing()?color.codeBlockBorder:mediaTileBorderColor(),
      backgroundColor:p.outgoing()?color.codeBlockSurface:color.source,
      boxShadow:softShadow(),
      ...pressTransition()
    }}>
    <View class="w-full items-center justify-center relative"
      style={{height:posterHeight(),backgroundColor:color.mediaBackdrop}}>
      <View class="flex-row items-center gap-1 px-2 py-1 rounded-full"
        style={{
          position:'absolute',
          top:space.sm,
          left:space.sm,
          backgroundColor:color.mediaOverlayControl,
          pointerEvents:'none'
        }}>
        <Glyph name="video" size={12} tone="overlay" animate={false}/>
        <Text style={{color:color.mediaOverlayInk,...typeScale.micro,fontWeight:600,...tabular}}>
          {p.model().extLabel}
        </Text>
      </View>
      <View class="items-center justify-center rounded-full"
        style={{
          width:44,
          height:44,
          backgroundColor:color.mediaOverlayControl,
          borderWidth:1,
          borderColor:color.mediaOverlayBorder,
          pointerEvents:'none'
        }}>
        <Glyph name="play" size={18} tone="overlay" animate={false}/>
      </View>
    </View>
    <View class={`flex-row items-center gap-2 ${layoutSpace.rowPad}`} style={{minWidth:0}}>
      <Text class={`flex-1 ${typeClass.caption} font-medium text-foreground`}
        style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
        {p.model().name}
      </Text>
      <If when={p.model().metaLabel}>
        <Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,flexShrink:0}}>
          {p.model().metaLabel}
        </Text>
      </If>
    </View>
  </View>;
}

function MessageAudioCard(p:{
  model:()=>MessageMediaCardModel;
  messageKey:()=>string;
  repo:RepoStore;
  scope:()=>MessagePreviewScope|undefined;
  outgoing:()=>boolean;
  compact:()=>boolean;
  maxWidth:()=>number;
  onLongPress?:()=>void;
}){
  const ctrl=createAudioPlaybackController({
    repo:()=>p.repo,
    path:()=>p.model().item.path,
    name:()=>p.model().name,
    scope:p.scope
  });
  const cardId=()=>p.messageKey()?p.messageKey()+'-'+p.model().index:String(p.model().index);
  const cardWidth=()=>{
    const avail=Math.max(1,Math.floor(p.maxWidth()));
    const cap=p.outgoing()?(p.compact()?264:296):(p.compact()?292:328);
    return Math.min(avail,cap);
  };
  const btnSize=()=>p.repo.mobile?mobileControlMetrics.md.minHeight:controlMetrics.md.minHeight;
  const toggleHitSlop=()=>{
    const touch=mobileTouchSize();
    if(!touch)return {top:3,bottom:3,left:3,right:3};
    const pad=Math.max(4,Math.ceil((touch-btnSize())/2));
    return {top:pad,bottom:pad,left:pad,right:pad};
  };
  const showSpinner=()=>ctrl.isLoading() || ctrl.isBuffering();

  return <View
    testID={'message-audio-card-'+cardId()}
    onLongPress={p.onLongPress}
    style={{
      width:cardWidth(),
      maxWidth:'100%',
      minWidth:0,
      paddingHorizontal:space.md,
      paddingVertical:space.sm,
      gap:space.xs,
      borderRadius:MEDIA_GRID_OUTER_RADIUS,
      borderWidth:1,
      borderColor:p.outgoing()?color.codeBlockBorder:mediaTileBorderColor(),
      backgroundColor:p.outgoing()?color.codeBlockSurface:color.source
    }}>
    <View class="flex-row items-center gap-2" style={{minWidth:0}}>
      <Button
        testID={'message-audio-toggle-'+cardId()}
        accessibilityLabel={ctrl.toggleAccessibilityLabel()}
        busy={ctrl.isLoading()}
        hitSlop={toggleHitSlop()}
        onPress={ctrl.togglePlay}
        class={'items-center justify-center rounded-full '+focusRingClass}
        classList={{
          'bg-action hover:bg-action-hover active:bg-action-active':ctrl.isPlaying(),
          'bg-action-soft hover:bg-action-soft-hover active:bg-action-soft-active':!ctrl.isPlaying()
        }}
        activeStyle={pressScale(true)}
        style={{width:btnSize(),height:btnSize(),flexShrink:0,...pressTransition(true)}}>
        <If when={showSpinner()} else={
          <Glyph name={ctrl.toggleIcon()} size={14} tone={ctrl.isPlaying()?'action':'action-soft'} animate={false}/>
        }>
          <Spinner size={14} tone={ctrl.isPlaying()?'action':'action-soft'}/>
        </If>
      </Button>
      <View class="flex-1" style={{minWidth:0}}>
        <View class="flex-row items-center gap-1" style={{minWidth:0}}>
          <View style={{flexShrink:0}}>
            <Glyph name="audio" size={12} tone="muted" animate={false}/>
          </View>
          <Text class={`flex-1 ${typeClass.caption} font-medium text-foreground`}
            style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {p.model().name}
          </Text>
        </View>
        <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
          <Text class={`${typeClass.micro} text-muted-foreground`}
            style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
            {ctrl.statusCaption() || p.model().metaLabel}
          </Text>
          <Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,flexShrink:0}}>
            {ctrl.timeLabel()}
          </Text>
        </View>
      </View>
    </View>
    <Slider
      testID={'message-audio-slider-'+cardId()}
      value={ctrl.sliderValue()}
      min={0}
      max={ctrl.sliderMax()}
      step={0}
      disabled={!ctrl.canSeek()}
      accessibilityLabel={'调整音频进度 '+p.model().name}
      onChange={e=>ctrl.onSeekChange(e.value)}
      onChangeEnd={e=>ctrl.onSeekEnd(e.value)}
      class="w-full"
      trackClass={p.compact()?'h-7 justify-center':'h-5 justify-center'}
      trackStyle={mobileTouchSize()?{minHeight:mobileTouchSize()}:undefined}
      indicatorClass="h-1 rounded-full bg-muted-foreground/20"
      rangeClass="rounded-full bg-primary"
      thumbClass={'rounded-full bg-primary '+(p.compact()?'w-3.5 h-3.5 ':'w-3 h-3 ')+'disabled:opacity-0 '+focusRingClass}
    />
    <If when={ctrl.isError() || ctrl.isUnavailable()}>
      <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
        <Text
          accessibilityLiveRegion="polite"
          class={`flex-1 ${typeClass.caption} ${ctrl.isError()?'text-destructive':'text-muted-foreground'}`}
          style={{minWidth:0}}>
          {ctrl.errorMessage()}
        </Text>
        <If when={ctrl.isError()}>
          <Action variant="ghost" size={p.repo.mobile?'md':'sm'} compact={!p.repo.mobile} centered touch={p.repo.mobile} label="重试" onPress={ctrl.retry}/>
        </If>
      </View>
    </If>
  </View>;
}

/** Renders a message's image grid, video cards, inline audio players, and non-media file pills. */
export function MessageAttachments(p:{
  repo:RepoStore;
  message:()=>RepoMessage;
  outgoing:()=>boolean;
  compact:()=>boolean;
  availableWidth:()=>number;
  onPreview:OpenPreviewFn;
  onLongPress?:()=>void;
}){
  const attachments=computed(()=>p.repo.messageAttachments(p.message()));
  const partitioned=computed(()=>partitionMessageAttachments(attachments()));
  const images=computed(()=>partitioned().images);
  const videoModels=computed(()=>buildMessageMediaModels(partitioned().videos,'video'));
  const audioModels=computed(()=>buildMessageMediaModels(partitioned().audios,'audio'));
  const fileEntries=computed(()=>partitioned().files.map((item,index)=>({key:tileKey(item.path,index),item})));
  const messageScope=computed<MessagePreviewScope|undefined>(()=>{
    const req=p.message().requirement;
    return req?{requirement:req}:undefined;
  });

  const gridLayout=computed(()=>computeMediaGridLayout(images(),p.availableWidth(),{
    compact:p.compact(),
    mobile:p.repo.mobile,
    outgoing:p.outgoing()
  }));
  const gridGap=()=>mediaGridGap(p.outgoing());

  const saved=()=>p.message().id!=null;
  const messageKey=()=>String(p.message().id??p.message().clientId??'');
  const idSuffix=()=>messageKey()?'-'+messageKey():'';
  const hasBody=()=>!!p.message().content;
  const hasAttachments=()=>images().length>0 || videoModels().length>0 || audioModels().length>0 || fileEntries().length>0;
  const topGap=()=>hasBody()?(p.outgoing()?space.sm:space.xs):0;

  function openMessageImagePreview(index:number){
    const req=buildMessageImagePreviewRequest(images(),index,p.repo.messagePreviews(),p.repo.imagePreviews());
    if(req)p.onPreview(req.images,req.initialIndex);
  }

  function openMessageVideoPreview(index:number){
    const req=buildMessageMediaPreviewRequest(partitioned().videos,index,'video',messageScope());
    if(req)p.onPreview(req.images,req.initialIndex);
  }

  return <If when={hasAttachments()}>
    <View
      testID={'message-attachments'+idSuffix()}
      class="items-start"
      style={{
        marginTop:topGap(),
        gap:space.sm,
        maxWidth:'100%',
        minWidth:0
      }}>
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
          return <View
            testID={'message-media-grid'+idSuffix()}
            style={{
              alignSelf:p.outgoing()?'flex-end':'flex-start',
              width:layout().width,
              maxWidth:'100%',
              borderRadius:MEDIA_GRID_OUTER_RADIUS
            }}>
            <If when={isSingle()} else={
              <If when={isMosaic3()} else={
                <View style={{gap:gridGap(),width:layout().width,maxWidth:'100%'}}>
                  <Each of={rowsList()} key={row=>row.key}>{row=>
                    <View class="flex-row" style={{gap:gridGap(),justifyContent:p.outgoing()?'flex-end':'flex-start',width:layout().width,maxWidth:'100%'}}>
                      <Each of={row().tiles} key={t=>t.key}>{tile=>
                        <MediaTile
                          tile={tile}
                          messageKey={messageKey}
                          repo={p.repo}
                          saved={saved}
                          outgoing={p.outgoing}
                          onPress={openMessageImagePreview}
                          onLongPress={p.onLongPress}
                        />
                      }</Each>
                    </View>
                  }</Each>
                </View>
              }>
                <View class="flex-row" style={{gap:gridGap(),width:layout().width,maxWidth:'100%'}}>
                  <Each of={leadList()} key={t=>t.key}>{tile=>
                    <MediaTile
                      tile={tile}
                      messageKey={messageKey}
                      repo={p.repo}
                      saved={saved}
                      outgoing={p.outgoing}
                      onPress={openMessageImagePreview}
                      onLongPress={p.onLongPress}
                    />
                  }</Each>
                  <View style={{gap:gridGap(),width:sideWidth()}}>
                    <Each of={sideList()} key={t=>t.key}>{tile=>
                      <MediaTile
                        tile={tile}
                        messageKey={messageKey}
                        repo={p.repo}
                        saved={saved}
                        outgoing={p.outgoing}
                        onPress={openMessageImagePreview}
                        onLongPress={p.onLongPress}
                      />
                    }</Each>
                  </View>
                </View>
              </If>
            }>
              <Each of={singleList()} key={t=>t.key}>{tile=>
                <MediaTile
                  tile={tile}
                  messageKey={messageKey}
                  repo={p.repo}
                  saved={saved}
                  outgoing={p.outgoing}
                  onPress={openMessageImagePreview}
                  onLongPress={p.onLongPress}
                />
              }</Each>
            </If>
          </View>;
        }}
      </If>
      <If when={videoModels().length>0}>
        <View
          testID={'message-video-attachments'+idSuffix()}
          class="flex-row flex-wrap items-start gap-2"
          style={{
            alignSelf:p.outgoing()?'flex-end':'flex-start',
            justifyContent:p.outgoing()?'flex-end':'flex-start',
            maxWidth:'100%',
            minWidth:0
          }}>
          <Each of={videoModels()} key={entry=>entry.key}>{entry=>
            <MessageVideoCard
              model={entry}
              messageKey={messageKey}
              outgoing={p.outgoing}
              compact={p.compact}
              maxWidth={p.availableWidth}
              onPress={openMessageVideoPreview}
              onLongPress={p.onLongPress}
            />
          }</Each>
        </View>
      </If>
      <If when={audioModels().length>0}>
        <View
          testID={'message-audio-attachments'+idSuffix()}
          style={{
            alignSelf:p.outgoing()?'flex-end':'flex-start',
            gap:space.sm,
            maxWidth:'100%',
            minWidth:0
          }}>
          <Each of={audioModels()} key={entry=>entry.key}>{entry=>
            <MessageAudioCard
              model={entry}
              messageKey={messageKey}
              repo={p.repo}
              scope={messageScope}
              outgoing={p.outgoing}
              compact={p.compact}
              maxWidth={p.availableWidth}
              onLongPress={p.onLongPress}
            />
          }</Each>
        </View>
      </If>
      <If when={fileEntries().length>0}>
        <View
          testID={'message-file-attachments'+idSuffix()}
          class="flex-row flex-wrap items-center gap-2"
          style={{maxWidth:'100%',minWidth:0}}>
          <Each of={fileEntries()} key={entry=>entry.key}>{(entry,index)=>
            <View testID={'message-file-chip'+idSuffix()+'-'+index()} class="flex-row items-center gap-1" style={fileCapsuleStyle(p.outgoing())}>
              <View style={{flexShrink:0}}>
                <Glyph name="file" size={13} tone="muted"/>
              </View>
              <Text
                class={`${typeClass.caption} font-medium text-foreground/90`}
                style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                {entry().item.name}
              </Text>
            </View>
          }</Each>
        </View>
      </If>
    </View>
  </If>;
}
