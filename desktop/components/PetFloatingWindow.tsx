import {
  PanResponder,
  Text,
  View,
  cleanup,
  computed,
  effect,
  signal,
  untracked,
  type Bounds,
  type ContextMenuEvent,
  type PressEvent
} from 'nsh';
import {
  Menu as DesktopMenu,
  Window,
  displays,
  isAvailable as desktopAvailable,
  type Display,
  type MenuItem,
  type WindowRef
} from 'nsh/desktop';
import {petFocusModeLabel,type PetFocusMode,type PetLandmark} from '../../shared/pet';
import {Action,IconButton,StatusDot,popupSurface,radius,space,typeClass} from '../../shared/ui';
import {
  PET_SPRITE_ANCHOR_X,
  PET_SPRITE_ANCHOR_Y,
  PET_SPRITE_SIZE,
  PetSprite,
  PetTrailCanvas
} from '../../shared/ui/PetCanvas';
import type {PetStore} from '../store/petStore';

export type PetFloatingAttention={
  id:string;
  title:string;
  body:string;
  tone:'primary'|'success'|'warning'|'danger';
  root?:string;
  requirement?:string;
};

export type PetFloatingWindowProps={
  store:PetStore;
  mainWindowBounds:()=>Bounds|null;
  mainWindowVisible:()=>boolean;
  attention?:()=>PetFloatingAttention|null;
  onDismissAttention?:()=>void;
  onRecallMain:(target?:{root?:string;requirement?:string})=>void;
  onReturnToWindow:()=>void;
};

const FALLBACK_WORK_AREA:Bounds={origin:{x:0,y:0},size:{width:1280,height:720}};
const HITBOX_W=72;
const HITBOX_H=70;
const CARD_MAX_W=284;
const SENSOR_POLL_MS=140;
const IDLE_FORAGE_THRESHOLD_MS=300_000;

function clamp(v:number,min:number,max:number):number{
  if(!Number.isFinite(v))return min;
  return Math.max(min,Math.min(max,v));
}

function boundsIntersect(a:Bounds,b:Bounds):boolean{
  return a.origin.x<b.origin.x+b.size.width
    && a.origin.x+a.size.width>b.origin.x
    && a.origin.y<b.origin.y+b.size.height
    && a.origin.y+a.size.height>b.origin.y;
}

/** Selects the active display workArea (excluding taskbar) matching the main window or primary screen. */
export function resolveTargetDisplayWorkArea(all:readonly Display[],mainBounds:Bounds|null):Bounds{
  if(!all.length)return FALLBACK_WORK_AREA;
  if(mainBounds && mainBounds.size.width>0 && mainBounds.size.height>0){
    const cx=mainBounds.origin.x+mainBounds.size.width*0.5;
    const cy=mainBounds.origin.y+mainBounds.size.height*0.5;
    const hit=all.find(d=>
      cx>=d.bounds.origin.x && cx<d.bounds.origin.x+d.bounds.size.width
      && cy>=d.bounds.origin.y && cy<d.bounds.origin.y+d.bounds.size.height
    );
    if(hit)return hit.visibleBounds;
  }
  const primary=all.find(d=>d.primary)??all[0];
  return primary?.visibleBounds??FALLBACK_WORK_AREA;
}

/** Seamlessly transitions the pet from main window coordinates out to the desktop overlay window. */
export function escapePetToDesktop(store:PetStore,mainBounds:Bounds|null){
  const area=resolveTargetDisplayWorkArea(untracked(displays),mainBounds);
  const frame=untracked(store.frame);
  const screenX=mainBounds && mainBounds.size.width>0
    ? mainBounds.origin.x+frame.x
    : area.origin.x+area.size.width-120;
  const screenY=mainBounds && mainBounds.size.height>0
    ? mainBounds.origin.y+frame.y
    : area.origin.y+area.size.height-20;
  const targetX=clamp(screenX-area.origin.x,48,Math.max(64,area.size.width-48));
  const targetY=clamp(screenY-area.origin.y,72,Math.max(88,area.size.height-6));
  store.setLandmarks([]);
  store.setAvoidZones([]);
  store.configureViewport({
    viewportWidth:area.size.width,
    viewportHeight:area.size.height,
    safeTop:0,
    safeBottom:0,
    keyboardHeight:0,
    isMobile:false
  });
  store.setEscaped(true);
  store.signalEngine({kind:'jump_to',targetX,targetY,pose:'hop'});
  if(!untracked(store.reduceMotion)){
    store.toss((frame.facing || 1)*120,-190);
  }
}

/** Seamlessly transitions the pet from desktop overlay coordinates back into the Avalonz main window. */
export function returnPetToMainWindow(store:PetStore,mainBounds:Bounds|null){
  const area=resolveTargetDisplayWorkArea(untracked(displays),mainBounds);
  const frame=untracked(store.frame);
  store.setEscaped(false);
  store.setLandmarks([]);
  if(mainBounds && mainBounds.size.width>120 && mainBounds.size.height>120){
    const targetX=clamp(area.origin.x+frame.x-mainBounds.origin.x,48,mainBounds.size.width-48);
    const targetY=clamp(area.origin.y+frame.y-mainBounds.origin.y,72,mainBounds.size.height-12);
    store.configureViewport({
      viewportWidth:mainBounds.size.width,
      viewportHeight:mainBounds.size.height,
      safeTop:0,
      safeBottom:0,
      keyboardHeight:0,
      isMobile:false
    });
    store.signalEngine({kind:'jump_to',targetX,targetY,pose:'hop'});
    if(!untracked(store.reduceMotion)){
      store.toss(-(frame.facing || 1)*60,-140);
    }
  }
}

/** Windows system-level transparent click-through floating overlay window hosting the escaped pet. */
export function PetFloatingWindow(p:PetFloatingWindowProps){
  let overlayWin:WindowRef|undefined;
  const dragging=signal(false);
  let dragStartX=0;
  let dragStartY=0;
  let disposed=false;
  cleanup(()=>{disposed=true;overlayWin=undefined;});

  const workArea=computed(()=>resolveTargetDisplayWorkArea(displays(),p.mainWindowBounds()));
  const sensorActive=computed(()=>desktopAvailable && p.store.escaped() && p.store.enabled() && p.store.focusMode()!=='hidden');
  const windowOpen=computed(()=>sensorActive() && !p.store.fullscreenDuck());

  // Keep polling Win32 desktop sensor while escaped even if fullscreen temporarily hides the window.
  effect(()=>{
    if(!sensorActive())return;
    let idleForageSent=false;
    let lastLandmarkSig='';

    const pollOnce=()=>{
      if(disposed)return;
      const snap=p.store.pollDesktopSensor();
      const area=untracked(workArea);
      const ox=area.origin.x;
      const oy=area.origin.y;
      const landmarks:PetLandmark[]=[];

      if(snap && snap.available){
        if(ox!==0 || oy!==0){
          p.store.setPointer(snap.cursorX-ox,snap.cursorY-oy,true);
          const fg=snap.foregroundWindow;
          if(fg && !fg.isOwnProcess && !fg.minimized && fg.width>=160){
            const fgBounds:Bounds={origin:{x:fg.x,y:fg.y},size:{width:fg.width,height:fg.height}};
            if(boundsIntersect(fgBounds,area)){
              landmarks.push({
                id:'external-window-local',
                kind:'external-window',
                x:fg.x-ox,
                y:fg.y-oy,
                width:fg.width,
                height:fg.height
              });
            }
          }
        }
        if(snap.idleMs>=IDLE_FORAGE_THRESHOLD_MS){
          if(!idleForageSent && !untracked(p.store.offline) && untracked(p.store.focusMode)==='active'){
            idleForageSent=true;
            void p.store.forage(false);
          }
        }else if(snap.idleMs<30_000){
          idleForageSent=false;
        }
      }

      const mb=untracked(p.mainWindowBounds);
      if(untracked(p.mainWindowVisible) && mb && mb.size.width>=200 && boundsIntersect(mb,area)){
        landmarks.push({
          id:'avalonz-main',
          kind:'external-window',
          x:mb.origin.x-ox,
          y:mb.origin.y-oy,
          width:mb.size.width,
          height:mb.size.height
        });
      }

      const sig=landmarks.map(l=>`${l.id}:${Math.round(l.x)},${Math.round(l.y)},${Math.round(l.width)}`).join('|');
      if(sig!==lastLandmarkSig){
        lastLandmarkSig=sig;
        p.store.setLandmarks(landmarks);
      }
    };

    pollOnce();
    const timer=setInterval(pollOnce,SENSOR_POLL_MS);
    return ()=>{
      clearInterval(timer);
    };
  });

  // Sync transparent overlay bounds and engine viewport with active display workArea.
  effect(()=>{
    if(!windowOpen())return;
    const area=workArea();
    untracked(()=>{
      overlayWin?.setBounds({origin:area.origin,size:area.size});
      p.store.configureViewport({
        viewportWidth:area.size.width,
        viewportHeight:area.size.height,
        safeTop:0,
        safeBottom:0,
        keyboardHeight:0,
        isMobile:false
      });
    });
  });

  // Peek at the bottom-right screen edge whenever tray attention arrives.
  let lastAttentionId='';
  effect(()=>{
    const att=p.attention?.()??null;
    if(!att || !windowOpen()){
      if(!att)lastAttentionId='';
      return;
    }
    if(att.id===lastAttentionId)return;
    lastAttentionId=att.id;
    const area=untracked(workArea);
    untracked(()=>{
      p.store.signalEngine({
        kind:'jump_to',
        targetX:Math.max(64,area.size.width-58),
        targetY:Math.max(88,area.size.height-10),
        pose:'peek',
        mood:att.tone==='danger'?'alert':att.tone==='warning'?'curious':'proud',
        hold:10_000
      });
    });
  });

  // Dedicated 60fps loop independent of main-window focus so the cat stays alive over other apps & in tray.
  effect(()=>{
    if(!windowOpen())return;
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
      p.store.startDrag(dragStartX,dragStartY);
    },
    onPanResponderMove:(_e,g)=>{
      p.store.moveDrag(dragStartX+g.dx,dragStartY+g.dy);
    },
    onPanResponderRelease:(_e,g)=>{
      dragging.set(false);
      p.store.toss(g.vx,g.vy);
    },
    onPanResponderTerminate:()=>{
      dragging.set(false);
      p.store.toss(0,0);
    }
  });

  function handlePress(e:PressEvent){
    if(untracked(dragging))return;
    if(e.clickCount>=2){
      p.onDismissAttention?.();
      p.onRecallMain();
      p.store.openInteraction('whisper');
      return;
    }
    p.store.pet();
  }

  function handleContextMenu(e:ContextMenuEvent){
    if(!desktopAvailable)return;
    const mode=untracked(p.store.focusMode);
    const modeItem=(target:PetFocusMode):MenuItem=>({
      label:petFocusModeLabel(target),
      checked:mode===target,
      onSelect:()=>p.store.setFocusMode(target)
    });
    const mainVisible=untracked(p.mainWindowVisible);
    const items:(MenuItem|false)[]=[
      !mainVisible && {label:'唤回 Avalonz 主窗口',onSelect:()=>{p.onDismissAttention?.();p.onRecallMain();}},
      {label:'跳回 Avalonz 窗内',onSelect:()=>p.onReturnToWindow()},
      {type:'separator'},
      {label:'打开耳语与猫灵手账',onSelect:()=>{p.onDismissAttention?.();p.onRecallMain();p.store.openInteraction('whisper');}},
      {label:'派猫灵去仓库溜达',disabled:untracked(p.store.foraging) || !untracked(p.store.activeRepo),onSelect:()=>void p.store.forage(true)},
      {type:'separator'},
      modeItem('active'),
      modeItem('edge'),
      modeItem('hidden')
    ];
    void DesktopMenu.popup(items,e.pagePosition);
  }

  const cardPos=computed(()=>{
    const f=p.store.frame();
    const w=Math.max(320,workArea().size.width);
    const left=clamp(f.x-CARD_MAX_W*0.5,space.md,Math.max(space.md,w-CARD_MAX_W-space.md));
    const top=Math.max(space.md,f.y-136);
    return {left,top};
  });

  return <If when={desktopAvailable}>
    <Window
    id="pet-overlay"
    open={windowOpen()}
    ref={w=>{
      overlayWin=w;
      const area=untracked(workArea);
      w.setBounds({origin:area.origin,size:area.size});
    }}
    title="Avalonz 共生猫灵"
    frame="none"
    transparent
    shadow={false}
    level="floating"
    taskbar={false}
    focusable={false}
    activate={false}
    resizable={false}
    movable={false}
    minimizable={false}
    maximizable={false}
    closable={false}
    closeOnPress={false}
    workspaces="all"
    pointerEvents="box-none"
    defaultPosition={workArea().origin}
    defaultSize={workArea().size}>
    <View testID="pet-floating-stage"
      style={{
        position:'relative',
        width:'100%',
        height:'100%',
        backgroundColor:'transparent',
        pointerEvents:'box-none'
      }}>
      <PetTrailCanvas
        width={()=>workArea().size.width}
        height={()=>workArea().size.height}
        frame={p.store.frame}
        paused={()=>!windowOpen()}/>

      <View accessible={false}
        style={{
          position:'absolute',
          left:p.store.frame().x-PET_SPRITE_ANCHOR_X,
          top:p.store.frame().y-PET_SPRITE_ANCHOR_Y,
          width:PET_SPRITE_SIZE,
          height:PET_SPRITE_SIZE,
          pointerEvents:'none'
        }}>
        <PetSprite
          frame={p.store.frame}
          accessories={()=>p.store.profile().accessories}
          paused={()=>!windowOpen()}/>
      </View>

      <View testID="pet-floating-hitbox"
        accessible
        role="button"
        accessibilityLabel={`${p.store.profile().name} 桌面悬浮猫灵，单击抚摸，双击唤回主窗口`}
        onPress={handlePress}
        onContextMenu={handleContextMenu}
        {...panResponder.panHandlers}
        style={{
          position:'absolute',
          left:p.store.frame().x-HITBOX_W*0.5,
          top:p.store.frame().y-HITBOX_H+6,
          width:HITBOX_W,
          height:HITBOX_H,
          pointerEvents:'auto'
        }}/>

      <If when={p.attention?.()??null} else={
        <If when={p.store.bubble()}>
          {item=><View testID="pet-floating-bubble"
            class="gap-1.5 px-3 py-2"
            style={{
              position:'absolute',
              left:cardPos().left,
              top:cardPos().top,
              maxWidth:CARD_MAX_W,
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
              <IconButton icon="close" size="sm" compact iconSize={12} label="收起悬浮气泡" onPress={p.store.dismissBubble}/>
            </View>
            <If when={Boolean(item().draftSuggestion || item().quoteRef || item().giftId)}>
              <View class="flex-row items-center justify-end gap-1.5 pt-0.5">
                <If when={Boolean(item().giftId)}>
                  <Action size="sm" compact variant="tonal" label="回窗查看纸条" onPress={()=>{
                    p.store.dismissBubble();
                    p.onRecallMain();
                    p.store.openInteraction('gifts');
                  }}/>
                </If>
                <If when={Boolean(item().draftSuggestion || item().quoteRef)}>
                  <Action size="sm" compact variant="primary" label="回窗填入草稿" onPress={()=>{
                    p.onRecallMain();
                    p.store.applyBubbleDraft(item());
                  }}/>
                </If>
              </View>
            </If>
          </View>}
        </If>
      }>
        {att=><View testID="pet-floating-attention"
          class="gap-1.5 px-3 py-2"
          style={{
            position:'absolute',
            left:cardPos().left,
            top:cardPos().top,
            maxWidth:CARD_MAX_W,
            borderRadius:radius.popup,
            ...popupSurface(),
            pointerEvents:'auto'
          }}>
          <View class="flex-row items-start justify-between gap-2">
            <View class="flex-1 flex-row items-start gap-1.5" style={{minWidth:0}}>
              <View class="mt-1 shrink-0">
                <StatusDot tone={att().tone}/>
              </View>
              <View class="flex-1 gap-0.5" style={{minWidth:0}}>
                <Text class={`${typeClass.label} font-semibold text-foreground`} style={{minWidth:0}}>
                  {att().title}
                </Text>
                <Text class={`${typeClass.caption} text-muted-foreground`} style={{minWidth:0}}>
                  {att().body}
                </Text>
              </View>
            </View>
            <IconButton icon="close" size="sm" compact iconSize={12} label="忽略提醒" onPress={()=>p.onDismissAttention?.()}/>
          </View>
          <View class="flex-row items-center justify-end gap-1.5 pt-0.5">
            <Action size="sm" compact variant="primary" label="打开主窗口"
              onPress={()=>{
                const target=att().root?{root:att().root,requirement:att().requirement}:undefined;
                p.onDismissAttention?.();
                p.onRecallMain(target);
              }}/>
          </View>
        </View>}
      </If>
    </View>
  </Window>
  </If>;
}
