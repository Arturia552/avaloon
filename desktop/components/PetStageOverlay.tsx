import {
  PanResponder,
  Text,
  View,
  cleanup,
  computed,
  effect,
  keyboardFrame,
  platform,
  safeArea,
  signal,
  untracked,
  type ContextMenuEvent,
  type PressEvent
} from 'nsh';
import {Button} from 'nsh/base';
import {Menu as DesktopMenu,isAvailable as desktopAvailable,type MenuItem} from 'nsh/desktop';
import {
  petFocusModeLabel,
  type PetFeedKind,
  type PetFocusMode
} from '../../shared/pet';
import {
  Action,
  Glyph,
  IconButton,
  StatusDot,
  color,
  focusRingClass,
  hapticImpact,
  hapticNotify,
  hapticSelection,
  isMotionActive,
  isMotionLifecycleActive,
  popupSurface,
  pressScale,
  pressTransition,
  radius,
  softShadow,
  space,
  tooltip,
  typeClass,
  typeScale,
  withAlpha
} from '../../shared/ui';
import {
  getPetSpriteMetrics,
  PetSprite,
  PetTrailCanvas
} from '../../shared/ui/PetCanvas';
import type {PetStore} from '../store/petStore';
import {feedPetFromClipboard} from './PetInteractionSheet';

export type PetStageOverlayProps={
  store:PetStore;
  /** Temporarily suspends in-app rendering/stepping (for example while escaped into Windows floating window). */
  suspended?:()=>boolean;
  /** Explicit mobile soft keyboard height override when hosted inside a custom mobile container. */
  keyboardHeight?:()=>number;
  /** Optional callback to toggle Windows desktop break-out floating window from context menu. */
  onToggleEscape?:()=>void;
};

const WISP_HIT_SIZE=24;
const ORB_HIT_SIZE=38;
const BUBBLE_MAX_W=272;
const WISP_LABEL_MAX_W=216;

function extractFeedFromDrag(value:unknown):{
  kind:PetFeedKind;
  content:string;
  filePath?:string;
  lineStart?:number;
  lineEnd?:number;
}|null{
  if(typeof value==='string'){
    const text=value.trim();
    return text?{kind:'text',content:text}:null;
  }
  if(!value || typeof value!=='object' || Array.isArray(value))return null;
  const rec=value as Record<string,unknown>;
  const rawText=typeof rec.text==='string'
    ? rec.text
    : typeof rec.content==='string'
      ? rec.content
      : typeof rec.label==='string'
        ? rec.label
        : '';
  const path=typeof rec.path==='string'
    ? rec.path
    : typeof rec.filePath==='string'
      ? rec.filePath
      : undefined;
  const start=typeof rec.startLine==='number'
    ? rec.startLine
    : typeof rec.lineStart==='number'
      ? rec.lineStart
      : undefined;
  const end=typeof rec.endLine==='number'
    ? rec.endLine
    : typeof rec.lineEnd==='number'
      ? rec.lineEnd
      : undefined;
  const content=(rawText || path || '').trim();
  if(!content)return null;
  const isDiff=Boolean(rec.side) || content.includes('\n@@ ') || content.startsWith('diff --git');
  const kind:PetFeedKind=isDiff?'diff':path?'code':'text';
  return {kind,content,filePath:path,lineStart:start,lineEnd:end};
}

/** Transparent box-none in-app roaming stage hosting the procedural cat, WGSL aurora, Swarm Wisps, and bubbles. */
export function PetStageOverlay(p:PetStageOverlayProps){
  const stageWidth=signal(0);
  const stageHeight=signal(0);
  const feedHover=signal(false);
  const dragging=signal(false);
  const draggingOrb=signal(false);
  const hoveredWispId=signal<string|null>(null);
  let dragStartX=0;
  let dragStartY=0;
  let orbDragStartX=0;
  let orbDragStartY=0;
  let fileDragActive=false;
  let disposed=false;
  cleanup(()=>{
    disposed=true;
    if(fileDragActive){
      fileDragActive=false;
      p.store.setPointer(0,0,false);
    }
  });

  const isSuspended=computed(()=>Boolean(p.suspended?.()));
  const active=computed(()=>p.store.visible() && !isSuspended());
  const motionPaused=computed(()=>!active() || !isMotionLifecycleActive() || !isMotionActive());
  const isMobile=!platform.desktop;
  const spriteMetrics=computed(()=>getPetSpriteMetrics({isMobile}));

  effect(()=>{
    if(!active() && (untracked(feedHover) || fileDragActive)){
      resetFileDragHover();
    }
  });

  effect(()=>{
    const w=stageWidth();
    const h=stageHeight();
    if(w<=0 || h<=0)return;
    const insets=safeArea();
    const kb=p.keyboardHeight?p.keyboardHeight():keyboardFrame().height;
    untracked(()=>{
      p.store.configureViewport({
        viewportWidth:w,
        viewportHeight:h,
        safeTop:isMobile?insets.top:0,
        safeBottom:isMobile?insets.bottom:0,
        keyboardHeight:isMobile?Math.max(0,kb):0,
        isMobile
      });
    });
  });

  effect(()=>{
    if(motionPaused())return;
    let cancelled=false;
    let rafId:number|undefined;
    let lastTime=performance.now();

    const tick=(now:number)=>{
      if(cancelled || disposed)return;
      const dt=Math.max(0,Math.min(50,now-lastTime));
      lastTime=now;
      untracked(()=>{p.store.step(dt);});
      rafId=requestAnimationFrame(tick);
    };
    rafId=requestAnimationFrame(tick);
    return ()=>{
      cancelled=true;
      cancelAnimationFrame(rafId);
    };
  });

  const panResponder=PanResponder.create({
    onStartShouldSetPanResponder:()=>false,
    onMoveShouldSetPanResponder:(_e,g)=>Math.hypot(g.dx,g.dy)>8,
    onPanResponderGrant:()=>{
      dragging.set(true);
      const cur=untracked(p.store.frame);
      dragStartX=cur.x;
      dragStartY=cur.y;
      hapticSelection();
      p.store.startDrag(dragStartX,dragStartY);
    },
    onPanResponderMove:(_e,g)=>{
      p.store.moveDrag(dragStartX+g.dx,dragStartY+g.dy);
    },
    onPanResponderRelease:(_e,g)=>{
      dragging.set(false);
      hapticImpact('light');
      p.store.toss(g.vx,g.vy);
    },
    onPanResponderTerminate:()=>{
      dragging.set(false);
      p.store.toss(0,0);
    }
  });

  const orbPanResponder=PanResponder.create({
    onStartShouldSetPanResponder:()=>false,
    onMoveShouldSetPanResponder:(_e,g)=>Math.hypot(g.dx,g.dy)>6,
    onPanResponderGrant:()=>{
      const toy=untracked(p.store.activeToy);
      if(!toy || toy.kind!=='orb')return;
      draggingOrb.set(true);
      orbDragStartX=toy.x;
      orbDragStartY=toy.y;
      hapticSelection();
    },
    onPanResponderMove:(_e,g)=>{
      p.store.moveToy(orbDragStartX+g.dx,orbDragStartY+g.dy);
    },
    onPanResponderRelease:(_e,g)=>{
      draggingOrb.set(false);
      hapticImpact('light');
      const vx=Math.abs(g.vx)>25?g.vx*1.15:(g.dx>=0?240:-240);
      const vy=Math.abs(g.vy)>25?g.vy*1.15:-280;
      p.store.tossToy(vx,vy,{x:orbDragStartX+g.dx,y:orbDragStartY+g.dy});
    },
    onPanResponderTerminate:()=>{
      draggingOrb.set(false);
    }
  });

  function handleOrbPress(){
    if(untracked(draggingOrb))return;
    const toy=untracked(p.store.activeToy);
    if(!toy || toy.kind!=='orb')return;
    hapticImpact('light');
    const dir=toy.x<Math.max(180,untracked(stageWidth)*0.5)?1:-1;
    p.store.tossToy(dir*280,-340,{x:toy.x,y:toy.y});
  }

  function handlePress(e:PressEvent){
    if(untracked(dragging))return;
    if(e.clickCount>=2){
      hapticSelection();
      p.store.openInteraction('whisper');
      return;
    }
    hapticImpact('soft');
    p.store.pet();
  }

  function handleLongPress(){
    if(untracked(dragging))return;
    hapticSelection();
    p.store.openInteraction('whisper');
  }

  function handleContextMenu(e:ContextMenuEvent){
    if(!desktopAvailable)return;
    const mode=untracked(p.store.focusMode);
    const activeToy=untracked(p.store.activeToy);
    const canPlayToy=mode==='active' && !untracked(p.store.reduceMotion);
    const modeItem=(target:PetFocusMode):MenuItem=>({
      label:petFocusModeLabel(target),
      checked:mode===target,
      onSelect:()=>p.store.setFocusMode(target)
    });
    const items:(MenuItem|false)[]=[
      {label:'打开耳语与猫灵手账',onSelect:()=>p.store.openInteraction('whisper')},
      {label:'查看叼回的纸条',onSelect:()=>p.store.openInteraction('gifts')},
      {label:'派猫灵去仓库溜达',disabled:untracked(p.store.foraging) || !untracked(p.store.activeRepo),onSelect:()=>void p.store.forage(true)},
      {label:'投喂剪贴板内容',disabled:untracked(p.store.thinking),onSelect:()=>void feedPetFromClipboard(p.store)},
      {type:'separator'},
      {label:'极光激光点',checked:activeToy?.kind==='laser',disabled:!canPlayToy,onSelect:()=>p.store.startToy('laser')},
      {label:'星核毛线球',checked:activeToy?.kind==='orb',disabled:!canPlayToy,onSelect:()=>p.store.startToy('orb')},
      !!activeToy && {label:'收起逗猫玩具',onSelect:()=>p.store.stopToy()},
      {type:'separator'},
      modeItem('active'),
      modeItem('edge'),
      modeItem('hidden'),
      !!p.onToggleEscape && {type:'separator'},
      !!p.onToggleEscape && {
        label:untracked(p.store.escaped)?'回到 Avaloon 窗内':'破壁跃出到桌面悬浮',
        onSelect:()=>p.onToggleEscape?.()
      }
    ];
    void DesktopMenu.popup(items,e.pagePosition);
  }

  function handleDropValue(value:unknown){
    feedHover.set(false);
    const payload=extractFeedFromDrag(value);
    if(!payload)return;
    hapticNotify('success');
    void p.store.feed(payload);
  }

  function handleFileDragEnter(){
    fileDragActive=true;
    if(!untracked(feedHover))feedHover.set(true);
  }

  function handleFileDragOver(e:{position:{x:number;y:number}}){
    fileDragActive=true;
    if(!untracked(feedHover))feedHover.set(true);
    const f=untracked(p.store.frame);
    const m=untracked(spriteMetrics);
    const stageX=f.x-m.hitboxW*0.5+e.position.x;
    const stageY=f.y-m.hitboxH+m.hitboxBottomOffset+e.position.y;
    if(Number.isFinite(stageX) && Number.isFinite(stageY)){
      p.store.setPointer(stageX,stageY,true);
    }
  }

  function resetFileDragHover(){
    if(untracked(feedHover))feedHover.set(false);
    if(fileDragActive){
      fileDragActive=false;
      p.store.setPointer(0,0,false);
    }
  }

  function handleFileDrop(e:{uris:string[];links:string[];files:{name:string;type:string;size:number}[]}){
    resetFileDragHover();
    const firstFile=e.files[0];
    const firstUri=e.uris[0];
    const firstLink=e.links[0];
    if(firstFile){
      hapticNotify('success');
      void p.store.feed({
        kind:'file',
        content:`投喂文件 ${firstFile.name} (${firstFile.type || 'unknown'}, ${firstFile.size} B)`,
        filePath:firstFile.name
      });
      return;
    }
    if(firstUri){
      const name=firstUri.split(/[\\/]/).pop() || firstUri;
      hapticNotify('success');
      void p.store.feed({kind:'file',content:`投喂本地文件 ${name}`,filePath:firstUri});
      return;
    }
    if(firstLink){
      hapticNotify('success');
      void p.store.feed({kind:'text',content:`投喂链接 ${firstLink}`});
    }
  }

  const bubblePos=computed(()=>{
    const f=p.store.frame();
    const m=spriteMetrics();
    const w=Math.max(300,stageWidth());
    const minTop=(isMobile?safeArea().top:0)+space.sm;
    const left=Math.max(space.sm,Math.min(w-BUBBLE_MAX_W-space.sm,f.x-BUBBLE_MAX_W*0.5));
    const top=Math.max(minTop,f.y-m.bubbleOffsetY);
    return {left,top};
  });

  const giftPillSize=signal({width:108,height:28});
  let giftSide:'right'|'left'|'center'='right';
  const giftPillPos=computed(()=>{
    const {x,y}=p.store.frame();
    const m=spriteMetrics();
    const {width,height}=giftPillSize();
    const insets=isMobile?safeArea():null;
    const kb=isMobile?Math.max(0,p.keyboardHeight?.()??keyboardFrame().height):0;
    const minLeft=(insets?.left??0)+space.sm;
    const maxLeft=stageWidth()-(insets?.right??0)-space.sm-width;
    const minTop=(insets?.top??0)+space.sm;
    const maxTop=stageHeight()-(insets?.bottom??0)-kb-space.sm-height;

    // Allow for the tail on either side and a small buffer before switching back.
    const offset=m.sideClearance+space.sm;
    const rightX=x+offset;
    const leftX=x-offset-width;
    const rightBuffer=giftSide==='right'?0:space.md;
    const leftBuffer=giftSide==='center'?space.sm:0;
    if(rightX+rightBuffer<=maxLeft)giftSide='right';
    else if(leftX-leftBuffer>=minLeft)giftSide='left';
    else giftSide='center';

    const left=giftSide==='right'?rightX:giftSide==='left'?leftX:x-width/2;
    let top=y-m.giftPillOffsetY;
    if(giftSide==='center'){
      const above=y-m.visualHeight-space.sm-height;
      const below=y+m.hitboxBottomOffset+space.sm;
      top=above>=minTop || above-minTop>=maxTop-below?above:below;
    }
    return {
      left:Math.max(minLeft,Math.min(maxLeft,left)),
      top:Math.max(minTop,Math.min(maxTop,top))
    };
  });

  const activeOrb=computed(()=>{
    const toy=p.store.activeToy();
    return toy && toy.kind==='orb'?toy:null;
  });

  const hoveredWisp=computed(()=>{
    const id=hoveredWispId();
    if(!id)return null;
    const wisp=p.store.frame().wisps.find(item=>item.id===id);
    if(!wisp)return null;
    const meta=p.store.wispMetaById().get(id);
    const w=Math.max(300,stageWidth());
    const minTop=(isMobile?safeArea().top:0)+space.sm;
    const left=Math.max(space.sm,Math.min(w-WISP_LABEL_MAX_W-space.sm,wisp.x-WISP_LABEL_MAX_W*0.5));
    const top=Math.max(minTop,wisp.y-52);
    const status=wisp.state==='error'
      ? (meta?.error || '执行异常')
      : (wisp.sleeping || meta?.sleeping)
        ? (meta?.stage || '休眠等待')
        : wisp.state==='done'
          ? '已完成'
          : (meta?.stage || '运行中');
    const tone:'danger'|'warning'|'primary'=wisp.state==='error'
      ? 'danger'
      : (wisp.sleeping || meta?.sleeping)?'warning':'primary';
    return {
      id,
      title:meta?.title || id,
      status,
      tone,
      left,
      top
    };
  });

  return <If when={active()}>
    <View testID="pet-stage-overlay"
      onLayout={e=>{
        const w=e.bounds.size.width;
        const h=e.bounds.size.height;
        if(w>0 && Math.abs(w-untracked(stageWidth))>0.5)stageWidth.set(w);
        if(h>0 && Math.abs(h-untracked(stageHeight))>0.5)stageHeight.set(h);
      }}
      style={{
        position:'absolute',
        left:0,
        top:0,
        right:0,
        bottom:0,
        zIndex:28,
        pointerEvents:'box-none'
      }}>
      <PetTrailCanvas
        width={stageWidth}
        height={stageHeight}
        frame={p.store.frame}
        paused={motionPaused}/>

      <View accessible={false}
        style={{
          position:'absolute',
          left:p.store.frame().x-spriteMetrics().anchorX,
          top:p.store.frame().y-spriteMetrics().anchorY,
          width:spriteMetrics().size,
          height:spriteMetrics().size,
          pointerEvents:'none'
        }}>
        <PetSprite
          frame={p.store.frame}
          metrics={spriteMetrics}
          accessories={p.store.equippedAccessories}
          languageHint={()=>p.store.impression()?.languageHint??''}
          feedHover={feedHover}
          paused={motionPaused}/>
      </View>

      <View testID="pet-hitbox"
        accessible
        role="button"
        accessibilityLabel={`${p.store.profile().name} 猫灵，点按抚摸，双击打开耳语与手账`}
        panActivation={isMobile?{activeOffsetX:12,activeOffsetY:16}:undefined}
        onPress={handlePress}
        onLongPress={handleLongPress}
        onContextMenu={handleContextMenu}
        canDrop={v=>extractFeedFromDrag(v)!==null}
        onDragEnter={()=>{feedHover.set(true);}}
        onDragLeave={()=>{feedHover.set(false);}}
        onDrop={e=>handleDropValue(e.value)}
        onFileDragEnter={handleFileDragEnter}
        onFileDragOver={handleFileDragOver}
        onFileDragLeave={resetFileDragHover}
        onFileDrop={handleFileDrop}
        {...panResponder.panHandlers}
        style={{
          position:'absolute',
          left:p.store.frame().x-spriteMetrics().hitboxW*0.5,
          top:p.store.frame().y-spriteMetrics().hitboxH+spriteMetrics().hitboxBottomOffset,
          width:spriteMetrics().hitboxW,
          height:spriteMetrics().hitboxH,
          pointerEvents:'auto'
        }}/>

      <Each of={p.store.frame().wisps} key={w=>w.id}>{w=>{
        const tip=computed(()=>{
          const meta=p.store.wispMetaById().get(w().id);
          const title=meta?.title || w().id;
          const status=w().state==='error'
            ? (meta?.error || '执行异常')
            : (w().sleeping || meta?.sleeping)
              ? (meta?.stage || '休眠等待')
              : w().state==='done'
                ? '已完成'
                : (meta?.stage || '运行中');
          return `${title} · ${status}`;
        });
        return <Button
          testID={'pet-wisp-'+w().id}
          accessibilityLabel={`子任务分身 ${tip()}，点击查看详情`}
          tooltip={tooltip(tip())}
          onMouseEnter={()=>{hoveredWispId.set(w().id);}}
          onMouseLeave={()=>{if(untracked(hoveredWispId)===w().id)hoveredWispId.set(null);}}
          onPress={()=>{
            hapticSelection();
            hoveredWispId.set(null);
            p.store.inspectWispTask(w().id);
          }}
          class={'rounded-full '+focusRingClass}
          style={{
            position:'absolute',
            left:w().x-WISP_HIT_SIZE*0.5,
            top:w().y-WISP_HIT_SIZE*0.5,
            width:WISP_HIT_SIZE,
            height:WISP_HIT_SIZE,
            backgroundColor:'transparent',
            pointerEvents:'auto'
          }}/>;
      }}</Each>

      <If when={hoveredWisp()}>
        {info=><View testID="pet-wisp-tooltip"
          class="px-2.5 py-1.5 gap-0.5"
          style={{
            position:'absolute',
            left:info().left,
            top:info().top,
            maxWidth:WISP_LABEL_MAX_W,
            borderRadius:radius.popup,
            ...popupSurface(),
            pointerEvents:'none'
          }}>
          <View class="flex-row items-center gap-1.5" style={{minWidth:0}}>
            <View class="shrink-0"><StatusDot tone={info().tone}/></View>
            <Text class={`flex-1 ${typeClass.micro} font-semibold text-foreground`}
              style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {info().title}
            </Text>
          </View>
          <Text class={`${typeClass.micro} text-muted-foreground`}
            style={{numberOfLines:1,textOverflow:'ellipsis'}}>
            {info().status}
          </Text>
        </View>}
      </If>

      <If when={activeOrb()}>
        {orb=><View testID="pet-toy-orb-hitbox"
          accessible
          role="button"
          accessibilityLabel="星核毛线球，点击拍飞或拖拽抛掷，右键收起"
          onPress={handleOrbPress}
          onContextMenu={e=>{
            if(!desktopAvailable)return;
            void DesktopMenu.popup([
              {label:'拍飞毛线球',onSelect:handleOrbPress},
              {label:'收起毛线球',onSelect:()=>p.store.stopToy()}
            ],e.pagePosition);
          }}
          {...orbPanResponder.panHandlers}
          style={{
            position:'absolute',
            left:orb().x-ORB_HIT_SIZE*0.5,
            top:orb().y-ORB_HIT_SIZE*0.5,
            width:ORB_HIT_SIZE,
            height:ORB_HIT_SIZE,
            pointerEvents:'auto'
          }}/>}
      </If>

      <If when={p.store.activeToy()}>
        {toy=><Button testID="pet-toy-stop-pill"
          accessibilityLabel={toy().kind==='laser'?'收起极光激光点':'收起星核毛线球'}
          activeStyle={pressScale()}
          onPress={()=>{hapticSelection();p.store.stopToy();}}
          class={'flex-row items-center gap-1.5 px-2.5 py-1 rounded-full '+focusRingClass}
          style={{
            position:'absolute',
            right:space.md,
            top:(isMobile?safeArea().top:0)+space.md,
            backgroundColor:withAlpha(color.paper,0.92),
            borderWidth:1,
            borderColor:color.tintAccentBorder,
            boxShadow:softShadow(),
            ...pressTransition(true),
            pointerEvents:'auto'
          }}>
          <Glyph name="close" size={11} tone="lead"/>
          <Text class={`${typeClass.micro} font-semibold text-foreground`} style={typeScale.micro}>
            {toy().kind==='laser'?'收起激光点':'收起毛线球'}
          </Text>
        </Button>}
      </If>

      <If when={p.store.bubble()}>
        {item=><View testID="pet-speech-bubble"
          class="gap-1.5 px-3 py-2"
          style={{
            position:'absolute',
            left:bubblePos().left,
            top:bubblePos().top,
            maxWidth:BUBBLE_MAX_W,
            borderRadius:radius.popup,
            ...popupSurface(),
            pointerEvents:'auto'
          }}>
          <View class="flex-row items-start justify-between gap-2">
            <View class="flex-1 flex-row items-start gap-1.5" style={{minWidth:0}}>
              <View class="mt-1 shrink-0">
                <StatusDot tone={item().kind==='alert'?'danger':item().kind==='gift'?'success':'primary'}/>
              </View>
              <Text class={`flex-1 ${typeClass.caption} text-foreground`} style={{minWidth:0}}>
                {item().text}
              </Text>
            </View>
            <IconButton icon="close" size="sm" compact iconSize={12} label="收起猫灵气泡" onPress={p.store.dismissBubble}/>
          </View>
          <If when={Boolean(item().draftSuggestion || item().quoteRef || item().giftId)}>
            <View class="flex-row items-center justify-end gap-1.5 pt-0.5">
              <If when={Boolean(item().giftId)}>
                <Action size="sm" compact variant="tonal" label="查看纸条" onPress={()=>{
                  p.store.dismissBubble();
                  p.store.openInteraction('gifts');
                }}/>
              </If>
              <If when={Boolean(item().draftSuggestion || item().quoteRef)}>
                <Action size="sm" compact variant="primary" label="填入输入框" onPress={()=>p.store.applyBubbleDraft(item())}/>
              </If>
            </View>
          </If>
        </View>}
      </If>

      <If when={p.store.unackedGiftCount()>0 && p.store.focusMode()==='active' && !p.store.bubble()}>
        <View style={{position:'absolute',left:giftPillPos().left,top:giftPillPos().top,pointerEvents:'box-none'}}
          onLayout={e=>{
            const {width,height}=e.bounds.size;
            const prev=untracked(giftPillSize);
            if(width>0 && height>0 && (width!==prev.width || height!==prev.height)){
              giftPillSize.set({width,height});
            }
          }}>
          <Button testID="pet-gift-pill"
            accessibilityLabel={`猫灵叼回了 ${p.store.unackedGiftCount()} 张新纸条`}
            activeStyle={pressScale()}
            onPress={()=>{hapticSelection();p.store.openInteraction('gifts');}}
            class={'flex-row items-center gap-1.5 px-2.5 py-1 rounded-full '+focusRingClass}
            style={{
              backgroundColor:withAlpha(color.paper,0.92),
              borderWidth:1,
              borderColor:color.tintAccentBorder,
              boxShadow:softShadow(),
              ...pressTransition(true),
              pointerEvents:'auto'
            }}>
            <Glyph name="skill" size={12} tone="lead"/>
            <Text class={`${typeClass.micro} font-semibold text-foreground`} style={typeScale.micro}>
              {`纸条 ${p.store.unackedGiftCount()}`}
            </Text>
          </Button>
        </View>
      </If>
    </View>
  </If>;
}
