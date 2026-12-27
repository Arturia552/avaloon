import {
  Animated,batch,cleanup,computed,createAnimatedValue,effect,Image,keymap,linkedSignal,reduceMotion,safeArea,signal,Text,untracked,Video,View,windowSize,
  type CompositeAnimation,type GestureResponderEvent,type PressEvent
} from 'nsh';
import {Button,Dialog,Slider} from 'nsh/base';
import {
  canonicalAttachmentPath,messagePreviewCacheKey,resolveMessagePreviewScope,
  type MessagePreviewScope,type RepoStore
} from '../store/repoStore';
import {
  createDialogMediaController,isMediaPreviewRequest,previewItemScope,
  type AudioPlaybackController,type DialogMediaController,type OpenPreviewFn,type PreviewImage,type PreviewItemKind,type PreviewRequest
} from '../store/mediaPlayback';
import {isInlineImageDataUrl,isRelativePathLike} from '../markdownLinks';
import {releasePreviewUrl} from '../../shared/chat';
import {Action,AppDialog,Glyph,Spinner,StatusHint,captionClass,chatType,color,dialogStyles,focusRingClass,layoutSpace,mobileTouchSize,pressScale,pressTransition,space,spring,tabular,typeClass,typeScale,withAlpha} from '../../shared/ui';

export type {OpenPreviewFn,PreviewImage,PreviewItemKind,PreviewRequest};

const MIN_SCALE=1;
const MAX_SCALE=4;
const DOUBLE_TAP_SCALE=2.5;
const DOUBLE_TAP_DELAY=280;
const DOUBLE_TAP_MAX_DIST=44;
const TAP_MAX_MOVE=10;
const DRAG_SLOP=8;
const PAGE_GAP=space.lg;

function previewImageScope(img:PreviewImage|null|undefined):MessagePreviewScope|undefined{
  return previewItemScope(img);
}

export function resolveThumbnail(repo:RepoStore,img:PreviewImage|null|undefined):string|undefined{
  if(!img)return undefined;
  if(isInlineImageDataUrl(img.path))return img.path;
  if(isRelativePathLike(img.path)){
    const scope=previewImageScope(img);
    const cached=typeof repo.messagePreview==='function'
      ? repo.messagePreview(img.path,scope)
      : repo.messagePreviews()[messagePreviewCacheKey(
          img.path,
          resolveMessagePreviewScope(scope,repo.activeRepo?.()??'',repo.requirement?.()??'')
        )];
    return cached ?? img.thumbnail;
  }
  const canonical=canonicalAttachmentPath(img.path);
  return repo.messagePreviews()[img.path]
    ?? repo.messagePreviews()[canonical]
    ?? repo.imagePreviews()[img.path]
    ?? repo.imagePreviews()[canonical]
    ?? repo.boardAttachments.previews()[canonical]
    ?? img.thumbnail;
}

export function isSharedPreviewUrl(repo:RepoStore,img:PreviewImage|null|undefined,src:string):boolean{
  if(!img)return false;
  if(img.thumbnail===src || img.path===src)return true;
  if(isRelativePathLike(img.path)){
    const scope=previewImageScope(img);
    const cached=typeof repo.messagePreview==='function'
      ? untracked(()=>repo.messagePreview(img.path,scope))
      : untracked(repo.messagePreviews)[messagePreviewCacheKey(
          img.path,
          resolveMessagePreviewScope(
            scope,
            repo.activeRepo?untracked(repo.activeRepo):'',
            repo.requirement?untracked(repo.requirement):''
          )
        )];
    return cached===src;
  }
  const canonical=canonicalAttachmentPath(img.path);
  if(untracked(repo.imagePreviews)[img.path]===src || untracked(repo.imagePreviews)[canonical]===src)return true;
  if(untracked(repo.messagePreviews)[img.path]===src || untracked(repo.messagePreviews)[canonical]===src)return true;
  if(untracked(repo.boardAttachments.previews)[canonical]===src)return true;
  return false;
}

function createFullImageLoader(
  repo:()=>RepoStore,
  currentImage:()=>PreviewImage|null,
  reloadTick:()=>number
){
  const full=linkedSignal<string|null|undefined>(()=>{
    void currentImage();
    void reloadTick();
    return undefined;
  });
  let activeController:AbortController|null=null;
  let ownedBlobUrl:string|null=null;
  let disposed=false;

  function releaseOwned(target?:string|null){
    if(!ownedBlobUrl)return;
    if(target!==undefined && ownedBlobUrl!==target)return;
    const url=ownedBlobUrl;
    ownedBlobUrl=null;
    releasePreviewUrl(url);
  }

  effect(()=>{
    const current=currentImage();
    const r=repo();
    void reloadTick();
    releaseOwned();
    if(!current)return;
    const controller=new AbortController();
    activeController=controller;
    const scope=previewImageScope(current);
    void r.loadFullImagePreview(current.path,controller.signal,scope).catch(()=>null).then(src=>{
      const resolved=src || null;
      const isOwned=Boolean(resolved?.startsWith('blob:') && !isSharedPreviewUrl(r,current,resolved));
      if(disposed || controller.signal.aborted){
        if(isOwned)releasePreviewUrl(resolved);
        return;
      }
      releaseOwned();
      if(isOwned && resolved)ownedBlobUrl=resolved;
      full.set(resolved);
    });
    return ()=>{
      if(activeController===controller)activeController=null;
      controller.abort();
      releaseOwned();
    };
  });

  cleanup(()=>{
    disposed=true;
    activeController?.abort();
    activeController=null;
    releaseOwned();
  });

  function onError(failedSrc:string){
    releaseOwned(failedSrc);
    if(untracked(full)===failedSrc){
      activeController?.abort();
      activeController=null;
      full.set(null);
    }
  }

  return {full,onError};
}

function rubberBand(excess:number,factor=0.25):number{
  return excess*factor;
}

function DesktopAttachmentPreviewDialog(p:{
  request:()=>PreviewRequest|null;
  repo:RepoStore;
  onClose:()=>void;
}){
  const images=computed(()=>p.request()?.images??[]);
  const activeIndex=linkedSignal(()=>{
    const req=p.request();
    if(!req || !req.images.length)return 0;
    return Math.max(0,Math.min(req.images.length-1,req.initialIndex));
  });
  const image=computed(()=>{
    const list=images();
    if(!list.length)return null;
    const idx=Math.max(0,Math.min(list.length-1,activeIndex()));
    return list[idx]??null;
  });
  const reloadTick=signal(0);
  const {full,onError:handleFullImageError}=createFullImageLoader(()=>p.repo,image,reloadTick);
  const hasMultiple=()=>images().length>1;
  const canPrev=()=>activeIndex()>0;
  const canNext=()=>activeIndex()+1<images().length;
  function step(delta:number){
    const list=untracked(images);
    if(list.length<=1)return;
    const next=Math.max(0,Math.min(list.length-1,untracked(activeIndex)+delta));
    if(next!==untracked(activeIndex))activeIndex.set(next);
  }
  effect(()=>{
    if(!image() || images().length<=1)return;
    return keymap.bind({
      left:()=>step(-1),
      right:()=>step(1)
    },{when:'always'});
  });
  const width=()=>Math.min(860,Math.max(1,windowSize().width-80));
  const height=()=>Math.min(560,Math.max(1,windowSize().height*0.8-100));
  return <AppDialog open={!!image()} accessibilityLabel={image()?.name||'图片预览'} padding={space.xl}
    onOpenChange={e=>{if(!e.open)p.onClose();}}
    cardStyle={{maxWidth:Math.min(920,windowSize().width-40),maxHeight:'88%',overflow:'hidden',flexDirection:'column'}}>
    <If when={image()}>
      {img=>{
        const thumb=()=>resolveThumbnail(p.repo,img());
        return <>
          <View style={dialogStyles.header}>
            <If when={hasMultiple()}>
              <View testID="desktop-preview-counter" class="shrink-0 px-2 py-0.5 rounded-md bg-muted/80">
                <Text class="text-muted-foreground" style={{...typeScale.caption,fontWeight:600,...tabular}}>
                  {(activeIndex()+1)+' / '+images().length}
                </Text>
              </View>
            </If>
            <Text role="header" accessibilityLevel={2} class="flex-1 text-foreground"
              style={{...dialogStyles.title,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{img().name}</Text>
            <If when={full()===undefined}>
              <StatusHint label="原图加载中" description={thumb()?'当前显示缩略图':undefined}
                trigger={<View class="p-1"><Spinner size={16} intensity="strong"/></View>}/>
            </If>
            <If when={hasMultiple()}>
              <View class="shrink-0 flex-row items-center gap-1">
                <Action variant="ghost" centered touch={false} icon="back" label="上一张"
                  disabled={!canPrev()} onPress={()=>step(-1)}/>
                <Action variant="ghost" centered touch={false} icon="chevronRight" label="下一张"
                  disabled={!canNext()} onPress={()=>step(1)}/>
              </View>
            </If>
            <Action variant="ghost" centered touch={false} icon="close" label="关闭预览" onPress={p.onClose}/>
          </View>
          <View class="py-3 items-center justify-center bg-secondary/40" style={{...dialogStyles.body,flexShrink:1}}>
            <View class="items-center justify-center" style={{width:width(),maxWidth:'100%',height:height(),flexShrink:1}}>
              <If when={full()} else={
                <If when={thumb()} else={
                  <View class="items-center justify-center gap-2">
                    <If when={full()===undefined} else={<Glyph name="image" size={32} tone="muted"/>}>
                      <Spinner size={24} intensity="strong" tone="muted"/>
                    </If>
                  </View>
                }>{src=><Image testID="preview-dialog-image" src={src()} style={{width:'100%',height:'100%',objectFit:'contain'}}/>}</If>
              }>
                {src=><Image testID="preview-dialog-image" src={src()} placeholder={thumb()}
                  onError={()=>handleFullImageError(src())}
                  style={{width:'100%',height:'100%',objectFit:'contain'}}/>}
              </If>
            </View>
            <If when={full()===null}>
              <View class="flex-row flex-wrap items-center justify-center gap-2">
                <Text accessibilityLiveRegion="polite" class={captionClass} style={dialogStyles.description}>{thumb()?'原图加载失败，仅显示缩略图':'原图加载失败'}</Text>
                <Action variant="ghost" size="sm" touch={false} label="重试" onPress={()=>reloadTick.set(reloadTick()+1)}/>
              </View>
            </If>
          </View>
        </>;
      }}
    </If>
  </AppDialog>;
}

function MobileImagePreviewDialog(p:{
  request:()=>PreviewRequest|null;
  repo:RepoStore;
  onClose:()=>void;
}){
  const images=computed(()=>p.request()?.images??[]);
  const isOpen=computed(()=>images().length>0);
  const activeIndex=linkedSignal(()=>{
    const req=p.request();
    if(!req || !req.images.length)return 0;
    return Math.max(0,Math.min(req.images.length-1,req.initialIndex));
  });
  const chromeVisible=linkedSignal(()=>{void p.request();return true;});
  const reloadTick=signal(0);
  const stageSize=signal({width:windowSize().width,height:windowSize().height});
  const zoomScale=linkedSignal(()=>{void p.request();return MIN_SCALE;});
  const panX=linkedSignal(()=>{void p.request();return 0;});
  const panY=linkedSignal(()=>{void p.request();return 0;});

  const imgScale=createAnimatedValue(MIN_SCALE);
  const imgTx=createAnimatedValue(0);
  const imgTy=createAnimatedValue(0);
  const pagerX=createAnimatedValue(0);
  const dismissX=createAnimatedValue(0);
  const dismissY=createAnimatedValue(0);
  const dismissScale=createAnimatedValue(1);
  const backdropOpacity=createAnimatedValue(1);

  let curScale=MIN_SCALE;
  let curTx=0;
  let curTy=0;
  let curPagerX=0;
  let curDismissX=0;
  let curDismissY=0;
  let naturalSize:{width:number;height:number}|null=null;
  let activeAnim:CompositeAnimation|undefined;
  let pendingTapTimer:ReturnType<typeof setTimeout>|undefined;
  let lastTap:{at:number;x:number;y:number}|null=null;
  let lastTouchTap:{at:number;x:number;y:number}|null=null;

  type GestureMode='idle'|'tap'|'pan'|'swipe'|'dismiss'|'pinch'|'pinch-cooldown';
  let mode:GestureMode='idle';
  let dragStart={x:0,y:0,t:0,tx:0,ty:0};
  let dragLast={x:0,y:0,t:0,vx:0,vy:0};
  let pinchStart={d0:1,midX0:0,midY0:0,scale:1,tx:0,ty:0};
  let maxTapMove=0;

  const currentImage=computed(()=>{
    const list=images();
    if(!list.length)return null;
    const idx=Math.max(0,Math.min(list.length-1,activeIndex()));
    return list[idx]??null;
  });
  const {full,onError:handleFullImageError}=createFullImageLoader(()=>p.repo,currentImage,reloadTick);
  const prevImage=computed(()=>{
    const list=images();
    const idx=activeIndex();
    return idx>0?list[idx-1]??null:null;
  });
  const nextImage=computed(()=>{
    const list=images();
    const idx=activeIndex();
    return idx+1<list.length?list[idx+1]??null:null;
  });

  function stopActiveAnim(){
    activeAnim?.stop();
    activeAnim=undefined;
  }

  function clearTapState(){
    if(pendingTapTimer!==undefined){
      clearTimeout(pendingTapTimer);
      pendingTapTimer=undefined;
    }
    lastTap=null;
  }

  function getStageDims(){
    const s=untracked(stageSize);
    const win=untracked(windowSize);
    const w=s.width>0?s.width:Math.max(1,win.width);
    const h=s.height>0?s.height:Math.max(1,win.height);
    return {w,h};
  }

  function getPanBounds(scale:number){
    const {w,h}=getStageDims();
    if(scale<=MIN_SCALE)return {maxTx:0,maxTy:0};
    let fitW=w;
    let fitH=h;
    if(naturalSize && naturalSize.width>0 && naturalSize.height>0){
      const fitRatio=Math.min(w/naturalSize.width,h/naturalSize.height);
      fitW=naturalSize.width*fitRatio;
      fitH=naturalSize.height*fitRatio;
    }
    return {
      maxTx:Math.max(0,(fitW*scale-w)/2),
      maxTy:Math.max(0,(fitH*scale-h)/2)
    };
  }

  function clampPan(scale:number,tx:number,ty:number){
    const {maxTx,maxTy}=getPanBounds(scale);
    return {
      tx:Math.max(-maxTx,Math.min(maxTx,tx)),
      ty:Math.max(-maxTy,Math.min(maxTy,ty))
    };
  }

  function syncZoomSignals(scale:number,tx:number,ty:number){
    batch(()=>{
      zoomScale.set(scale);
      panX.set(tx);
      panY.set(ty);
    });
  }

  function setTransformImmediate(scale:number,tx:number,ty:number){
    curScale=scale;
    curTx=tx;
    curTy=ty;
    imgScale.set(scale);
    imgTx.set(tx);
    imgTy.set(ty);
  }

  function animateTransform(scale:number,tx:number,ty:number){
    stopActiveAnim();
    curScale=scale;
    curTx=tx;
    curTy=ty;
    syncZoomSignals(scale,tx,ty);
    if(reduceMotion()){
      imgScale.set(scale);
      imgTx.set(tx);
      imgTy.set(ty);
      return;
    }
    activeAnim=Animated.parallel([
      Animated.spring(imgScale,{toValue:scale,...spring.snappy}),
      Animated.spring(imgTx,{toValue:tx,...spring.snappy}),
      Animated.spring(imgTy,{toValue:ty,...spring.snappy})
    ]);
    void activeAnim.start();
  }

  function setPagerXImmediate(x:number){
    curPagerX=x;
    pagerX.set(x);
  }

  function springPagerToZero(){
    stopActiveAnim();
    curPagerX=0;
    if(reduceMotion()){
      pagerX.set(0);
      return;
    }
    activeAnim=Animated.spring(pagerX,{toValue:0,...spring.snappy});
    void activeAnim.start();
  }

  function settlePanAndPager(){
    const clamped=clampPan(curScale,curTx,curTy);
    const needPager=curPagerX!==0;
    const needPan=Math.abs(clamped.tx-curTx)>0.5 || Math.abs(clamped.ty-curTy)>0.5;
    if(!needPager && !needPan){
      syncZoomSignals(curScale,curTx,curTy);
      return;
    }
    stopActiveAnim();
    curPagerX=0;
    curTx=clamped.tx;
    curTy=clamped.ty;
    syncZoomSignals(curScale,curTx,curTy);
    if(reduceMotion()){
      if(needPager)pagerX.set(0);
      if(needPan){
        imgTx.set(curTx);
        imgTy.set(curTy);
      }
      return;
    }
    const anims:CompositeAnimation[]=[];
    if(needPager)anims.push(Animated.spring(pagerX,{toValue:0,...spring.snappy}));
    if(needPan){
      anims.push(Animated.spring(imgTx,{toValue:curTx,...spring.snappy}));
      anims.push(Animated.spring(imgTy,{toValue:curTy,...spring.snappy}));
    }
    activeAnim=anims.length===1?anims[0]:Animated.parallel(anims);
    void activeAnim.start();
  }

  function resetDismissImmediate(){
    curDismissX=0;
    curDismissY=0;
    dismissX.set(0);
    dismissY.set(0);
    dismissScale.set(1);
    backdropOpacity.set(1);
  }

  function springDismissBack(){
    stopActiveAnim();
    curDismissX=0;
    curDismissY=0;
    if(reduceMotion()){
      resetDismissImmediate();
      return;
    }
    activeAnim=Animated.parallel([
      Animated.spring(dismissX,{toValue:0,...spring.snappy}),
      Animated.spring(dismissY,{toValue:0,...spring.snappy}),
      Animated.spring(dismissScale,{toValue:1,...spring.snappy}),
      Animated.timing(backdropOpacity,{toValue:1,duration:160,easing:'easeOut'})
    ]);
    void activeAnim.start();
  }

  function resetAllTransforms(){
    stopActiveAnim();
    naturalSize=null;
    curScale=MIN_SCALE;
    curTx=0;
    curTy=0;
    curPagerX=0;
    mode='idle';
    imgScale.set(MIN_SCALE);
    imgTx.set(0);
    imgTy.set(0);
    pagerX.set(0);
    resetDismissImmediate();
  }

  function commitPageSwitch(nextIdx:number,fromPagerX:number){
    const list=untracked(images);
    if(nextIdx<0 || nextIdx>=list.length)return;
    const prevIdx=untracked(activeIndex);
    const direction=nextIdx>prevIdx?1:-1;
    const stride=getStageDims().w+PAGE_GAP;
    stopActiveAnim();
    clearTapState();
    naturalSize=null;
    curScale=MIN_SCALE;
    curTx=0;
    curTy=0;
    resetDismissImmediate();
    imgScale.set(MIN_SCALE);
    imgTx.set(0);
    imgTy.set(0);
    batch(()=>{
      activeIndex.set(nextIdx);
      zoomScale.set(MIN_SCALE);
      panX.set(0);
      panY.set(0);
    });
    const startOffset=fromPagerX+direction*stride;
    curPagerX=0;
    if(reduceMotion() || Math.abs(startOffset)<1){
      pagerX.set(0);
      return;
    }
    pagerX.set(startOffset);
    activeAnim=Animated.spring(pagerX,{toValue:0,...spring.snappy});
    void activeAnim.start();
  }

  function handleDoubleTap(x:number,y:number){
    clearTapState();
    if(curScale>1.05){
      animateTransform(MIN_SCALE,0,0);
      return;
    }
    const {w,h}=getStageDims();
    const px=x-w/2;
    const py=y-h/2;
    const rawTx=-(DOUBLE_TAP_SCALE-1)*px;
    const rawTy=-(DOUBLE_TAP_SCALE-1)*py;
    const clamped=clampPan(DOUBLE_TAP_SCALE,rawTx,rawTy);
    animateTransform(DOUBLE_TAP_SCALE,clamped.tx,clamped.ty);
  }

  function handleTap(x:number,y:number){
    const now=Date.now();
    if(lastTap && now-lastTap.at<=DOUBLE_TAP_DELAY && Math.hypot(x-lastTap.x,y-lastTap.y)<=DOUBLE_TAP_MAX_DIST){
      handleDoubleTap(x,y);
      return;
    }
    clearTapState();
    lastTap={at:now,x,y};
    pendingTapTimer=setTimeout(()=>{
      pendingTapTimer=undefined;
      lastTap=null;
      chromeVisible.set(!untracked(chromeVisible));
    },DOUBLE_TAP_DELAY);
  }

  function beginPinch(touches:readonly {pageX:number;pageY:number}[]){
    stopActiveAnim();
    clearTapState();
    if(curPagerX!==0)setPagerXImmediate(0);
    if(curDismissY!==0 || curDismissX!==0)resetDismissImmediate();
    const [t0,t1]=touches;
    const {w,h}=getStageDims();
    const d0=Math.max(10,Math.hypot(t1.pageX-t0.pageX,t1.pageY-t0.pageY));
    const midX0=(t0.pageX+t1.pageX)/2-w/2;
    const midY0=(t0.pageY+t1.pageY)/2-h/2;
    pinchStart={d0,midX0,midY0,scale:curScale,tx:curTx,ty:curTy};
    mode='pinch';
  }

  function updatePinch(touches:readonly {pageX:number;pageY:number}[]){
    const [t0,t1]=touches;
    const {w,h}=getStageDims();
    const d=Math.max(10,Math.hypot(t1.pageX-t0.pageX,t1.pageY-t0.pageY));
    const midX=(t0.pageX+t1.pageX)/2-w/2;
    const midY=(t0.pageY+t1.pageY)/2-h/2;
    const rawScale=pinchStart.scale*(d/pinchStart.d0);
    const elasticScale=rawScale<MIN_SCALE
      ? MIN_SCALE-rubberBand(MIN_SCALE-rawScale)
      : rawScale>MAX_SCALE
        ? MAX_SCALE+rubberBand(rawScale-MAX_SCALE)
        : rawScale;
    const nextScale=Math.max(0.75,Math.min(4.6,elasticScale));
    const ratio=nextScale/Math.max(0.01,pinchStart.scale);
    const nextTx=midX-ratio*(pinchStart.midX0-pinchStart.tx);
    const nextTy=midY-ratio*(pinchStart.midY0-pinchStart.ty);
    setTransformImmediate(nextScale,nextTx,nextTy);
  }

  function commitPinch(){
    const finalScale=curScale<=1.02?MIN_SCALE:Math.min(MAX_SCALE,curScale);
    const clamped=finalScale<=MIN_SCALE?{tx:0,ty:0}:clampPan(finalScale,curTx,curTy);
    animateTransform(finalScale,clamped.tx,clamped.ty);
  }

  function eventTime(e:GestureResponderEvent){
    return typeof e.timestamp==='number' && e.timestamp>0?e.timestamp:Date.now();
  }

  function onStageTouchStart(e:GestureResponderEvent){
    const touches=e.touches?.length?e.touches:[e];
    if(touches.length>=2){
      beginPinch(touches);
      return;
    }
    stopActiveAnim();
    const pt=touches[0];
    const t=eventTime(e);
    dragStart={x:pt.pageX,y:pt.pageY,t,tx:curTx,ty:curTy};
    dragLast={x:pt.pageX,y:pt.pageY,t,vx:0,vy:0};
    maxTapMove=0;
    mode='tap';
  }

  function onStageTouchMove(e:GestureResponderEvent){
    const touches=e.touches?.length?e.touches:[e];
    if(touches.length>=2){
      if(mode!=='pinch')beginPinch(touches);
      else updatePinch(touches);
      return;
    }
    if(mode==='pinch-cooldown' || mode==='idle')return;
    if(mode==='pinch'){
      mode='pinch-cooldown';
      return;
    }
    const pt=touches[0];
    const t=eventTime(e);
    const dt=Math.max(1,t-dragLast.t);
    const vx=((pt.pageX-dragLast.x)/dt)*1000;
    const vy=((pt.pageY-dragLast.y)/dt)*1000;
    dragLast={x:pt.pageX,y:pt.pageY,t,vx,vy};
    const dx=pt.pageX-dragStart.x;
    const dy=pt.pageY-dragStart.y;
    const dist=Math.hypot(dx,dy);
    if(dist>maxTapMove)maxTapMove=dist;

    if(mode==='tap'){
      if(dist<DRAG_SLOP)return;
      clearTapState();
      if(curScale>1.02){
        mode='pan';
      }else if(Math.abs(dx)>=Math.abs(dy)){
        mode='swipe';
      }else{
        mode='dismiss';
      }
    }

    if(mode==='pan'){
      const rawTx=dragStart.tx+dx;
      const rawTy=dragStart.ty+dy;
      const {maxTx,maxTy}=getPanBounds(curScale);
      const nextTy=rawTy>maxTy
        ? maxTy+rubberBand(rawTy-maxTy)
        : rawTy<-maxTy
          ? -maxTy+rubberBand(rawTy+maxTy)
          : rawTy;
      const idx=untracked(activeIndex);
      const count=untracked(images).length;
      let nextTx=rawTx;
      let nextPagerX=0;
      if(rawTx>maxTx){
        const overflow=rawTx-maxTx;
        if(count>1 && idx>0){
          nextTx=maxTx;
          nextPagerX=overflow;
        }else{
          nextTx=maxTx+rubberBand(overflow);
        }
      }else if(rawTx<-maxTx){
        const overflow=rawTx+maxTx;
        if(count>1 && idx<count-1){
          nextTx=-maxTx;
          nextPagerX=overflow;
        }else{
          nextTx=-maxTx+rubberBand(overflow);
        }
      }
      setTransformImmediate(curScale,nextTx,nextTy);
      setPagerXImmediate(nextPagerX);
      return;
    }

    if(mode==='swipe'){
      const idx=untracked(activeIndex);
      const count=untracked(images).length;
      const atEdge=(dx>0 && idx===0) || (dx<0 && idx>=count-1);
      setPagerXImmediate(atEdge?rubberBand(dx,0.3):dx);
      return;
    }

    if(mode==='dismiss'){
      const {h}=getStageDims();
      const clampedDy=dy>0?dy:rubberBand(dy,0.15);
      curDismissX=dx*0.25;
      curDismissY=clampedDy;
      const progress=Math.max(0,Math.min(1,clampedDy/Math.max(1,h*0.5)));
      dismissX.set(curDismissX);
      dismissY.set(curDismissY);
      dismissScale.set(1-progress*0.16);
      backdropOpacity.set(Math.max(0.2,1-progress*0.8));
    }
  }

  function onStageTouchEnd(e:GestureResponderEvent){
    const remaining=e.touches??[];
    if(remaining.length>=2){
      if(mode==='pinch')updatePinch(remaining);
      return;
    }
    if(remaining.length===1){
      if(mode==='pinch')mode='pinch-cooldown';
      return;
    }

    const lifted=e.changedTouches?.[0]??e;
    const finishedMode=mode;
    mode='idle';

    if(finishedMode==='pinch' || finishedMode==='pinch-cooldown'){
      lastTouchTap=null;
      commitPinch();
      return;
    }

    if(finishedMode==='pan'){
      lastTouchTap=null;
      const idx=untracked(activeIndex);
      const count=untracked(images).length;
      const threshold=Math.min(90,getStageDims().w*0.22);
      if(curPagerX!==0){
        if((curPagerX<=-threshold || (curPagerX<-36 && dragLast.vx<-800)) && idx<count-1){
          commitPageSwitch(idx+1,curPagerX);
          return;
        }
        if((curPagerX>=threshold || (curPagerX>36 && dragLast.vx>800)) && idx>0){
          commitPageSwitch(idx-1,curPagerX);
          return;
        }
      }
      settlePanAndPager();
      return;
    }

    if(finishedMode==='swipe'){
      lastTouchTap=null;
      const idx=untracked(activeIndex);
      const count=untracked(images).length;
      const threshold=Math.min(90,getStageDims().w*0.22);
      if((curPagerX<=-threshold || (curPagerX<-36 && dragLast.vx<-800)) && idx<count-1){
        commitPageSwitch(idx+1,curPagerX);
        return;
      }
      if((curPagerX>=threshold || (curPagerX>36 && dragLast.vx>800)) && idx>0){
        commitPageSwitch(idx-1,curPagerX);
        return;
      }
      springPagerToZero();
      return;
    }

    if(finishedMode==='dismiss'){
      lastTouchTap=null;
      const {h}=getStageDims();
      const threshold=Math.min(110,h*0.16);
      if(curDismissY>=threshold || (curDismissY>=56 && dragLast.vy>850)){
        clearTapState();
        p.onClose();
        return;
      }
      springDismissBack();
      return;
    }

    if(finishedMode==='tap' && maxTapMove<=TAP_MAX_MOVE){
      const x=lifted.pageX;
      const y=lifted.pageY;
      lastTouchTap={at:Date.now(),x,y};
      handleTap(x,y);
    }
  }

  function onStageTouchCancel(){
    clearTapState();
    const prevMode=mode;
    mode='idle';
    if(prevMode==='pinch' || prevMode==='pinch-cooldown'){
      commitPinch();
    }else if(prevMode==='swipe'){
      springPagerToZero();
    }else if(prevMode==='dismiss'){
      springDismissBack();
    }else if(prevMode==='pan'){
      settlePanAndPager();
    }
  }

  function onStagePress(e:PressEvent){
    const now=Date.now();
    const {w,h}=getStageDims();
    const x=e.clickCount===0?w/2:e.pagePosition.x;
    const y=e.clickCount===0?h/2:e.pagePosition.y;
    if(lastTouchTap && now-lastTouchTap.at<80 && Math.hypot(x-lastTouchTap.x,y-lastTouchTap.y)<12){
      lastTouchTap=null;
      return;
    }
    if(e.clickCount>=2){
      handleDoubleTap(x,y);
      return;
    }
    handleTap(x,y);
  }

  let lastRequest=untracked(()=>p.request());
  let previewDisposed=false;
  effect(()=>{
    const nextRequest=p.request();
    if(nextRequest===lastRequest)return;
    lastRequest=nextRequest;
    clearTapState();
    let active=true;
    queueMicrotask(()=>{
      if(active && !previewDisposed)resetAllTransforms();
    });
    return ()=>{active=false;};
  });

  cleanup(()=>{
    previewDisposed=true;
    clearTapState();
    stopActiveAnim();
  });

  const touchButtonSize=()=>mobileTouchSize()??44;
  const stageWidth=()=>stageSize().width>0?stageSize().width:Math.max(1,windowSize().width);
  const stageHeight=()=>stageSize().height>0?stageSize().height:Math.max(1,windowSize().height);
  const stride=()=>stageWidth()+PAGE_GAP;

  function renderSlideImage(img:()=>PreviewImage,active:boolean){
    const thumb=()=>resolveThumbnail(p.repo,img());
    return <If when={active} else={
      <View class="w-full h-full items-center justify-center">
        <If when={thumb()} else={<Glyph name="image" size={32} tone="overlay-muted"/>}>
          {src=><Image src={src()} style={{width:'100%',height:'100%',objectFit:'contain'}}/>}
        </If>
      </View>
    }>
      <View class="w-full h-full items-center justify-center">
        <If when={full()} else={
          <If when={thumb()} else={<Glyph name="image" size={32} tone="overlay-muted"/>}>
            {src=><Image testID="preview-dialog-image" src={src()}
              onLoad={e=>{if(e.size.width>0 && e.size.height>0)naturalSize=e.size;}}
              style={{width:'100%',height:'100%',objectFit:'contain'}}/>}
          </If>
        }>
          {src=><Image testID="preview-dialog-image" src={src()} placeholder={thumb()}
            onLoad={e=>{if(e.size.width>0 && e.size.height>0)naturalSize=e.size;}}
            onError={()=>handleFullImageError(src())}
            style={{width:'100%',height:'100%',objectFit:'contain'}}/>}
        </If>
      </View>
    </If>;
  }

  return <Dialog open={isOpen()} testID="mobile-image-preview" presentation="fullScreen"
    animation={reduceMotion()?'none':'fade'} closeOnEscape closeOnBackdropPress={false} closeOnSwipe={false}
    statusBar={{foreground:'light',hidden:!chromeVisible(),animated:!reduceMotion()}}
    android={{statusBarTranslucent:true}}
    accessibilityLabel={currentImage()?.name||'图片预览'}
    onOpenChange={e=>{if(!e.open)p.onClose();}}
    style={{width:'100%',height:'100%',backgroundColor:'transparent'}}>
    <If when={currentImage()}>
      {img=>{
        const thumb=()=>resolveThumbnail(p.repo,img());
        const zoomPct=()=>Math.round(zoomScale()*100);
        const stageDesc=()=>zoomScale()>1.01
          ? `已放大 ${zoomPct()}% · 偏移 ${Math.round(panX())}, ${Math.round(panY())}`
          : '原始比例 100%';
        return <View class="flex-1 w-full h-full" style={{position:'relative',overflow:'hidden'}}>
          <View testID="mobile-preview-backdrop" accessible={false}
            style={{
              position:'absolute',top:0,right:0,bottom:0,left:0,
              backgroundColor:color.mediaBackdrop,
              opacity:backdropOpacity,
              pointerEvents:'none'
            }}/>

          <View testID="mobile-preview-stage"
            accessibilityLabel={img().name}
            accessibilityValue={{min:100,max:400,now:zoomPct(),text:`${zoomPct()}%`}}
            accessibilityDescription={stageDesc()}
            onLayout={e=>{
              const {width,height}=e.bounds.size;
              const prev=untracked(stageSize);
              if(width>0 && height>0 && (Math.abs(width-prev.width)>0.5 || Math.abs(height-prev.height)>0.5)){
                stageSize.set({width,height});
                if(curScale>1.01){
                  const clamped=clampPan(curScale,curTx,curTy);
                  setTransformImmediate(curScale,clamped.tx,clamped.ty);
                  syncZoomSignals(curScale,clamped.tx,clamped.ty);
                }
              }
            }}
            onTouchStart={onStageTouchStart}
            onTouchMove={onStageTouchMove}
            onTouchEnd={onStageTouchEnd}
            onTouchCancel={onStageTouchCancel}
            onPress={onStagePress}
            style={{
              position:'absolute',top:0,right:0,bottom:0,left:0,
              overflow:'hidden'
            }}>
            <View accessible={false} style={{
              width:'100%',height:'100%',
              pointerEvents:'none',
              transform:[{translateX:dismissX},{translateY:dismissY},{scale:dismissScale}]
            }}>
              <View accessible={false} style={{
                width:'100%',height:'100%',
                position:'relative',
                transform:[{translateX:pagerX}]
              }}>
                <If when={prevImage()}>
                  {adj=><View accessible={false} style={{
                    position:'absolute',top:0,left:-stride(),
                    width:stageWidth(),height:stageHeight()
                  }}>
                    {renderSlideImage(adj,false)}
                  </View>}
                </If>
                <View testID="mobile-preview-zoom-layer" accessible={false} style={{
                  position:'absolute',top:0,left:0,
                  width:stageWidth(),height:stageHeight(),
                  transformOrigin:'50% 50%',
                  transform:[{translateX:imgTx},{translateY:imgTy},{scale:imgScale}]
                }}>
                  {renderSlideImage(img,true)}
                </View>
                <If when={nextImage()}>
                  {adj=><View accessible={false} style={{
                    position:'absolute',top:0,left:stride(),
                    width:stageWidth(),height:stageHeight()
                  }}>
                    {renderSlideImage(adj,false)}
                  </View>}
                </If>
              </View>
            </View>
          </View>

          <If when={chromeVisible()}>
            <View testID="mobile-preview-topbar"
              style={{
                position:'absolute',top:0,left:0,right:0,zIndex:20,
                paddingTop:safeArea().top+space.sm,
                paddingLeft:safeArea().left+space.md,
                paddingRight:safeArea().right+space.md,
                paddingBottom:space.xl,
                backgroundImage:`linear-gradient(to bottom, ${color.mediaScrim}, ${withAlpha(color.mediaBackdrop,0)})`
              }}>
              <View class="flex-row items-center gap-3" style={{minWidth:0}}>
                <Button accessibilityLabel="关闭预览" onPress={p.onClose}
                  class={'items-center justify-center rounded-full '+focusRingClass}
                  activeStyle={pressScale(true)}
                  style={{
                    width:touchButtonSize(),height:touchButtonSize(),flexShrink:0,
                    backgroundColor:color.mediaOverlayControl,
                    ...pressTransition(true)
                  }}>
                  <Glyph name="close" size={20} tone="overlay"/>
                </Button>
                <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
                  <If when={images().length>1}>
                    <View testID="mobile-preview-counter" class="px-2 py-1 rounded-full"
                      style={{backgroundColor:color.mediaOverlayControl,flexShrink:0}}>
                      <Text style={{color:color.mediaOverlayInk,...typeScale.caption,fontWeight:600,...tabular}}>
                        {(activeIndex()+1)+' / '+images().length}
                      </Text>
                    </View>
                  </If>
                  <Text testID="mobile-preview-filename"
                    style={{
                      color:color.mediaOverlayInk,...chatType.role,
                      flex:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'
                    }}>
                    {img().name}
                  </Text>
                </View>
                <If when={full()===undefined}>
                  <View testID="mobile-preview-loading" class="flex-row items-center gap-2 px-3 py-1 rounded-full"
                    style={{backgroundColor:color.mediaOverlayControl,flexShrink:0}}>
                    <Spinner size={12} tone="overlay"/>
                    <Text style={{color:withAlpha(color.mediaOverlayInk,0.92),...typeScale.caption}}>原图加载中</Text>
                  </View>
                </If>
              </View>
            </View>
          </If>

          <If when={full()===null}>
            <View testID="mobile-preview-error"
              style={{
                position:'absolute',
                left:safeArea().left+space.lg,
                right:safeArea().right+space.lg,
                bottom:safeArea().bottom+space.xl,
                zIndex:20,
                alignItems:'center'
              }}>
              <View class={`flex-row flex-wrap items-center justify-center gap-3 ${layoutSpace.rowPad} rounded-[14px]`}
                style={{
                  backgroundColor:color.mediaOverlaySurface,
                  borderWidth:1,
                  borderColor:color.mediaOverlayBorder
                }}>
                <Text accessibilityLiveRegion="polite" style={{color:withAlpha(color.mediaOverlayInk,0.92),...typeScale.label,fontWeight:400}}>
                  {thumb()?'原图加载失败，仅显示缩略图':'原图加载失败'}
                </Text>
                <Button accessibilityLabel="重新加载原图" hitSlop={6} onPress={()=>reloadTick.set(reloadTick()+1)}
                  class={'items-center justify-center px-3 rounded-full '+focusRingClass}
                  activeStyle={pressScale()}
                  style={{
                    minHeight:Math.min(touchButtonSize(),36),
                    backgroundColor:color.mediaOverlayControl,
                    ...pressTransition()
                  }}>
                  <Text style={{color:color.mediaOverlayInk,...chatType.role}}>重试</Text>
                </Button>
              </View>
            </View>
          </If>
        </View>;
      }}
    </If>
  </Dialog>;
}

function MediaVideoStage(p:{
  ctrl:DialogMediaController;
  mobile:boolean;
}){
  const ctrl=p.ctrl;
  const retryTouch=()=>p.mobile;
  return <View class="w-full h-full items-center justify-center relative"
    style={{backgroundColor:color.mediaBackdrop,overflow:'hidden'}}>
    <If when={ctrl.videoUrl()}>
      {url=><Video
        testID="preview-dialog-video"
        src={url()}
        controls
        onLoadStart={ctrl.onVideoLoadStart}
        onLoad={ctrl.onVideoLoad}
        onBuffer={ctrl.onVideoBuffer}
        onError={ctrl.onVideoError}
        style={{width:'100%',height:'100%'}}
      />}
    </If>
    <If when={ctrl.videoStatus()==='loading'}>
      <View testID="media-video-loading" class="items-center justify-center gap-2 px-4 py-3 rounded-xl"
        style={{backgroundColor:color.mediaOverlaySurface,borderWidth:1,borderColor:color.mediaOverlayBorder}}>
        <Spinner size={24} intensity="strong" tone="overlay"/>
        <Text style={{color:color.mediaOverlayInk,...typeScale.label,fontWeight:400}}>视频加载中...</Text>
      </View>
    </If>
    <If when={ctrl.videoStatus()==='ready' && ctrl.videoBuffering()}>
      <View class="flex-row items-center gap-2 px-3 py-1 rounded-full"
        style={{
          position:'absolute',
          top:space.md,
          right:space.md,
          backgroundColor:color.mediaOverlaySurface,
          borderWidth:1,
          borderColor:color.mediaOverlayBorder,
          pointerEvents:'none'
        }}>
        <Spinner size={12} tone="overlay"/>
        <Text style={{color:color.mediaOverlayInk,...typeScale.caption}}>缓冲中...</Text>
      </View>
    </If>
    <If when={ctrl.videoStatus()==='error' || ctrl.videoStatus()==='unavailable'}>
      <View testID="media-video-fallback" class="items-center justify-center gap-3 px-5 py-4 rounded-[14px]"
        style={{
          maxWidth:360,
          backgroundColor:color.mediaOverlaySurface,
          borderWidth:1,
          borderColor:color.mediaOverlayBorder
        }}>
        <Glyph name="video" size={32} tone="overlay-muted" animate={false}/>
        <Text accessibilityLiveRegion="polite"
          style={{color:color.mediaOverlayInk,...typeScale.label,fontWeight:400,textAlign:'center'}}>
          {ctrl.videoError()}
        </Text>
        <If when={ctrl.videoStatus()==='error'}>
          <Action variant="tonal" size="sm" centered touch={retryTouch()} label="重试" onPress={ctrl.retryVideo}/>
        </If>
      </View>
    </If>
  </View>;
}

function MediaAudioStage(p:{
  ctrl:DialogMediaController;
  audio:AudioPlaybackController;
  mobile:boolean;
}){
  const audio=p.audio;
  const showSpinner=()=>audio.isLoading() || audio.isBuffering();
  const playSize=()=>p.mobile?52:44;

  return <View testID="preview-dialog-audio"
    class={p.mobile?'w-full rounded-[20px] p-5 gap-4':'w-full rounded-[12px] bg-card border border-border p-5 gap-4'}
    style={p.mobile
      ? {
        maxWidth:420,
        backgroundColor:color.mediaOverlaySurface,
        borderWidth:1,
        borderColor:color.mediaOverlayBorder
      }
      : {maxWidth:540}}>
    <View class="flex-row items-center gap-3" style={{minWidth:0}}>
      <View class="items-center justify-center rounded-[14px]"
        style={{
          width:52,
          height:52,
          flexShrink:0,
          backgroundColor:p.mobile?color.mediaOverlayControl:color.actionSoft
        }}>
        <Glyph name="audio" size={24} tone={p.mobile?'overlay':'action-soft'} animate={false}/>
      </View>
      <View class="flex-1 gap-1" style={{minWidth:0}}>
        <Text
          class={p.mobile?'':`${typeClass.heading} text-foreground`}
          style={{
            ...(p.mobile?{color:color.mediaOverlayInk,...typeScale.heading}:{}),
            minWidth:0,
            numberOfLines:2,
            textOverflow:'ellipsis'
          }}>
          {p.ctrl.title()}
        </Text>
        <If when={p.ctrl.audioSubtitle()}>
          <Text
            class={p.mobile?'':captionClass}
            style={{
              ...(p.mobile?{color:color.mediaOverlayMuted,...typeScale.caption}:{}),
              ...tabular,
              minWidth:0,
              numberOfLines:1,
              textOverflow:'ellipsis'
            }}>
            {p.ctrl.audioSubtitle()}
          </Text>
        </If>
      </View>
    </View>

    <View class="gap-1">
      <Slider
        testID="preview-dialog-audio-slider"
        value={audio.sliderValue()}
        min={0}
        max={audio.sliderMax()}
        step={0}
        disabled={!audio.canSeek()}
        accessibilityLabel={'调整音频进度 '+p.ctrl.title()}
        onChange={e=>audio.onSeekChange(e.value)}
        onChangeEnd={e=>audio.onSeekEnd(e.value)}
        class="w-full"
        trackClass={p.mobile?'h-8 justify-center':'h-6 justify-center'}
        indicatorClass={p.mobile?'h-1.5 rounded-full':'h-1.5 rounded-full bg-muted-foreground/20'}
        indicatorStyle={p.mobile?{backgroundColor:withAlpha(color.mediaOverlayInk,0.22)}:undefined}
        rangeClass="rounded-full bg-primary"
        thumbClass={'rounded-full '+(p.mobile?'w-4 h-4 ':'w-3.5 h-3.5 bg-primary ')+'disabled:opacity-0 '+focusRingClass}
        thumbStyle={p.mobile?{backgroundColor:color.mediaOverlayInk}:undefined}
      />
      <View class="flex-row items-center justify-between">
        <Text style={{color:p.mobile?color.mediaOverlayMuted:color.muted,...typeScale.caption,...tabular}}>
          {audio.elapsedLabel()}
        </Text>
        <Text style={{color:p.mobile?color.mediaOverlayMuted:color.muted,...typeScale.caption,...tabular}}>
          {audio.durationLabel()}
        </Text>
      </View>
    </View>

    <View class="items-center justify-center">
      <Button
        testID="preview-dialog-audio-toggle"
        accessibilityLabel={audio.toggleAccessibilityLabel()}
        busy={audio.isLoading()}
        onPress={audio.togglePlay}
        class={'items-center justify-center rounded-full bg-action hover:bg-action-hover active:bg-action-active '+focusRingClass}
        activeStyle={pressScale(true)}
        style={{
          width:playSize(),
          height:playSize(),
          ...pressTransition(true)
        }}>
        <If when={showSpinner()} else={
          <Glyph name={audio.toggleIcon()} size={p.mobile?20:18} tone="action" animate={false}/>
        }>
          <Spinner size={p.mobile?20:18} tone="action"/>
        </If>
      </Button>
    </View>

    <If when={audio.isError() || audio.isUnavailable()}>
      <View testID="media-audio-fallback" class="flex-row flex-wrap items-center justify-center gap-2 pt-1">
        <Text accessibilityLiveRegion="polite"
          style={{
            color:p.mobile
              ? color.mediaOverlayInk
              : audio.isError()?color.error:color.muted,
            ...typeScale.caption,
            textAlign:'center'
          }}>
          {audio.errorMessage()}
        </Text>
        <If when={audio.isError()}>
          <Action variant={p.mobile?'tonal':'ghost'} size="sm" centered touch={p.mobile} label="重试" onPress={audio.retry}/>
        </If>
      </View>
    </If>
  </View>;
}

function DesktopMediaPreviewDialog(p:{
  ctrl:DialogMediaController;
  onClose:()=>void;
}){
  const ctrl=p.ctrl;
  const videoWidth=()=>Math.min(860,Math.max(320,windowSize().width-80));
  const videoHeight=()=>Math.min(520,Math.max(220,windowSize().height*0.72-80));
  const audioCardWidth=()=>Math.min(580,Math.max(320,windowSize().width-80));

  return <AppDialog open={ctrl.isOpen()} testID="desktop-media-preview"
    accessibilityLabel={ctrl.title()} padding={space.xl}
    onOpenChange={e=>{if(!e.open)p.onClose();}}
    cardStyle={{
      maxWidth:ctrl.isVideo()?Math.min(920,windowSize().width-40):Math.min(620,windowSize().width-40),
      maxHeight:'88%',
      overflow:'hidden',
      flexDirection:'column'
    }}>
    <If when={ctrl.isOpen()}>
      <>
        <View style={dialogStyles.header}>
          <If when={ctrl.hasMultiple()}>
            <View testID="desktop-media-counter" class="shrink-0 px-2 py-0.5 rounded-md bg-muted/80">
              <Text class="text-muted-foreground" style={{...typeScale.caption,fontWeight:600,...tabular}}>
                {ctrl.counterLabel()}
              </Text>
            </View>
          </If>
          <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
            <View style={{flexShrink:0}}>
              <Glyph name={ctrl.isVideo()?'video':'audio'} size={16} tone="muted" animate={false}/>
            </View>
            <Text role="header" accessibilityLevel={2} class="flex-1 text-foreground"
              style={{...dialogStyles.title,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {ctrl.title()}
            </Text>
            <If when={ctrl.metaLabel()}>
              <Text class={captionClass} style={{...tabular,flexShrink:0}}>
                {ctrl.metaLabel()}
              </Text>
            </If>
          </View>
          <If when={ctrl.hasMultiple()}>
            <View class="shrink-0 flex-row items-center gap-1">
              <Action variant="ghost" centered touch={false} icon="back" label="上一个"
                disabled={!ctrl.canPrev()} onPress={()=>ctrl.step(-1)}/>
              <Action variant="ghost" centered touch={false} icon="chevronRight" label="下一个"
                disabled={!ctrl.canNext()} onPress={()=>ctrl.step(1)}/>
            </View>
          </If>
          <Action variant="ghost" centered touch={false} icon="close" label="关闭预览" onPress={p.onClose}/>
        </View>
        <View class="py-4 items-center justify-center bg-secondary/40" style={{...dialogStyles.body,flexShrink:1}}>
          <If when={ctrl.isVideo()} else={
            <View class="items-center justify-center" style={{width:audioCardWidth(),maxWidth:'100%'}}>
              <MediaAudioStage ctrl={ctrl} audio={ctrl.audio} mobile={false}/>
            </View>
          }>
            <View class="rounded-[10px] overflow-hidden" style={{width:videoWidth(),maxWidth:'100%',height:videoHeight(),flexShrink:1}}>
              <MediaVideoStage ctrl={ctrl} mobile={false}/>
            </View>
          </If>
        </View>
      </>
    </If>
  </AppDialog>;
}

function MobileMediaPreviewDialog(p:{
  ctrl:DialogMediaController;
  onClose:()=>void;
}){
  const ctrl=p.ctrl;
  const touchButtonSize=()=>mobileTouchSize()??44;

  return <Dialog open={ctrl.isOpen()} testID="mobile-media-preview" presentation="fullScreen"
    animation={reduceMotion()?'none':'fade'} closeOnEscape closeOnBackdropPress={false} closeOnSwipe={false}
    statusBar={{foreground:'light',animated:!reduceMotion()}}
    android={{statusBarTranslucent:true}}
    accessibilityLabel={ctrl.title()}
    onOpenChange={e=>{if(!e.open)p.onClose();}}
    style={{width:'100%',height:'100%',backgroundColor:color.mediaBackdrop}}>
    <If when={ctrl.isOpen()}>
      <View class="flex-1 w-full h-full" style={{flexDirection:'column',backgroundColor:color.mediaBackdrop}}>
        <View testID="mobile-media-topbar"
          style={{
            paddingTop:safeArea().top+space.sm,
            paddingLeft:safeArea().left+space.md,
            paddingRight:safeArea().right+space.md,
            paddingBottom:space.sm,
            flexShrink:0
          }}>
          <View class="flex-row items-center gap-3" style={{minWidth:0}}>
            <Button accessibilityLabel="关闭预览" onPress={p.onClose}
              class={'items-center justify-center rounded-full '+focusRingClass}
              activeStyle={pressScale(true)}
              style={{
                width:touchButtonSize(),height:touchButtonSize(),flexShrink:0,
                backgroundColor:color.mediaOverlayControl,
                ...pressTransition(true)
              }}>
              <Glyph name="close" size={20} tone="overlay" animate={false}/>
            </Button>
            <View class="flex-1" style={{minWidth:0}}>
              <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                <If when={ctrl.hasMultiple()}>
                  <View testID="mobile-media-counter" class="px-2 py-0.5 rounded-full"
                    style={{backgroundColor:color.mediaOverlayControl,flexShrink:0}}>
                    <Text style={{color:color.mediaOverlayInk,...typeScale.caption,fontWeight:600,...tabular}}>
                      {ctrl.counterLabel()}
                    </Text>
                  </View>
                </If>
                <Text style={{
                  color:color.mediaOverlayInk,...chatType.role,
                  flex:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'
                }}>
                  {ctrl.title()}
                </Text>
              </View>
              <If when={ctrl.metaLabel()}>
                <Text style={{color:color.mediaOverlayMuted,...typeScale.caption,...tabular,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {ctrl.metaLabel()}
                </Text>
              </If>
            </View>
            <If when={ctrl.hasMultiple()}>
              <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
                <Button accessibilityLabel="上一个" disabled={!ctrl.canPrev()} onPress={()=>ctrl.step(-1)}
                  class={'items-center justify-center rounded-full disabled:opacity-35 '+focusRingClass}
                  activeStyle={pressScale(true)}
                  style={{
                    width:touchButtonSize(),height:touchButtonSize(),
                    backgroundColor:color.mediaOverlayControl,
                    ...pressTransition(true)
                  }}>
                  <Glyph name="back" size={18} tone="overlay" animate={false}/>
                </Button>
                <Button accessibilityLabel="下一个" disabled={!ctrl.canNext()} onPress={()=>ctrl.step(1)}
                  class={'items-center justify-center rounded-full disabled:opacity-35 '+focusRingClass}
                  activeStyle={pressScale(true)}
                  style={{
                    width:touchButtonSize(),height:touchButtonSize(),
                    backgroundColor:color.mediaOverlayControl,
                    ...pressTransition(true)
                  }}>
                  <Glyph name="chevronRight" size={18} tone="overlay" animate={false}/>
                </Button>
              </View>
            </If>
          </View>
        </View>

        <View class="flex-1 w-full items-center justify-center"
          style={{
            minHeight:0,
            paddingLeft:safeArea().left+(ctrl.isAudio()?space.lg:0),
            paddingRight:safeArea().right+(ctrl.isAudio()?space.lg:0),
            paddingBottom:safeArea().bottom+space.md
          }}>
          <If when={ctrl.isVideo()} else={
            <MediaAudioStage ctrl={ctrl} audio={ctrl.audio} mobile/>
          }>
            <MediaVideoStage ctrl={ctrl} mobile/>
          </If>
        </View>
      </View>
    </If>
  </Dialog>;
}

function MediaAttachmentPreviewDialog(p:{
  request:()=>PreviewRequest|null;
  repo:RepoStore;
  onClose:()=>void;
}){
  const ctrl=createDialogMediaController({
    repo:()=>p.repo,
    request:p.request,
    onClose:p.onClose
  });
  if(p.repo.mobile){
    return <MobileMediaPreviewDialog ctrl={ctrl} onClose={p.onClose}/>;
  }
  return <DesktopMediaPreviewDialog ctrl={ctrl} onClose={p.onClose}/>;
}

/** Platform-adaptive attachment preview modal supporting image lightbox and video/audio playback. */
export function AttachmentPreviewDialog(p:{
  request:()=>PreviewRequest|null;
  repo:RepoStore;
  onClose:()=>void;
}){
  const imageRequest=computed(()=>{
    const req=p.request();
    return isMediaPreviewRequest(req)?null:req;
  });
  const mediaRequest=computed(()=>{
    const req=p.request();
    return isMediaPreviewRequest(req)?req:null;
  });
  return <>
    {p.repo.mobile
      ? <MobileImagePreviewDialog request={imageRequest} repo={p.repo} onClose={p.onClose}/>
      : <DesktopAttachmentPreviewDialog request={imageRequest} repo={p.repo} onClose={p.onClose}/>}
    <MediaAttachmentPreviewDialog request={mediaRequest} repo={p.repo} onClose={p.onClose}/>
  </>;
}
