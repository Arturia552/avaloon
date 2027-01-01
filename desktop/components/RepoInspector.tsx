import {Animated,cleanup,computed,createAnimatedValue,effect,keyboardFrame,linkedSignal,reduceMotion,safeArea,signal,Text,untracked,View,type CompositeAnimation,type JSX} from 'nsh';
import {
  Action,AppTab,AppTabs,IconButton,isMotionActive,isMotionLifecycleActive,Toolbar,
  chatLayout,chatType,controlMetrics,fontScalePercent,hapticSelection,
  mobileFloatingHeaderPadBottom,mobileFloatingHeaderPadTop,mobileGlassBottomFadeTail,
  mobileGlassEdgeMask,mobileGlassIslandSurface,mobileGlassTopFadeTail,mobileGlassTopOffset,mobileTouchSize,motion,space,spring,typeClass
} from '../../shared/ui';
import type {BoardPost,RepoInspectorTab,RepoStore} from '../store/repoStore';
import type {OpenPreviewFn} from './AttachmentPreviewDialog';
import {isTaskDiffable} from './inspectorShared';
import {RepoInspectorBoard} from './RepoInspectorBoard';
import {RepoInspectorCanvas} from './RepoInspectorCanvas';
import {RepoInspectorDiff} from './RepoInspectorDiff';
import {RepoInspectorGit} from './RepoInspectorGit';
import {RepoInspectorTasks,selectedInspectorTask} from './RepoInspectorTasks';

const cachedInspectorHeaderHeights=new Map<string,number>();
function rememberInspectorHeaderHeight(key:string,height:number){
  if(cachedInspectorHeaderHeights.size>=16 && !cachedInspectorHeaderHeights.has(key)){
    const oldest=cachedInspectorHeaderHeights.keys().next().value;
    if(oldest!==undefined)cachedInspectorHeaderHeights.delete(oldest);
  }
  cachedInspectorHeaderHeights.set(key,height);
}

export function RepoInspector(p:{
  repo:RepoStore;
  docked:boolean;
  expanded?:boolean;
  defaultTab:()=>RepoInspectorTab;
  canRetro?:()=>boolean;
  onOpenRetro?:()=>void;
  onOpenPreview?:OpenPreviewFn;
  pendingMemoryCount?:()=>number;
  onOpenRepoMemory?:()=>void;
  onPromoteToMemory?:(post:BoardPost)=>void;
  onOpenSettings?:()=>void;
}){
  const r=p.repo;
  const pendingMemoryCount=()=>p.pendingMemoryCount
    ? p.pendingMemoryCount()
    : Math.max(0,Math.trunc(r.snapshot()?.pendingMemoryCount??0));
  const showHistoryTabs=()=>!!r.requirement();
  const showCanvasTab=()=>!!r.requirement() && r.mainView()!=='canvas';
  const showGitTab=()=>!!r.activeRepo();
  const tab=():RepoInspectorTab|null=>{
    const cur=r.activeInspector()?.kind ?? p.defaultTab();
    if(!showHistoryTabs()){
      return showGitTab()?'git':null;
    }
    if(cur==='canvas')return showCanvasTab()?'canvas':'tasks';
    if(cur==='git')return showGitTab()?'git':'tasks';
    if(cur==='diff')return 'diff';
    if(cur==='board')return 'board';
    return 'tasks';
  };
  const boardAttentionDot=computed(()=>r.sessionAttention().tone??undefined);
  const hasRunning=computed(()=>{
    const req=r.selectedRequirement();
    const state=req?.executionState??req?.state;
    return state==='building' || state==='delivering' || r.enabledSessionTasks().some(t=>t.state==='running');
  });
  const detailTask=computed(()=>selectedInspectorTask(r));
  const inMobileTaskDetail=()=>!p.docked && tab()==='tasks' && !!detailTask();
  const prevItem=r.previousInspector;
  const hasPrev=()=>!!prevItem();
  const detailBackLabel=()=>prevItem()?.kind==='tasks' && !prevItem()?.task?'返回任务列表':'返回对话';
  const rootBackLabel=()=>{
    const prev=prevItem();
    if(!prev)return '关闭检查器';
    if(prev.kind==='tasks')return prev.task?'返回任务详情':'返回任务列表';
    if(prev.kind==='board')return '返回公告板';
    if(prev.kind==='canvas')return '返回画布';
    if(prev.kind==='git')return '返回 Git';
    return '返回上一步';
  };
  const showMobileTasksRetro=()=>r.mobile && tab()==='tasks' && !!p.canRetro?.() && !!p.onOpenRetro;
  const touchSlot=()=>mobileTouchSize()??44;
  const tabOpacity=createAnimatedValue(1);
  const tabShift=createAnimatedValue(0);
  let lastTab=untracked(tab);
  let lastSession=untracked(()=>r.activeRepo()+'\0'+r.requirement());
  let tabAnimDirty=false;
  let inspectorDisposed=false;
  cleanup(()=>{inspectorDisposed=true;});
  effect(()=>{
    const session=r.activeRepo()+'\0'+r.requirement();
    const current=tab();
    const reduced=reduceMotion();
    const prev=lastTab;
    lastTab=current;
    if(session!==lastSession || reduced){
      lastSession=session;
      if(tabAnimDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || inspectorDisposed)return;
          tabAnimDirty=false;
          tabOpacity.set(1);tabShift.set(0);
        });
        return ()=>{active=false;};
      }
      return;
    }
    if(!current || !prev || current===prev)return;
    const rank=(k:RepoInspectorTab)=>k==='tasks'?0:k==='board'?1:k==='diff'?2:k==='canvas'?3:4;
    const initialShift=rank(current)>rank(prev)?10:-10;
    let active=true;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || inspectorDisposed)return;
      tabAnimDirty=true;
      tabOpacity.set(0.6);
      tabShift.set(initialShift);
      anim=Animated.parallel([
        Animated.timing(tabOpacity,{toValue:1,duration:motion.fast,easing:'easeOut'}),
        Animated.spring(tabShift,{toValue:0,...spring.snappy})
      ]);
      void anim.start();
    });
    return ()=>{active=false;anim?.stop();};
  });

  const tickerActive=computed(()=>hasRunning() && isMotionLifecycleActive() && isMotionActive() && tab()==='tasks');
  let lastNow=Date.now();
  const now=linkedSignal(()=>{
    if(tickerActive())lastNow=Date.now();
    return lastNow;
  });
  effect(()=>{
    if(!tickerActive())return;
    const timer=setInterval(()=>{lastNow=Date.now();now.set(lastNow);},1000);
    return ()=>clearInterval(timer);
  });

  const sidebar=()=>p.docked && !p.expanded;
  const mobileGlass=()=>r.mobile && !p.docked;
  const keyboardOpen=computed(()=>keyboardFrame().height>0);
  const headerLayoutKey=computed(()=>`${Math.round(safeArea().top)}:${touchSlot()}:${fontScalePercent()}:${inMobileTaskDetail()?1:0}`);
  const estimatedHeaderHeight=computed(()=>mobileGlassTopOffset(safeArea().top,2));
  const measuredHeader=signal<{key:string;height:number}|null>(null);
  const bottomMaskHeight=()=>safeArea().bottom+mobileGlassBottomFadeTail;
  const floatingTopInset=computed(()=>{
    if(!mobileGlass())return 0;
    const key=headerLayoutKey();
    const measured=measuredHeader();
    if(measured && measured.key===key)return measured.height;
    return cachedInspectorHeaderHeights.get(key)??estimatedHeaderHeight();
  });
  const floatingBottomInset=computed(()=>mobileGlass() && !keyboardOpen()?bottomMaskHeight():0);

  const diffTabTask=()=>{
    const tid=r.activeInspector()?.task;
    if(!tid)return undefined;
    const task=r.sessionTasksById().get(tid);
    return task && !!task.enabled && isTaskDiffable(task)?tid:undefined;
  };

  function InspectorTabs(opt:{align?:'center';glass?:boolean}){
    const iconOnly=!!opt.glass;
    const visibleTabCount=()=>(showHistoryTabs()?3:0)+(showCanvasTab()?1:0)+(showGitTab()?1:0);
    const denseGlass=()=>iconOnly && visibleTabCount()>=5;
    const tabIconSize=()=>denseGlass()?16:undefined;
    const tabClass=()=>denseGlass()?'px-1':undefined;
    return <AppTabs
      variant="segmented"
      compact={!opt.glass}
      glass={opt.glass}
      align={denseGlass()?'stretch':opt.align}
      equal={denseGlass()}
      style={denseGlass()?{maxWidth:5*touchSlot()+space.lg+6,alignSelf:'center'}:undefined}
      orientation="horizontal"
      accessibilityLabel="仓库检查器">
      <If when={showHistoryTabs()}>
        <AppTab label="任务记录" icon={iconOnly?'tree':undefined} iconOnly={iconOnly} iconSize={tabIconSize()} class={tabClass()}
          accessibilityLabel="任务记录" selected={tab()==='tasks'} onPress={()=>{hapticSelection();r.openInspector({kind:'tasks'});}}/>
      </If>
      <If when={showHistoryTabs()}>
        <AppTab label="公告板" icon={iconOnly?'chat':undefined} iconOnly={iconOnly} iconSize={tabIconSize()} class={tabClass()}
          accessibilityLabel="公告板" selected={tab()==='board'}
          dot={boardAttentionDot()} dotActivity={boardAttentionDot()==='warning'?'waiting':'static'}
          onPress={()=>{hapticSelection();r.openInspector({kind:'board'});}}/>
      </If>
      <If when={showHistoryTabs()}>
        <AppTab label="代码改动" icon={iconOnly?'fileDiff':undefined} iconOnly={iconOnly} iconSize={tabIconSize()} class={tabClass()}
          accessibilityLabel="代码改动" selected={tab()==='diff'} onPress={()=>{
          hapticSelection();
          const task=diffTabTask();
          r.openInspector(task?{kind:'diff',task}:{kind:'diff'});
        }}/>
      </If>
      <If when={showCanvasTab()}>
        <AppTab label="画布" icon={iconOnly?'files':undefined} iconOnly={iconOnly} iconSize={tabIconSize()} class={tabClass()}
          accessibilityLabel="画布" selected={tab()==='canvas'} onPress={()=>{
          hapticSelection();
          const cur=r.activeInspector();
          r.openCanvasInspector(cur?.kind==='canvas'?cur.canvasId:undefined);
        }}/>
      </If>
      <If when={showGitTab()}>
        <AppTab label="Git" icon={iconOnly?'branch':undefined} iconOnly={iconOnly} iconSize={tabIconSize()} class={tabClass()}
          accessibilityLabel="Git" selected={tab()==='git'} onPress={()=>{
          hapticSelection();
          const cur=r.activeInspector();
          r.openGitInspector(cur?.kind==='git' && cur.gitSection?{section:cur.gitSection}:undefined);
        }}/>
      </If>
    </AppTabs>;
  }

  function UndockedHeaderContent(opt:{glass:boolean}){
    const isTouch=opt.glass || r.mobile;
    const slotSize=()=>isTouch?touchSlot():controlMetrics.md.iconSize;
    const wrap=(testID:string,node:JSX.Element)=>opt.glass
      ? <View testID={testID} class="items-center justify-center rounded-full overflow-hidden"
          style={{minWidth:touchSlot(),minHeight:touchSlot(),flexShrink:0,...mobileGlassIslandSurface()}}>
          {node}
        </View>
      : node;
    return <>
      {wrap('mobile-inspector-back-island',
        <Action icon="back" centered touch={isTouch} variant="ghost" label={inMobileTaskDetail()?detailBackLabel():rootBackLabel()} onPress={r.stepBackInspector}/>)}
      <If when={inMobileTaskDetail()} else={
        <View class="flex-1 items-center justify-center" style={{minWidth:0,...(opt.glass?{pointerEvents:'box-none'}:{})}}>
          <InspectorTabs align="center" glass={opt.glass}/>
        </View>
      }>
        <View class="flex-1 items-center justify-center" style={{minWidth:0,...(opt.glass?{pointerEvents:'none'}:{})}}>
          <If when={opt.glass} else={
            <Text role="header" accessibilityLevel={2} class="text-foreground"
              style={{...chatType.title,textAlign:'center',numberOfLines:1,textOverflow:'ellipsis'}}>
              任务详情
            </Text>
          }>
            <View testID="mobile-inspector-title-island" class="items-center justify-center rounded-full overflow-hidden px-4"
              style={{minHeight:touchSlot(),maxWidth:'100%',...mobileGlassIslandSurface()}}>
              <Text role="header" accessibilityLevel={2} class={`${typeClass.title} text-foreground`}
                style={{textAlign:'center',numberOfLines:1,textOverflow:'ellipsis'}}>
                任务详情
              </Text>
            </View>
          </If>
        </View>
      </If>
      <If when={!inMobileTaskDetail() && showMobileTasksRetro()} else={
        <If when={hasPrev()} else={
          <View accessible={false} style={{width:slotSize(),height:slotSize(),flexShrink:0,...(opt.glass?{pointerEvents:'none'}:{})}}/>
        }>
          {wrap('mobile-inspector-action-island',
            <Action icon="close" centered touch={isTouch} variant="ghost" label="关闭检查器" onPress={()=>r.closeInspector()}/>)}
        </If>
      }>
        {wrap('mobile-inspector-action-island',
          <Action variant="ghost" centered touch={isTouch} icon="retro" label="复盘"
            hint="查看耗时和改进建议" onPress={p.onOpenRetro!}/>)}
      </If>
    </>;
  }

  return <View testID={mobileGlass()?'mobile-inspector-glass-root':'repo-inspector'}
    onAuxClick={r.mobile || p.docked?undefined:e=>{if(e.button==='back')r.stepBackInspector();}}
    class={'flex-1 overflow-hidden '+(mobileGlass()
      ? 'bg-transparent'
      : sidebar()
        ? 'bg-background border-l border-border'
        : p.expanded
          ? 'bg-card border border-border rounded-[14px]'
          : 'bg-card')}
    style={{
      minHeight:0,flexDirection:'column',
      position:mobileGlass()?'relative':undefined
    }}>
    <If when={mobileGlass()} else={
      <If when={p.docked} else={
        <View class="flex-row items-center gap-2 px-2 py-1 border-b border-border/70 bg-card" style={{minHeight:chatLayout.toolbar}}
          onAuxClick={e=>{if(e.button==='middle')r.closeInspector();}}>
          <UndockedHeaderContent glass={false}/>
        </View>
      }>
        <View class={'flex-row items-center gap-2 px-3 py-1 border-b border-border/70 '+(sidebar()?'bg-sidebar':'bg-card')}
          onAuxClick={e=>{if(e.button==='middle')r.closeInspector();}}
          style={{minHeight:sidebar()?chatLayout.toolbar:chatLayout.inspectorHeader}}>
          <View class="flex-1" style={{minWidth:0}}>
            <InspectorTabs/>
          </View>
          <Toolbar axis="horizontal" accessibilityLabel="检查器操作" class="flex-row items-center gap-1" style={{flexShrink:0}}>
            <If when={tab()==='diff'}>
              <IconButton size="md" icon={p.expanded?'contract':'expand'}
                label={p.expanded?'退出宽屏审查':'展开宽屏审查'}
                hint={p.expanded?'退出宽屏审查 (Esc)':'宽屏审查，显示文件列表'}
                onPress={()=>p.expanded?r.closeWideDiff():r.openWideDiff(r.activeInspector()?.file,diffTabTask())}/>
            </If>
            <IconButton size="md" icon="close" label="关闭检查器" onPress={()=>r.closeInspector()}/>
          </Toolbar>
        </View>
      </If>
    }>
      <View testID="mobile-inspector-floating-header"
        onLayout={e=>{
          const h=e.bounds.size.height;
          if(h<=0)return;
          const key=untracked(headerLayoutKey);
          rememberInspectorHeaderHeight(key,h);
          const cur=untracked(measuredHeader);
          if(!cur || cur.key!==key || Math.abs(h-cur.height)>0.5){
            measuredHeader.set({key,height:h});
          }
        }}
        style={{
          position:'absolute',
          top:0,
          left:0,
          right:0,
          zIndex:20,
          pointerEvents:'box-none'
        }}>
        <View testID="mobile-inspector-top-mask" accessible={false}
          style={{
            position:'absolute',
            top:0,
            left:0,
            right:0,
            bottom:-mobileGlassTopFadeTail,
            pointerEvents:'none',
            ...mobileGlassEdgeMask('top',{variant:'card'})
          }}/>
        <View class="flex-row items-center"
          style={{
            paddingTop:safeArea().top+mobileFloatingHeaderPadTop,
            paddingBottom:mobileFloatingHeaderPadBottom,
            paddingLeft:space.md,
            paddingRight:space.md,
            gap:space.sm,
            pointerEvents:'box-none'
          }}>
          <UndockedHeaderContent glass/>
        </View>
      </View>
    </If>
    <View class="flex-1" style={{
      minHeight:0,flexDirection:'column',
      ...(mobileGlass()?{paddingBottom:keyboardFrame().height}:{}),
      ...(reduceMotion()?{}:{opacity:tabOpacity,transform:[{translateX:tabShift}]})
    }}>
      <If when={tab()==='diff'}>
        <RepoInspectorDiff repo={r} compact={!p.docked} expanded={p.expanded}
          mobileGlass={mobileGlass()} topInset={floatingTopInset} bottomInset={floatingBottomInset}/>
      </If>
      <If when={tab()==='tasks'}>
        <RepoInspectorTasks repo={r} docked={p.docked} now={now}
          mobileGlass={mobileGlass()} topInset={floatingTopInset} bottomInset={floatingBottomInset}
          onOpenPreview={p.onOpenPreview}/>
      </If>
      <If when={tab()==='board'}>
        <RepoInspectorBoard repo={r} docked={p.docked}
          mobileGlass={mobileGlass()} topInset={floatingTopInset} bottomInset={floatingBottomInset}
          onOpenPreview={p.onOpenPreview}
          pendingMemoryCount={pendingMemoryCount}
          onOpenRepoMemory={p.onOpenRepoMemory}
          onPromoteToMemory={p.onPromoteToMemory}/>
      </If>
      <If when={tab()==='canvas' && showCanvasTab()}>
        <RepoInspectorCanvas repo={r} compact={!p.docked}
          mobileGlass={mobileGlass()} topInset={floatingTopInset} bottomInset={floatingBottomInset}/>
      </If>
      <If when={tab()==='git' && !!r.activeRepo()}>
        <RepoInspectorGit repo={r} root={r.activeRepo()} compact={!p.docked}
          mobileGlass={mobileGlass()} topInset={floatingTopInset} bottomInset={floatingBottomInset}
          initialSection={()=>r.activeInspector()?.kind==='git'?r.activeInspector()?.gitSection:undefined}
          onOpenSettings={p.onOpenSettings}/>
      </If>
    </View>
    <If when={mobileGlass() && !keyboardOpen()}>
      <View testID="mobile-inspector-bottom-mask" accessible={false}
        style={{
          position:'absolute',
          left:0,
          right:0,
          bottom:0,
          height:bottomMaskHeight(),
          pointerEvents:'none',
          zIndex:18,
          ...mobileGlassEdgeMask('bottom',{variant:'card'})
        }}/>
    </If>
  </View>;
}
