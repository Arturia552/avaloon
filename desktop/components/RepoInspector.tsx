import {Animated,cleanup,computed,createAnimatedValue,effect,keyboardFrame,linkedSignal,reduceMotion,safeArea,signal,Text,untracked,View,windowSize,type CompositeAnimation,type JSX} from 'nsh';
import {
  Action,AppTab,AppTabs,IconButton,isMotionActive,isMotionLifecycleActive,Toolbar,
  actionRef,chatLayout,chatType,controlMetrics,fontScalePercent,hapticSelection,textScale,tooltip,
  mobileFloatingHeaderPadBottom,mobileFloatingHeaderPadTop,mobileGlassBottomFadeTail,
  mobileGlassEdgeMask,mobileGlassIslandSurface,mobileGlassTopFadeTail,mobileGlassTopOffset,mobileTouchSize,motion,space,spring,typeClass
} from '../../shared/ui';
import type {BoardPost,RepoInspectorTab,RepoStore} from '../store/repoStore';
import type {OpenPreviewFn} from './AttachmentPreviewDialog';
import {inspectorBackLabel,isTaskDiffable} from './inspectorShared';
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
  const backLabel=()=>inspectorBackLabel(r);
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
  const visibleTabCount=()=>(showHistoryTabs()?3:0)+(showCanvasTab()?1:0)+(showGitTab()?1:0);
  const headerMode=computed(()=>{
    if(!mobileGlass() || inMobileTaskDetail())return 'regular';
    const count=visibleTabCount();
    // Include both action borders and the tab track's border and padding.
    const slots=(count+2)*touchSlot()+4;
    const width=windowSize().width-safeArea().left-safeArea().right;
    if(width>=slots+2*(space.md+space.sm)+(count-1)*space.xs+8)return 'regular';
    return width>=slots+4*space.xs+4?'compact':'stacked';
  });
  const separateTabs=()=>headerMode()==='stacked';
  const compactHeader=()=>headerMode()==='compact';
  const headerLayoutKey=computed(()=>`${Math.round(safeArea().top)}:${touchSlot()}:${fontScalePercent()}:${inMobileTaskDetail()?1:0}:${separateTabs()?1:0}`);
  const estimatedHeaderHeight=computed(()=>mobileGlassTopOffset(safeArea().top,2)+(separateTabs()?touchSlot()+mobileFloatingHeaderPadBottom:0));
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

  const tabWidth=signal(0);
  const desktopSlot=controlMetrics.md.iconSize;

  function InspectorTabs(opt:{align?:'center';glass?:boolean;reserveExpand?:boolean}){
    const stableWidth=()=>opt.reserveExpand && tab()!=='diff'?tabWidth()-desktopSlot-space.xs:tabWidth();
    const iconOnly=()=>!!opt.glass || stableWidth()<visibleTabCount()*64*textScale();
    const denseGlass=()=>!!opt.glass && visibleTabCount()>=5;
    const tabIconSize=()=>denseGlass()?16:undefined;
    const tabClass=()=>iconOnly()?'px-1':undefined;
    return <AppTabs
      variant="segmented"
      compact={!opt.glass}
      glass={opt.glass}
      align={denseGlass() || (!opt.glass && iconOnly())?'stretch':opt.align}
      equal={opt.glass?denseGlass():iconOnly()}
      style={opt.glass && compactHeader()
        ? {gap:0,paddingHorizontal:1}
        : denseGlass()?{maxWidth:5*touchSlot()+space.lg+8,alignSelf:'center'}:undefined}
      orientation="horizontal"
      accessibilityLabel="仓库检查器">
      <If when={showHistoryTabs()}>
        <AppTab label="任务记录" icon={iconOnly()?'tree':undefined} iconOnly={iconOnly()} iconSize={tabIconSize()} class={tabClass()}
          tooltip={iconOnly()?tooltip('任务记录'):undefined} accessibilityLabel="任务记录" selected={tab()==='tasks'} onPress={()=>{
            if(tab()==='tasks' && !r.activeInspector()?.task)return;
            hapticSelection();
            if(detailTask() && prevItem()?.kind==='tasks' && !prevItem()?.task)r.stepBackInspector();
            else r.openInspector({kind:'tasks'});
          }}/>
      </If>
      <If when={showHistoryTabs()}>
        <AppTab label="公告板" icon={iconOnly()?'chat':undefined} iconOnly={iconOnly()} iconSize={tabIconSize()} class={tabClass()}
          tooltip={iconOnly()?tooltip('公告板'):undefined} accessibilityLabel="公告板" selected={tab()==='board'}
          dot={boardAttentionDot()} dotActivity={boardAttentionDot()==='warning'?'waiting':'static'}
          onPress={()=>{if(tab()==='board')return;hapticSelection();r.openInspector({kind:'board'},{push:!!detailTask()});}}/>
      </If>
      <If when={showHistoryTabs()}>
        <AppTab label="代码改动" icon={iconOnly()?'fileDiff':undefined} iconOnly={iconOnly()} iconSize={tabIconSize()} class={tabClass()}
          tooltip={iconOnly()?tooltip('代码改动'):undefined} accessibilityLabel="代码改动" selected={tab()==='diff'} onPress={()=>{
          if(tab()==='diff')return;
          hapticSelection();
          const task=r.activeInspector()?.task;
          if(task!==undefined)r.openInspector({kind:'diff',task},{push:true});
          else r.openInspector({kind:'diff'});
        }}/>
      </If>
      <If when={showCanvasTab()}>
        <AppTab label="画布" icon={iconOnly()?'files':undefined} iconOnly={iconOnly()} iconSize={tabIconSize()} class={tabClass()}
          tooltip={iconOnly()?tooltip('画布'):undefined} accessibilityLabel="画布" selected={tab()==='canvas'} onPress={()=>{
          if(tab()==='canvas')return;
          hapticSelection();
          const cur=r.activeInspector();
          r.openCanvasInspector(cur?.kind==='canvas'?cur.canvasId:undefined);
        }}/>
      </If>
      <If when={showGitTab()}>
        <AppTab label="Git" icon={iconOnly()?'branch':undefined} iconOnly={iconOnly()} iconSize={tabIconSize()} class={tabClass()}
          tooltip={iconOnly()?tooltip('Git'):undefined} accessibilityLabel="Git" selected={tab()==='git'} onPress={()=>{
          if(tab()==='git')return;
          hapticSelection();
          const cur=r.activeInspector();
          r.openGitInspector(cur?.kind==='git' && cur.gitSection?{section:cur.gitSection}:undefined);
        }}/>
      </If>
    </AppTabs>;
  }

  function UndockedHeaderContent(opt:{glass:boolean}){
    const isTouch=opt.glass || r.mobile;
    const back=actionRef();
    const detailId=computed(()=>detailTask()?.id);
    effect(()=>{
      if(isTouch || !detailId())return;
      let active=true;
      queueMicrotask(()=>{if(active)back.focus();});
      return ()=>{active=false;};
    });
    const buttonSize=isTouch?'lg':'md';
    const slotSize=()=>isTouch?touchSlot():desktopSlot;
    const wrap=(testID:string,node:JSX.Element)=>opt.glass
      ? <View testID={testID} class="items-center justify-center rounded-full overflow-hidden"
          style={{minWidth:touchSlot(),minHeight:touchSlot(),flexShrink:0,...mobileGlassIslandSurface()}}>
          {node}
        </View>
      : node;
    const detailDiffTask=()=>inMobileTaskDetail() && detailTask() && isTaskDiffable(detailTask()!)?detailTask():undefined;
    return <>
      {wrap('mobile-inspector-back-island',
        <Action icon={hasPrev() || inMobileTaskDetail()?'back':'close'} size={buttonSize} centered touch={isTouch} variant="ghost" label={backLabel()} onBind={back.bind} onPress={r.stepBackInspector}/>)}
      <If when={inMobileTaskDetail() || separateTabs()} else={
        <View class="flex-1 items-center justify-center" style={{minWidth:0,...(opt.glass?{pointerEvents:'box-none'}:{})}}
          onLayout={e=>tabWidth.set(e.bounds.size.width)}>
          <InspectorTabs align="center" glass={opt.glass}/>
        </View>
      }>
        <If when={inMobileTaskDetail()} else={
          <View accessible={false} class="flex-1" style={{minWidth:0,pointerEvents:'box-none'}}/>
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
      </If>
      <If when={detailDiffTask()} else={
        <If when={!inMobileTaskDetail() && showMobileTasksRetro()} else={
          <If when={hasPrev()} else={
            <View accessible={false} style={{width:slotSize(),height:slotSize(),flexShrink:0,...(opt.glass?{pointerEvents:'none'}:{})}}/>
          }>
            {wrap('mobile-inspector-action-island',
              <Action icon="close" size={buttonSize} centered touch={isTouch} variant="ghost" label="关闭检查器" onPress={()=>r.closeInspector()}/>)}
          </If>
        }>
          {wrap('mobile-inspector-action-island',
            <Action variant="ghost" size={buttonSize} centered touch={isTouch} icon="retro" label="复盘"
              hint="查看耗时和改进建议" onPress={p.onOpenRetro!}/>)}
        </If>
      }>
        {task=>wrap('mobile-inspector-action-island',
          <Action icon="fileDiff" size={buttonSize} centered touch={isTouch} variant="ghost" label="查看改动"
            hint="查看此任务代码改动" onPress={()=>{hapticSelection();r.openInspector({kind:'diff',task:task().id},{push:true});}}/>)}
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
          <If when={hasPrev() && !detailTask() && !p.expanded}>
            <IconButton size="md" icon="back" label={backLabel()} onPress={r.stepBackInspector}/>
          </If>
          <View class="flex-1" style={{minWidth:0}} onLayout={e=>tabWidth.set(e.bounds.size.width)}>
            <InspectorTabs reserveExpand/>
          </View>
          <Toolbar axis="horizontal" accessibilityLabel="检查器操作" class="flex-row items-center gap-1" style={{flexShrink:0}}>
            <If when={tab()==='diff'}>
              <IconButton size="md" icon={p.expanded?'contract':'expand'}
                label={p.expanded?'退出宽屏审查':'展开宽屏审查'}
                hint={p.expanded?'退出宽屏审查 (Esc)':'宽屏审查，显示文件列表'}
                onPress={()=>p.expanded?r.closeWideDiff():r.openWideDiff(r.activeInspector()?.file,r.activeInspector()?.task)}/>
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
            paddingHorizontal:compactHeader()?space.xs:space.md,
            gap:compactHeader()?space.xs:space.sm,
            pointerEvents:'box-none'
          }}>
          <UndockedHeaderContent glass/>
        </View>
        <If when={separateTabs()}>
          <View style={{paddingHorizontal:space.md,paddingBottom:mobileFloatingHeaderPadBottom,pointerEvents:'box-none'}}>
            <InspectorTabs align="center" glass/>
          </View>
        </If>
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
