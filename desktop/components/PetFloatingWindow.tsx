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
  type PressEvent,
  type Signal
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
import {
  petFocusModeLabel,
  type PetDesktopWindowRect,
  type PetFocusMode,
  type PetLandmark
} from '../../shared/pet';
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
  activeDisplayId?:Signal<string|null>;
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
const DRAG_CROSS_MARGIN=12;
const DRAG_CROSS_COOLDOWN_MS=240;
const AUTO_CROSS_COOLDOWN_MS=2_200;
const EDGE_WALK_HOLD_MS=320;
const FOLLOW_DISPLAY_HOLD_MS=1_600;
const STANDALONE_CANVAS_TITLE_MARKER='Avalonz 画布';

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

function pointInBounds(x:number,y:number,b:Bounds):boolean{
  return x>=b.origin.x && x<b.origin.x+b.size.width
    && y>=b.origin.y && y<b.origin.y+b.size.height;
}

/** Identifies Avalonz standalone canvas windows so the floating pet can perch on their top edge. */
export function isStandaloneCanvasWindowTitle(title?:string|null):boolean{
  return typeof title==='string' && title.includes(STANDALONE_CANVAS_TITLE_MARKER);
}

/** Checks whether a Win32 foreground window is eligible for floating pet top-edge perching. */
export function isPerchableForegroundWindow(
  fg:PetDesktopWindowRect|null|undefined
):fg is PetDesktopWindowRect{
  if(!fg || fg.minimized || fg.width<160 || fg.height<48)return false;
  return !fg.isOwnProcess || isStandaloneCanvasWindowTitle(fg.title);
}

/** Finds the display containing screen point `(x, y)` (preferring visibleBounds over full bounds). */
export function resolveDisplayAtPoint(all:readonly Display[],x:number,y:number):Display|null{
  if(!all.length || !Number.isFinite(x) || !Number.isFinite(y))return null;
  return all.find(d=>pointInBounds(x,y,d.visibleBounds))
    ?? all.find(d=>pointInBounds(x,y,d.bounds))
    ?? null;
}

/** Resolves the active display matching preferredDisplayId, main window center, or primary screen. */
export function resolveTargetDisplay(
  all:readonly Display[],
  mainBounds:Bounds|null,
  preferredDisplayId?:string|null
):Display|null{
  if(!all.length)return null;
  if(preferredDisplayId){
    const preferred=all.find(d=>d.id===preferredDisplayId);
    if(preferred)return preferred;
  }
  if(mainBounds && mainBounds.size.width>0 && mainBounds.size.height>0){
    const cx=mainBounds.origin.x+mainBounds.size.width*0.5;
    const cy=mainBounds.origin.y+mainBounds.size.height*0.5;
    const hit=resolveDisplayAtPoint(all,cx,cy);
    if(hit)return hit;
  }
  return all.find(d=>d.primary)??all[0]??null;
}

/** Selects the active display workArea (excluding taskbar) matching preferred display, main window, or primary screen. */
export function resolveTargetDisplayWorkArea(
  all:readonly Display[],
  mainBounds:Bounds|null,
  preferredDisplayId?:string|null
):Bounds{
  return resolveTargetDisplay(all,mainBounds,preferredDisplayId)?.visibleBounds??FALLBACK_WORK_AREA;
}

function clipWindowToLocalLandmark(id:string,rect:Bounds,area:Bounds):PetLandmark|null{
  if(!boundsIntersect(rect,area))return null;
  const ox=area.origin.x;
  const oy=area.origin.y;
  const left=Math.max(rect.origin.x,ox);
  const right=Math.min(rect.origin.x+rect.size.width,ox+area.size.width);
  const width=right-left;
  if(width<120)return null;
  if(rect.origin.y<oy+44 || rect.origin.y>oy+area.size.height-48)return null;
  const localY=clamp(rect.origin.y-oy,52,Math.max(52,area.size.height-48));
  const localH=Math.max(48,Math.min(rect.size.height,area.size.height-localY));
  return {
    id,
    kind:'external-window',
    x:left-ox,
    y:localY,
    width,
    height:localH
  };
}

/** Seamlessly transitions the pet from main window coordinates out to the desktop overlay window. */
export function escapePetToDesktop(
  store:PetStore,
  mainBounds:Bounds|null,
  activeDisplayId?:Signal<string|null>
){
  const all=untracked(displays);
  const targetDisplay=resolveTargetDisplay(all,mainBounds);
  const area=targetDisplay?.visibleBounds??FALLBACK_WORK_AREA;
  activeDisplayId?.set(targetDisplay?.id??null);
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
export function returnPetToMainWindow(
  store:PetStore,
  mainBounds:Bounds|null,
  activeDisplayId?:Signal<string|null>
){
  const preferredId=activeDisplayId?untracked(activeDisplayId):null;
  const area=resolveTargetDisplayWorkArea(untracked(displays),mainBounds,preferredId);
  const frame=untracked(store.frame);
  store.setEscaped(false);
  store.setLandmarks([]);
  activeDisplayId?.set(null);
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
  const localDisplayId=signal<string|null>(null);
  const activeDisplayId=p.activeDisplayId??localDisplayId;
  const dragging=signal(false);
  let dragStartX=0;
  let dragStartY=0;
  let dragSensorOffsetX=0;
  let dragSensorOffsetY=0;
  let dragUsingSensor=false;
  let lastDisplaySwitchAt=0;
  let pendingEdgeDir:-1|0|1=0;
  let pendingEdgeSince=0;
  let pendingFollowDisplayId:string|null=null;
  let pendingFollowSince=0;
  let disposed=false;
  cleanup(()=>{disposed=true;overlayWin=undefined;});

  const activeDisplay=computed(()=>resolveTargetDisplay(displays(),p.mainWindowBounds(),activeDisplayId()));
  const workArea=computed(()=>activeDisplay()?.visibleBounds??FALLBACK_WORK_AREA);
  const sensorActive=computed(()=>desktopAvailable && p.store.escaped() && p.store.enabled() && p.store.focusMode()!=='hidden');
  const windowOpen=computed(()=>sensorActive() && !p.store.fullscreenDuck());

  function switchOverlayDisplay(
    nextDisplay:Display,
    nextLocalX:number,
    nextLocalY:number,
    opts?:{pose?:'dragged'|'hop'|'peek';tossVx?:number;tossVy?:number}
  ){
    const nextArea=nextDisplay.visibleBounds;
    const clampedX=clamp(nextLocalX,48,Math.max(64,nextArea.size.width-48));
    const clampedY=clamp(nextLocalY,72,Math.max(88,nextArea.size.height-6));
    lastDisplaySwitchAt=Date.now();
    pendingEdgeDir=0;
    pendingEdgeSince=0;
    pendingFollowDisplayId=null;
    pendingFollowSince=0;
    activeDisplayId.set(nextDisplay.id);
    overlayWin?.setBounds({origin:nextArea.origin,size:nextArea.size});
    p.store.setLandmarks([]);
    p.store.configureViewport({
      viewportWidth:nextArea.size.width,
      viewportHeight:nextArea.size.height,
      safeTop:0,
      safeBottom:0,
      keyboardHeight:0,
      isMobile:false
    });
    const pose=opts?.pose??'hop';
    p.store.signalEngine({
      kind:'jump_to',
      targetX:clampedX,
      targetY:clampedY,
      pose
    });
    if(pose==='dragged'){
      // Re-engage physics drag state without emitting a duplicate /pet/interact RPC.
      p.store.signalEngine({kind:'drag_start',targetX:clampedX,targetY:clampedY});
    }else if(!untracked(p.store.reduceMotion) && (opts?.tossVx || opts?.tossVy)){
      p.store.toss(opts.tossVx??0,opts.tossVy??0);
    }
  }

  // Keep polling Win32 desktop sensor while escaped even if fullscreen temporarily hides the window.
  effect(()=>{
    if(!sensorActive())return;
    let idleForageSent=false;
    let lastLandmarkSig='';

    const pollOnce=()=>{
      if(disposed)return;
      const now=Date.now();
      const snap=p.store.pollDesktopSensor();
      const all=untracked(displays);
      let curDisplay=untracked(activeDisplay);
      let area=curDisplay?.visibleBounds??FALLBACK_WORK_AREA;

      if(all.length>1 && curDisplay && !untracked(dragging) && now-lastDisplaySwitchAt>=AUTO_CROSS_COOLDOWN_MS){
        let switched=false;

        // 1. Autonomous edge-walk crossing onto an adjacent monitor.
        if(untracked(p.store.focusMode)==='active'){
          const frame=untracked(p.store.frame);
          const nearRight=frame.x>=area.size.width-58 && frame.facing>0 && (frame.pose==='walk' || frame.pose==='run' || frame.pose==='hop' || frame.vx>15);
          const nearLeft=frame.x<=58 && frame.facing<0 && (frame.pose==='walk' || frame.pose==='run' || frame.pose==='hop' || frame.vx<-15);
          const dir:-1|0|1=nearRight?1:nearLeft?-1:0;
          if(dir!==0){
            const probeX=dir>0?area.origin.x+area.size.width+24:area.origin.x-24;
            const probeY=area.origin.y+clamp(frame.y,48,Math.max(48,area.size.height-48));
            const neighbor=resolveDisplayAtPoint(all,probeX,probeY);
            if(neighbor && neighbor.id!==curDisplay.id){
              if(pendingEdgeDir!==dir){
                pendingEdgeDir=dir;
                pendingEdgeSince=now;
              }else if(now-pendingEdgeSince>=EDGE_WALK_HOLD_MS){
                const nextArea=neighbor.visibleBounds;
                const nextX=dir>0?64:Math.max(64,nextArea.size.width-64);
                const nextY=clamp(area.origin.y+frame.y-nextArea.origin.y,72,Math.max(88,nextArea.size.height-10));
                switchOverlayDisplay(neighbor,nextX,nextY,{pose:'hop',tossVx:dir*110,tossVy:-135});
                curDisplay=neighbor;
                area=nextArea;
                lastLandmarkSig='';
                switched=true;
              }
            }else{
              pendingEdgeDir=0;
              pendingEdgeSince=0;
            }
          }else{
            pendingEdgeDir=0;
            pendingEdgeSince=0;
          }
        }

        // 2. Smart follow onto another monitor hosting both the cursor and an active external/canvas window.
        if(
          !switched
          && snap?.available
          && snap.idleMs<15_000
          && !untracked(()=>p.attention?.())
          && isPerchableForegroundWindow(snap.foregroundWindow)
        ){
          const fg=snap.foregroundWindow;
          const fgDisplay=resolveDisplayAtPoint(all,fg.x+fg.width*0.5,fg.y+fg.height*0.5);
          const cursorDisplay=resolveDisplayAtPoint(all,snap.cursorX,snap.cursorY);
          if(fgDisplay && cursorDisplay && fgDisplay.id===cursorDisplay.id && fgDisplay.id!==curDisplay.id){
            if(pendingFollowDisplayId!==fgDisplay.id){
              pendingFollowDisplayId=fgDisplay.id;
              pendingFollowSince=now;
            }else if(now-pendingFollowSince>=FOLLOW_DISPLAY_HOLD_MS){
              const nextArea=fgDisplay.visibleBounds;
              const movingRight=nextArea.origin.x>=area.origin.x;
              const fgLocalLeft=clamp(fg.x-nextArea.origin.x+48,64,Math.max(64,nextArea.size.width-64));
              const fgLocalRight=clamp(fg.x+fg.width-nextArea.origin.x-48,64,Math.max(64,nextArea.size.width-64));
              const nextX=movingRight?fgLocalLeft:fgLocalRight;
              const nextY=fg.y>=nextArea.origin.y+24 && fg.y<=nextArea.origin.y+nextArea.size.height-64
                ? fg.y-nextArea.origin.y
                : Math.max(88,nextArea.size.height-24);
              switchOverlayDisplay(fgDisplay,nextX,nextY,{
                pose:'hop',
                tossVx:(movingRight?1:-1)*85,
                tossVy:-145
              });
              curDisplay=fgDisplay;
              area=nextArea;
              lastLandmarkSig='';
            }
          }else{
            pendingFollowDisplayId=null;
            pendingFollowSince=0;
          }
        }else if(!switched){
          pendingFollowDisplayId=null;
          pendingFollowSince=0;
        }
      }

      const ox=area.origin.x;
      const oy=area.origin.y;
      const landmarks:PetLandmark[]=[];

      // Unified local coordinate conversion across ALL displays (primary and secondary).
      if(snap && snap.available){
        p.store.setPointer(snap.cursorX-ox,snap.cursorY-oy,true);
        const fg=snap.foregroundWindow;
        if(isPerchableForegroundWindow(fg)){
          const fgBounds:Bounds={origin:{x:fg.x,y:fg.y},size:{width:fg.width,height:fg.height}};
          const landmarkId=isStandaloneCanvasWindowTitle(fg.title)
            ? 'avalonz-canvas-window'
            : 'external-window-local';
          const localLandmark=clipWindowToLocalLandmark(landmarkId,fgBounds,area);
          if(localLandmark)landmarks.push(localLandmark);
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
      if(untracked(p.mainWindowVisible) && mb && mb.size.width>=200){
        const mainLandmark=clipWindowToLocalLandmark('avalonz-main',mb,area);
        if(mainLandmark)landmarks.push(mainLandmark);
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
      pendingEdgeDir=0;
      pendingEdgeSince=0;
      pendingFollowDisplayId=null;
      pendingFollowSince=0;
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

  // Sync live screen-capture exclusion whenever hideInCapture toggles while escaped.
  effect(()=>{
    const allowCapture=!p.store.hideInCapture();
    if(!windowOpen())return;
    untracked(()=>{
      overlayWin?.set({capture:allowCapture});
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
      const area=untracked(workArea);
      const snap=p.store.pollDesktopSensor();
      if(snap && snap.available){
        dragUsingSensor=true;
        dragSensorOffsetX=cur.x-(snap.cursorX-area.origin.x);
        dragSensorOffsetY=cur.y-(snap.cursorY-area.origin.y);
      }else{
        dragUsingSensor=false;
      }
      p.store.startDrag(dragStartX,dragStartY);
    },
    onPanResponderMove:(_e,g)=>{
      const all=untracked(displays);
      const curDisplay=untracked(activeDisplay);
      const area=curDisplay?.visibleBounds??FALLBACK_WORK_AREA;
      if(dragUsingSensor){
        const snap=p.store.pollDesktopSensor();
        if(snap && snap.available){
          const globalX=snap.cursorX+dragSensorOffsetX;
          const globalY=snap.cursorY+dragSensorOffsetY;
          if(all.length>1 && curDisplay && Date.now()-lastDisplaySwitchAt>=DRAG_CROSS_COOLDOWN_MS){
            const cursorDisplay=resolveDisplayAtPoint(all,snap.cursorX,snap.cursorY);
            if(cursorDisplay && cursorDisplay.id!==curDisplay.id){
              const nextArea=cursorDisplay.visibleBounds;
              const nextX=clamp(globalX-nextArea.origin.x,36,Math.max(48,nextArea.size.width-36));
              const nextY=clamp(globalY-nextArea.origin.y,64,Math.max(76,nextArea.size.height-6));
              switchOverlayDisplay(cursorDisplay,nextX,nextY,{pose:'dragged'});
              return;
            }
          }
          p.store.moveDrag(globalX-area.origin.x,globalY-area.origin.y);
          return;
        }
      }
      const rawLocalX=dragStartX+g.dx;
      const rawLocalY=dragStartY+g.dy;
      if(all.length>1 && curDisplay && Date.now()-lastDisplaySwitchAt>=DRAG_CROSS_COOLDOWN_MS){
        const outsideEdge=rawLocalX<-DRAG_CROSS_MARGIN
          || rawLocalX>area.size.width+DRAG_CROSS_MARGIN
          || rawLocalY<-DRAG_CROSS_MARGIN
          || rawLocalY>area.size.height+DRAG_CROSS_MARGIN;
        if(outsideEdge){
          const globalX=area.origin.x+rawLocalX;
          const globalY=area.origin.y+rawLocalY;
          const nextDisplay=resolveDisplayAtPoint(all,globalX,globalY);
          if(nextDisplay && nextDisplay.id!==curDisplay.id){
            const nextArea=nextDisplay.visibleBounds;
            const nextX=clamp(globalX-nextArea.origin.x,36,Math.max(48,nextArea.size.width-36));
            const nextY=clamp(globalY-nextArea.origin.y,64,Math.max(76,nextArea.size.height-6));
            dragStartX=nextX-g.dx;
            dragStartY=nextY-g.dy;
            switchOverlayDisplay(nextDisplay,nextX,nextY,{pose:'dragged'});
            return;
          }
        }
      }
      p.store.moveDrag(rawLocalX,rawLocalY);
    },
    onPanResponderRelease:(_e,g)=>{
      dragging.set(false);
      dragUsingSensor=false;
      p.store.toss(g.vx,g.vy);
    },
    onPanResponderTerminate:()=>{
      dragging.set(false);
      dragUsingSensor=false;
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
    const hideCapture=untracked(p.store.hideInCapture);
    const allDisplays=untracked(displays);
    const curDisp=untracked(activeDisplay);
    const nextDisplay=allDisplays.length>1
      ? allDisplays[(Math.max(0,allDisplays.findIndex(d=>d.id===curDisp?.id))+1)%allDisplays.length]
      : null;
    const modeItem=(target:PetFocusMode):MenuItem=>({
      label:petFocusModeLabel(target),
      checked:mode===target,
      onSelect:()=>p.store.setFocusMode(target)
    });
    const mainVisible=untracked(p.mainWindowVisible);
    const items:(MenuItem|false)[]=[
      !mainVisible && {label:'唤回 Avalonz 主窗口',onSelect:()=>{p.onDismissAttention?.();p.onRecallMain();}},
      {label:'跳回 Avalonz 窗内',onSelect:()=>p.onReturnToWindow()},
      !!nextDisplay && {
        label:`跳到下一块屏幕${nextDisplay.name?` (${nextDisplay.name})`:''}`,
        onSelect:()=>{
          const nextArea=nextDisplay.visibleBounds;
          switchOverlayDisplay(nextDisplay,nextArea.size.width*0.5,Math.max(96,nextArea.size.height-28),{
            pose:'hop',
            tossVy:-140
          });
        }
      },
      {type:'separator'},
      {label:'打开耳语与猫灵手账',onSelect:()=>{p.onDismissAttention?.();p.onRecallMain();p.store.openInteraction('whisper');}},
      {label:'派猫灵去仓库溜达',disabled:untracked(p.store.foraging) || !untracked(p.store.activeRepo),onSelect:()=>void p.store.forage(true)},
      {label:'录屏/共享屏幕自动隐身',checked:hideCapture,onSelect:()=>p.store.setHideInCapture(!hideCapture)},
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
    kind="overlay"
    open={windowOpen()}
    capture={!p.store.hideInCapture()}
    ref={w=>{
      overlayWin=w;
      const area=untracked(workArea);
      w.setBounds({origin:area.origin,size:area.size});
      w.set({capture:!untracked(p.store.hideInCapture)});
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
          accessories={p.store.equippedAccessories}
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
