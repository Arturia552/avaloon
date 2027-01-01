import {cleanup,computed,effect,lifecycle,linkedSignal,Overlay,reduceMotion,safeArea,signal,Text,untracked,windowSize,type ViewStyle} from 'nsh';
import {IconButton} from './Button';
import {StatusDot,Toast,ToastManager,ToastStack,type ToastEntry} from './Primitives';
import {color,elevatedShadow,isMobilePlatform,layoutSpace,mobileFloatingHeaderOffset,radius,space,springCurve,typeClass,type SemanticTone} from './tokens';

type ToastPayload={text:string;tone:SemanticTone};

const TOAST_OVERLAY_Z_INDEX=100;

const manager=new ToastManager();
const entries=signal<ToastEntry[]>([]);
const activeHosts:number[]=[];
const ownerHost=signal<number|undefined>(undefined);
let seq=0;
let hostSeq=0;

function sync(paused=false){
  const res=manager.advance(paused);
  if(res.changed)entries.set(manager.visible(4));
}

/** Enqueues a transient toast notification in the global AppToaster stack. */
export function pushToast(text:string,tone:SemanticTone='default',timeout=3600){
  const id='toast-'+(++seq);
  manager.push(id,{text,tone} satisfies ToastPayload,{timeout});
  entries.set(manager.visible(4));
}

/** Dismisses a specific toast notification by id. */
export function dismissToast(id:string){
  if(manager.dismiss(id))entries.set(manager.visible(4));
}

/** Global toast notification host pausing auto-dismiss timers while backgrounded or hovered. */
export function AppToaster(p:{mobileHeaderHeight?:number}){
  const hostId=++hostSeq;
  activeHosts.push(hostId);
  cleanup(()=>{
    const wasOwner=activeHosts[0]===hostId;
    const idx=activeHosts.indexOf(hostId);
    if(idx>=0)activeHosts.splice(idx,1);
    if(wasOwner && (activeHosts.length>0 || untracked(ownerHost)!==undefined)){
      queueMicrotask(()=>{
        const next=activeHosts[0];
        if(untracked(ownerHost)!==next)ownerHost.set(next);
      });
    }
  });

  const isOwner=computed(()=>(ownerHost()??activeHosts[0])===hostId);
  const expanded=linkedSignal(()=>{void isOwner();return false;});
  const hasEntries=computed(()=>entries().length>0);
  const mobile=isMobilePlatform();
  let wasActive=untracked(lifecycle)==='active';

  effect(()=>{
    const owner=isOwner();
    const active=lifecycle()==='active';
    const resumed=active && !wasActive;
    wasActive=active;
    if(!owner || !active)return;
    if(resumed && untracked(hasEntries)){
      queueMicrotask(()=>{
        if(untracked(isOwner) && untracked(lifecycle)==='active' && untracked(hasEntries)){
          sync(untracked(expanded));
        }
      });
    }
    if(!hasEntries())return;
    const timer=setInterval(()=>sync(expanded()),120);
    cleanup(()=>clearInterval(timer));
  });

  const hostStyle=():ViewStyle=>{
    if(!mobile){
      const viewport=windowSize().width;
      const width=Math.min(320,viewport*0.9);
      return {top:56,left:(viewport-width)/2,width,zIndex:TOAST_OVERLAY_Z_INDEX,pointerEvents:'box-none'};
    }
    const insets=safeArea();
    const available=Math.max(0,windowSize().width-insets.left-insets.right-space.lg*2);
    return {
      top:(p.mobileHeaderHeight || mobileFloatingHeaderOffset(insets.top))+space.sm,
      right:insets.right+space.lg,
      width:available>0?Math.min(320,available):320,
      maxWidth:available>0?available:'90%',
      zIndex:TOAST_OVERLAY_Z_INDEX,
      pointerEvents:'box-none'
    };
  };

  return <If when={isOwner() && entries().length>0}>
    <Overlay style={hostStyle()}>
      <ToastStack placement={mobile?'topRight':'topCenter'} class="w-full"
        onExpandedChange={e=>expanded.set(e.expanded)}
        onCancel={()=>{const newest=entries().at(-1);if(newest)dismissToast(newest.id);}}>
        <Each of={entries()} key={item=>item.id}>
          {item=>{
            const payload=()=>item().value as ToastPayload;
            return <Toast transitionStatus={item().status}
              role={payload().tone==='danger' || payload().tone==='warning'?'alert':'status'}
              accessibilityLabel={payload().text}
              onDismissRequest={()=>dismissToast(item().id)}
              class={`w-full flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} bg-popover`+(reduceMotion()?'':' transition')}
              startingClass={reduceMotion()?'opacity-0':'opacity-0 -translate-y-2'}
              endingClass={reduceMotion()?'opacity-0':'opacity-0 translate-x-4'}
              swipingClass="transition-none"
              style={{
                borderRadius:radius.popup,
                ...(!mobile?{borderWidth:1,borderColor:color.surfaceHairline}:{}),
                boxShadow:elevatedShadow(),
                ...(!reduceMotion()?{transitionTimingFunction:springCurve}:{})
              }}>
              <StatusDot tone={payload().tone}/>
              <Text class={`flex-1 ${typeClass.label} text-foreground`} style={{minWidth:0,numberOfLines:3,textOverflow:'ellipsis'}}>
                {payload().text}
              </Text>
              <IconButton size="sm" compact={!mobile} touch={mobile} icon="close" label="关闭提示" onPress={()=>dismissToast(item().id)}/>
            </Toast>;
          }}
        </Each>
      </ToastStack>
    </Overlay>
  </If>;
}
