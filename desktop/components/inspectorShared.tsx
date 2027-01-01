import {Animated,batch,Canvas,cleanup,colorScheme,computed,createAnimatedValue,effect,Image,Path2D,platform,reduceMotion,Text,untracked,View,type CompositeAnimation} from 'nsh';
import {hasNonWorktreeWorkspace,shouldShowWorkspaceBadge,taskWorkspace,taskWorkspaceLabel,type TaskWorkspace} from '../../shared/tasks';
import {Action,EmptyState,Glyph,StatusDot,StatusHint,captionClass,codeFont,color,easeOutCurve,isMotionActive,isMotionLifecycleActive,layoutSpace,mobileControlMetrics,mobileMinimalCardSurface,motion,spring,statusToneColor,tabular,typeClass,withAlpha,type SemanticTone,type StatusDotProps} from '../../shared/ui';
import {auroraMotion} from '../../shared/ui/auroraMotion';
import {CoordinatorAction} from './CoordinatorAction';
import {
  boardAuthorLabel,canResumeRequirement,canWakeSleepingTask,formatBoardMentionKey,getPlanTasks,getTaskSpec,
  isRequirementActive,isTaskComplete,isTaskSleeping,requirementStateLabel,
  type BoardPost,type RepoInspectorItem,type RepoSnapshot,type RepoStore,type Requirement,type TaskRow
} from '../store/repoStore';

export function normalizeRepoPath(path:string):string{
  const normalized=path.replace(/\\/g,'/').replace(/^\/+(?=[a-zA-Z]:\/)/,'');
  const wt=normalized.match(/(?:^|\/)\.worktrees\/[^/]+\/[^/]+\/(.+)$/i);
  if(wt)return wt[1];
  return normalized;
}

export function splitPathParts(path:string):{name:string;dir:string}{
  let normalized=normalizeRepoPath(path);
  const winAbs=normalized.match(/^[a-zA-Z]:\/(.+)$/);
  if(winAbs){
    const segments=winAbs[1].split('/');
    normalized=segments.length>3?segments.slice(-3).join('/'):winAbs[1];
  }
  const i=normalized.lastIndexOf('/');
  if(i<0)return {name:normalized,dir:''};
  return {name:normalized.slice(i+1),dir:normalized.slice(0,i+1)};
}

export function taskDiffUnavailableReason(task:TaskRow|undefined):string{
  if(!task)return '当前会话中找不到此任务。';
  if(!task.enabled)return '任务已替换，无法查看原任务的改动。';
  if(taskWorkspace(getTaskSpec(task).workspace)==='readonly')return '只读任务不产生代码改动。';
  if(!task.dir && !task.artifact)return '此任务暂无可审查的工作区或交付产物。';
  return '';
}

export function isTaskDiffable(task:TaskRow):boolean{
  return !taskDiffUnavailableReason(task);
}

export function inspectorBackLabel(repo:RepoStore):string{
  const prev=repo.previousInspector();
  if(!prev){
    const item=repo.activeInspector();
    if(item?.kind==='tasks' && item.task)return repo.mainView()==='canvas'?'返回画布':'返回对话';
    return '关闭检查器';
  }
  if(prev.kind==='tasks')return prev.task?'返回任务详情':'返回任务列表';
  if(prev.kind==='board')return '返回公告板';
  if(prev.kind==='canvas')return '返回画布';
  if(prev.kind==='git')return '返回 Git';
  return '返回代码改动';
}

const MAX_PREFETCH_CACHE=256;

function prefetchUrlCacheKey(path:string,url:string):string{
  return url.startsWith('data:')?`${path}\0${url.length}`:url;
}

export function createImageListPrefetcher(options:{
  canRun:()=>boolean;
  scopeKey?:()=>string;
  collectPaths:(start:number,last:number,visit:(path:string,readyUrl:string|undefined)=>void)=>void;
  loadPreview:(path:string)=>void;
}):(range:{first:number;last:number})=>void{
  const prefetchedPaths=new Set<string>();
  const prefetchedUrls=new Set<string>();
  let lastScope=options.scopeKey?untracked(options.scopeKey):'';
  let disposed=false;
  cleanup(()=>{
    disposed=true;
    prefetchedPaths.clear();
    prefetchedUrls.clear();
  });
  return ({first,last})=>{
    if(disposed || !options.canRun())return;
    if(options.scopeKey){
      const scope=untracked(options.scopeKey);
      if(scope!==lastScope){
        lastScope=scope;
        prefetchedPaths.clear();
        prefetchedUrls.clear();
      }
    }
    const toLoad:string[]=[];
    options.collectPaths(Math.max(0,Math.floor(first)),Math.floor(last),(path,readyUrl)=>{
      if(!path)return;
      if(readyUrl){
        if(typeof Image.prefetch==='function'){
          const urlKey=prefetchUrlCacheKey(path,readyUrl);
          if(!prefetchedUrls.has(urlKey)){
            if(prefetchedUrls.size>=MAX_PREFETCH_CACHE)prefetchedUrls.clear();
            prefetchedUrls.add(urlKey);
            void Image.prefetch(readyUrl).catch(()=>{});
          }
        }
        return;
      }
      if(prefetchedPaths.has(path))return;
      if(prefetchedPaths.size>=MAX_PREFETCH_CACHE)prefetchedPaths.clear();
      prefetchedPaths.add(path);
      toLoad.push(path);
    });
    if(toLoad.length){
      batch(()=>{
        for(const path of toLoad)options.loadPreview(path);
      });
    }
  };
}

export function diffableTasksFor(repo:{
  snapshot:()=>RepoSnapshot|null;
  requirement:()=>string;
  enabledSessionTasks?:()=>TaskRow[];
}){
  if(repo.enabledSessionTasks){
    return repo.enabledSessionTasks().filter(isTaskDiffable);
  }
  return (repo.snapshot()?.tasks??[])
    .filter(t=>t.requirement===repo.requirement() && isTaskDiffable(t))
    .sort((a,b)=>a.ordinal-b.ordinal);
}

export function workspaceBadgeMeta(workspace?:TaskWorkspace|null):{label:string;bg:string;text:string;hint:string}{
  switch(taskWorkspace(workspace)){
    case 'readonly':
      return {
        label:taskWorkspaceLabel('readonly'),
        bg:'bg-muted/80 border border-border/60',
        text:'text-muted-foreground',
        hint:'只读任务：直接在当前目录运行，不创建隔离工作区，不产生代码改动'
      };
    case 'direct':
      return {
        label:taskWorkspaceLabel('direct'),
        bg:'bg-warning/12',
        text:'text-warning',
        hint:'主工作区任务：直接在当前工作区原地修改代码，复用未提交改动与构建缓存'
      };
    case 'worktree':
      return {
        label:taskWorkspaceLabel('worktree'),
        bg:'bg-action-soft',
        text:'text-action-soft-foreground',
        hint:'隔离工作区任务：在独立 Git worktree 中运行，完成后参与候选合成与交付'
      };
  }
}

export function TaskWorkspaceBadge(p:{workspace?:TaskWorkspace|null;mixed?:boolean;testID?:string}){
  const show=()=>shouldShowWorkspaceBadge(p.workspace??undefined,!!p.mixed);
  const meta=()=>workspaceBadgeMeta(p.workspace);
  return <If when={show()}>
    <View testID={p.testID}
      class={`px-2 rounded ${meta().bg}`} style={{flexShrink:0}}>
      <Text class={`${typeClass.micro} font-medium ${meta().text}`} style={{numberOfLines:1}}>
        {meta().label}
      </Text>
    </View>
  </If>;
}

export function diffTaskId(
  repo:{
    snapshot:()=>RepoSnapshot|null;
    requirement:()=>string;
    enabledSessionTasks?:()=>TaskRow[];
    activeInspector:()=>RepoInspectorItem|null;
    selectedRequirement:()=>Requirement|undefined;
  },
  diffableTasks=()=>diffableTasksFor(repo)
){
  const explicit=repo.activeInspector()?.task;
  if(explicit!==undefined)return diffableTasks().find(t=>t.id===explicit)?.id;
  if(repo.selectedRequirement()?.candidate)return undefined;
  const tasks=diffableTasks();
  return (tasks.find(t=>t.state==='running')??tasks.at(-1))?.id;
}

export function taskActivity(task:TaskRow|undefined):StatusDotProps['activity']{
  if(!task?.enabled)return 'static';
  if(task.state==='running')return 'running';
  if(task.state==='waiting' || task.state==='sleeping')return 'waiting';
  return 'static';
}

export function requirementActivity(state:string|undefined):StatusDotProps['activity']{
  if(!state)return 'static';
  if(['waiting','queued','ready'].includes(state))return 'waiting';
  return isRequirementActive(state) || ['delivering','deleting','handing_off'].includes(state)?'running':'static';
}

export function taskTone(state:string):SemanticTone{
  if(isTaskComplete(state))return 'success';
  if(['failed','inspect','resume_failed'].includes(state))return 'danger';
  if(isTaskSleeping(state))return 'lead';
  if(['running','waiting'].includes(state))return 'primary';
  return 'muted';
}

// Two periods of each SVG ribbon let the animation wrap without a visible seam.
const silkFront=new Path2D('M0 7'+'c4 -8 8 -8 12 -1 c4 7 8 7 12 1'.repeat(2)+'V8'+'c-4 8 -8 8 -12 1 c-4 -7 -8 -7 -12 -1'.repeat(2)+'Z');
const silkBack=new Path2D('M0 6'+'c5 7 8 7 12 1 c4 -6 8 -6 12 -1'.repeat(2)+'V8'+'c-4 -4 -8 -4 -12 1 c-4 5 -8 5 -12 -1'.repeat(2)+'Z');
const ripple=new Path2D('M0 6'+'c4 -3 8 -3 12 0 c4 3 8 3 12 0'.repeat(2)+'V8'+'c-4 3 -8 3 -12 0 c-4 -3 -8 -3 -12 0'.repeat(2)+'Z');
const check=new Path2D('M1.4 6.3 Q2 5.5 3 6.2 L6 9 Q9.6 4.6 14 1.9 Q15.2 1.3 14.7 2.7 Q10.8 6.6 7.1 11.6 Q6.2 12.8 5.1 11.7 L1.5 7.9 Q0.9 7.1 1.4 6.3Z');
const fault=new Path2D('M4 3 L12 11 M12 3 L4 11');
const paused=new Path2D('M5.5 3.5 V10.5 M10.5 3.5 V10.5');
const sleepingMoon=new Path2D('M10.5 2.67 A5 5 0 1 0 12.33 9.5 A4 4 0 0 1 10.5 2.67 Z');

function ExecutionTaskMark(p:{task:TaskRow;muted?:boolean;current?:boolean}){
  const id=computed(()=>p.task.requirement+'\0'+p.task.id);
  const activity=computed(()=>taskActivity(p.task)??'static');
  const tone=computed(()=>taskTone(p.task.state));
  const finished=()=>tone()==='success' || tone()==='danger';
  const motionAllowed=computed(()=>!reduceMotion() && isMotionLifecycleActive() && isMotionActive());
  const initialSettle=untracked(finished)?1:0;
  const phase=createAnimatedValue(0);
  const settle=createAnimatedValue(initialSettle);
  const running=createAnimatedValue(0);
  let activeId:string|undefined;
  let lastRunning=0;
  let lastSettle=initialSettle;
  let disposed=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    const key=id(),mode=activity();
    const isFinished=finished();
    const animate=!p.muted && motionAllowed();
    const finish=animate && activeId===key && isFinished;
    activeId=animate && mode!=='static'?key:undefined;
    if(!finish){
      const nextRunning=mode==='running'?1:0;
      const nextSettle=isFinished?1:0;
      const shouldLoop=animate && mode!=='static';
      if(!shouldLoop && nextRunning===lastRunning && nextSettle===lastSettle)return;
      let active=true;
      let animation:CompositeAnimation|null=null;
      queueMicrotask(()=>{
        if(!active || disposed)return;
        if(nextRunning!==lastRunning){
          lastRunning=nextRunning;
          running.set(nextRunning);
        }
        if(nextSettle!==lastSettle){
          lastSettle=nextSettle;
          settle.set(nextSettle);
        }
        if(!shouldLoop)return;
        phase.set(0);
        animation=Animated.loop(Animated.sequence([
          Animated.timing(phase,{toValue:1,duration:mode==='waiting'?auroraMotion.waiting:auroraMotion.running,easing:'linear',frameRate:30}),
          Animated.timing(phase,{toValue:0,duration:0})
        ]));
        void animation.start();
      });
      return ()=>{active=false;animation?.stop();};
    }
    let active=true;
    let animation:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      lastSettle=1;
      animation=Animated.spring(settle,{toValue:1,...spring.gentle});
      void animation.start();
    });
    return ()=>{active=false;animation?.stop();};
  });

  // Opposite arcs move together. The horizontal pair opens first as the corners pull inward.
  const unsettled=settle.mul(-1).add(1),morph=unsettled.mul(running);
  const radius=phase.interpolate({inputRange:[0,0.24,0.76,1],outputRange:[0,-3.2,-3.2,0],easing:'easeInOut'}).mul(morph).add(9.2);
  const negativeRadius=radius.mul(-1);
  const waiting=phase.interpolate({inputRange:[0,0.5,1],outputRange:[1.18,6.38,1.18],easing:'easeInOut'});
  const base=waiting.mul(unsettled.sub(morph)).add(settle.mul(5.08));
  const tangent=(inputRange:number[])=>phase.interpolate({
    inputRange,outputRange:[1.18,1.18,9.6,9.6,1.18,1.18],easing:'easeInOut'
  }).mul(morph).add(base);
  const horizontal=tangent([0,0.08,0.38,0.47,0.76,1]);
  const vertical=tangent([0,0.24,0.53,0.62,0.92,1]);
  const negativeHorizontal=horizontal.mul(-1);
  const endX=radius.sub(settle.mul(0.7)),endY=settle.mul(3.52);
  const controlX=radius.sub(settle.mul(2.12));
  const offset=settle.mul(1.88),trim=settle.mul(1.36);
  const reveal=settle.interpolate({inputRange:[0.35,1],outputRange:[0,1],extrapolate:'clamp'});
  return <Canvas accessible={false} style={{width:22,height:22,pointerEvents:'none',opacity:activity()!=='static' && !p.current?0.76:1}} draw={cx=>{
    cx.translate(11,11);
    const ink=statusToneColor(tone());
    cx.strokeStyle=ink;
    cx.lineWidth=1.8;
    cx.lineCap='round';
    cx.lineJoin='round';
    if(isTaskSleeping(p.task.state)){
      cx.translate(-8,-7);
      cx.fillStyle=withAlpha(ink,colorScheme()==='dark'?0.22:0.14);
      cx.fill(sleepingMoon);
      cx.lineWidth=1.5;
      cx.stroke(sleepingMoon);
      return;
    }
    if(tone()==='muted'){
      cx.translate(-8,-7);
      cx.stroke(paused);
      return;
    }
    cx.save();
    cx.rotate(-Math.PI/4);
    cx.beginPath();
    cx.moveTo(endX,endY);
    cx.bezierCurveTo(controlX,horizontal.add(offset),horizontal.sub(trim),radius,0,radius);
    cx.bezierCurveTo(vertical.mul(-1),radius,negativeRadius,vertical,negativeRadius,0);
    cx.bezierCurveTo(negativeRadius,negativeHorizontal,negativeHorizontal,negativeRadius,0,negativeRadius);
    cx.bezierCurveTo(vertical.sub(trim),negativeRadius,controlX,vertical.add(offset).mul(-1),endX,endY.mul(-1));
    cx.stroke();
    cx.restore();
    if(!finished())return;
    cx.globalAlpha=reveal;
    cx.scale(reveal,reveal);
    cx.translate(-8,-7);
    if(tone()==='danger')cx.stroke(fault);
    else{
      cx.fillStyle=color.success;
      cx.fill(check);
    }
  }}/>;
}

function TaskStatusMark(p:{task:TaskRow;muted?:boolean;current?:boolean}){
  const id=computed(()=>p.task.requirement+'\0'+p.task.id);
  const state=computed(()=>p.task.state);
  const flowing=()=>state()==='running' || state()==='waiting';
  const done=()=>isTaskComplete(state());
  const motionAllowed=computed(()=>!reduceMotion() && isMotionLifecycleActive() && isMotionActive());
  const width=()=>flowing()?24:done()?22:16;
  const scale=platform.desktop?1:1.125;
  let previousId=untracked(id),previousState=untracked(state);
  const initialPhase=isTaskComplete(previousState)?1:0;
  const phase=createAnimatedValue(initialPhase);
  let lastPhase=initialPhase;
  let phaseAnimating=false;
  let disposed=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    const current=state();
    const isDone=done();
    const finish=id()===previousId && isDone && !isTaskComplete(previousState);
    previousId=id();
    previousState=current;
    const animate=(finish || flowing()) && !p.muted && motionAllowed();
    const targetPhase=isDone && !animate?1:0;
    if(!animate && !phaseAnimating && targetPhase===lastPhase)return;
    let active=true;
    let animation:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      lastPhase=targetPhase;
      phase.set(targetPhase);
      if(!animate){
        phaseAnimating=false;
        return;
      }
      phaseAnimating=true;
      animation=finish?Animated.timing(phase,{toValue:1,duration:420,easing:'easeOut'}):
        Animated.loop(Animated.sequence([
          Animated.timing(phase,{toValue:1,duration:current==='waiting'?auroraMotion.waiting:auroraMotion.running,easing:'linear',frameRate:30}),
          Animated.timing(phase,{toValue:0,duration:0})
        ]));
      void animation.start(res=>{
        if(active && finish && res.finished){
          lastPhase=1;
          phaseAnimating=false;
        }
      });
    });
    return ()=>{active=false;animation?.stop();};
  });

  const travel=phase.mul(24),reverse=travel.mul(-1);
  const back=travel.sub(24),undoBack=back.mul(-1);
  const tip=phase.mul(18);
  return <View style={{flexShrink:0,opacity:flowing() && !p.current?0.76:1,
    ...(flowing() && !p.muted && motionAllowed()
      ?{transitionProperty:'opacity',transitionDuration:motion.base,transitionTimingFunction:easeOutCurve}:{})}}>
    <Canvas accessible={false} style={{width:width()*scale,height:(done()?22:14)*scale,pointerEvents:'none'}} draw={cx=>{
      cx.scale(scale,scale);
      const tone=taskTone(state());
      if(isTaskSleeping(state())){
        const ink=statusToneColor('lead');
        cx.lineCap='round';
        cx.lineJoin='round';
        cx.lineWidth=1.5;
        cx.fillStyle=withAlpha(ink,colorScheme()==='dark'?0.22:0.14);
        cx.fill(sleepingMoon);
        cx.strokeStyle=ink;
        cx.stroke(sleepingMoon);
        return;
      }
      if(tone==='danger' || tone==='muted'){
        cx.lineCap='round';
        cx.lineWidth=2;
        cx.strokeStyle=tone==='danger'?color.error:color.muted;
        cx.stroke(tone==='danger'?fault:paused);
        return;
      }
      const dark=colorScheme()==='dark';
      if(done()){
        cx.beginPath();
        cx.arc(11,11,9.4,0,2*Math.PI);
        cx.fillStyle=withAlpha(color.success,dark?0.14:0.08);
        cx.fill();
        cx.strokeStyle=withAlpha(color.success,dark?0.72:0.58);
        cx.lineWidth=1.4;
        cx.stroke();
        cx.translate(3,4);
        cx.save();
        cx.clip(check);
        cx.translate(tip,0);
        cx.fillStyle=color.success;
        cx.fillRect(-18,0,18,14);
        cx.restore();
        return;
      }
      const waiting=state()==='waiting';
      const slate=withAlpha(color.muted,dark?0.78:0.72);
      const frontTone=waiting?withAlpha(color.accent,dark?0.72:0.64):color.accent;
      const softRibbon=(tint:string)=>{
        const grad=cx.createLinearGradient(0,0,24,0);
        grad.addColorStop(0,withAlpha(tint,0));
        grad.addColorStop(0.18,tint);
        grad.addColorStop(0.82,tint);
        grad.addColorStop(1,withAlpha(tint,0));
        return grad;
      };
      cx.save();
      cx.translate(back,waiting?2:0);
      cx.clip(waiting?ripple:silkBack);
      cx.translate(undoBack,0);
      cx.fillStyle=softRibbon(slate);
      cx.globalAlpha=waiting?0.26:0.34;
      cx.fillRect(0,0,24,14);
      cx.restore();
      cx.translate(reverse,0);
      cx.clip(waiting?ripple:silkFront);
      cx.translate(travel,0);
      cx.fillStyle=softRibbon(frontTone);
      cx.globalAlpha=waiting?0.72:0.9;
      cx.fillRect(0,0,24,14);
    }}/>
  </View>;
}

export function requirementTone(state:string|undefined):SemanticTone{
  if(!state)return 'muted';
  if(['artifact_ready','merged','applied','completed'].includes(state))return 'success';
  if(['failed','inspect','integration_conflict','delivery_interrupted'].includes(state))return 'danger';
  if(['ready','paused'].includes(state))return 'warning';
  if(requirementActivity(state)!=='static')return 'primary';
  if(state==='draft')return 'lead';
  return 'muted';
}

export function stageToneClass(state:string):string{
  if(['failed','inspect','resume_failed'].includes(state))return 'text-destructive font-medium';
  if(isTaskSleeping(state))return 'text-lead-ink font-medium';
  if(['running','waiting'].includes(state))return 'text-primary font-medium';
  return 'text-muted-foreground font-normal';
}

export function formatTaskSleepSummary(task:Pick<TaskRow,'state'|'view'>):string{
  if(!isTaskSleeping(task.state))return '';
  const sleep=task.view?.sleep;
  if(!sleep)return '休眠等待协作消息';
  const targets=sleep.waitFor.map(formatBoardMentionKey).filter(Boolean);
  const prefix=targets.length?'等待 '+targets.join('、'):'';
  const reason=sleep.reason.trim();
  if(prefix && reason)return prefix+' · '+reason;
  return reason || prefix || '休眠等待协作消息';
}

export function taskStage(task:TaskRow){
  const stage=task.stage?.trim();
  if(stage)return stage;
  if(task.state==='running')return '执行中';
  if(isTaskSleeping(task.state))return '休眠等待中';
  if(task.state==='waiting')return '等待中';
  if(task.state==='stopped')return '已停止';
  if(isTaskComplete(task.state))return '已完成';
  if(taskTone(task.state)==='danger')return '执行异常';
  return task.enabled?'未开始':'已替换';
}

export function TaskStatusHint(p:{task:TaskRow;title:string;current?:boolean;detail?:boolean;muted?:boolean;execution?:boolean}){
  const size=platform.desktop?(p.execution?22:24):mobileControlMetrics.sm.minHeight;
  const muted=computed(()=>!!p.muted || !p.task.enabled);
  const stage=()=>taskStage(p.task);
  if(!p.detail && !p.execution){
    return <View class="flex-row items-center gap-1" style={{minWidth:0,maxWidth:'100%'}}>
      <StatusDot tone={muted()?'muted':taskTone(p.task.state)} activity="static"/>
      <Text class={`${typeClass.caption} ${muted()?'text-muted-foreground':stageToneClass(p.task.state)}`}
        style={{minWidth:0,flexShrink:1}}>{stage()}</Text>
    </View>;
  }
  const description=()=>{
    const sleepText=formatTaskSleepSummary(p.task);
    if(sleepText && sleepText!==stage())return stage()+'\n'+sleepText;
    return p.task.error && p.task.error!==stage()?stage()+'\n'+p.task.error:stage();
  };
  return <StatusHint label={p.title} description={description()} style={{flexShrink:p.detail?1:0,minWidth:0}}
    trigger={<View class="flex-row items-center justify-center gap-1" style={{
      minWidth:size,minHeight:size,opacity:muted() && !p.detail?0.55:1
    }}>
      <If when={p.execution} else={<TaskStatusMark task={p.task} muted={muted()} current={p.current}/>}>
        <ExecutionTaskMark task={p.task} muted={muted()} current={p.current}/>
      </If>
      <If when={p.detail}>
        <Text class={`${typeClass.caption} ${muted()?'text-muted-foreground':stageToneClass(p.task.state)}`}
          style={{minWidth:0,flexShrink:1}}>{stage()}</Text>
      </If>
    </View>}/>;
}

export function fileKindMeta(kind:string):{label:string;cls:string}{
  const k=kind.toLowerCase();
  if(k==='add' || k==='create' || k==='added')return {label:'新增',cls:'text-success'};
  if(k==='delete' || k==='remove' || k==='deleted')return {label:'删除',cls:'text-destructive'};
  return {label:'修改',cls:'text-muted-foreground'};
}

export function stripShellWrapper(raw:string):string{
  const clean=raw.replace(/\s+/g,' ').trim();
  const m=clean.match(/^(?:"[^"]*(?:pwsh|powershell|cmd|bash|sh)(?:\.exe)?"|(?:pwsh|powershell|cmd|bash|sh)(?:\.exe)?)\s+(?:(?:-\w+|\/c)\s+)+([\s\S]+)$/i);
  if(!m)return clean;
  const inner=m[1].trim();
  if((inner.startsWith('"') && inner.endsWith('"')) || (inner.startsWith("'") && inner.endsWith("'"))){
    return inner.slice(1,-1).trim();
  }
  return inner;
}

export function diffSelectedTaskEmptyStatus(task:Pick<TaskRow,'state'|'stage'>):string{
  if(task.state==='artifact_ready')return '所选任务已完成，无文件改动';
  if(task.state==='running')return '所选任务执行中，暂无已保存的改动';
  if(isTaskSleeping(task.state))return '所选任务休眠等待中，暂无代码改动';
  if(task.state==='waiting')return '所选任务等待中，暂无代码改动';
  if(task.state==='stopped')return '所选任务已停止，无文件改动';
  if(['failed','inspect','resume_failed'].includes(task.state))return '所选任务执行异常，无文件改动';
  return '所选任务：'+(task.stage?.trim() || task.state);
}

export function inspectorEmptyHint(options:{
  kind:'tasks'|'diff';
  state?:string;
  running?:boolean;
  plannedCount?:number;
  task?:TaskRow;
}):string{
  if(options.kind==='diff'){
    const currentTask=options.task;
    if(currentTask){
      if(currentTask.state==='running'){
        return taskWorkspace(getTaskSpec(currentTask).workspace)==='direct'
          ? '任务正在主工作区运行，产生改动后可逐文件审查并引用代码。'
          : '任务正在隔离工作区运行，产生改动后可逐文件审查并引用代码。';
      }
      if(isTaskSleeping(currentTask.state))return '任务休眠中，唤醒并产生改动后可查看代码差异。';
      if(currentTask.state==='waiting')return '产生改动后可逐文件审查并引用代码。';
      if(currentTask.state==='artifact_ready')return '可切换到其他任务或候选查看改动。';
      if(currentTask.state==='stopped')return '可切换到其他任务，或在任务详情中重试。';
      if(['failed','inspect','resume_failed'].includes(currentTask.state))return '可在任务详情查看异常原因。';
    }
    if(!currentTask && options.running){
      return '任务运行中，产生改动后可逐文件审查并引用代码。';
    }
    if((options.plannedCount??0)>0)return '启动计划后，可逐文件审查改动并引用到对话。';
    return '产生代码改动后将在这里逐文件展示。';
  }
  if(options.state==='ready' || (options.plannedCount??0)>0)return '在对话中确认执行计划后，将在这里跟踪任务进度。';
  if(options.state==='planning')return '协调员正在分析仓库并整理任务清单。';
  if(options.state==='draft')return '在对话中确认需求并启动计划后，任务记录将在这里展示。';
  return '启动执行后，各阶段耗时、改动文件与操作记录将在这里展示。';
}

export function InspectorEmptyCard(p:{
  repo:RepoStore;
  kind:'tasks'|'diff';
  compact?:boolean;
  mobileGlass?:boolean;
  running?:boolean;
  refreshing?:boolean;
  onRefresh?:()=>void;
  selectedTask?:()=>TaskRow|undefined;
}){
  const r=p.repo;
  const req=()=>r.selectedRequirement();
  const state=()=>req()?.state;
  const stageLabel=()=>requirementStateLabel(req()) || '未开始';
  const task=()=>p.kind==='diff'?p.selectedTask?.():undefined;
  const branch=()=>req()?.branch || r.repo()?.branch || '';
  const base=()=>req()?.base || r.repo()?.head || '';
  const planned=computed(()=>getPlanTasks(req()));
  const planMixed=computed(()=>hasNonWorktreeWorkspace(planned()));
  const title=()=>p.kind==='tasks'
    ? '暂无执行任务'
    : p.running?'暂无已保存的改动':'暂无代码改动';
  const hint=()=>inspectorEmptyHint({
    kind:p.kind,
    state:state(),
    running:p.running,
    plannedCount:planned().length,
    task:task()
  });
  const showRefresh=()=>p.kind==='diff' && !!p.running && !!p.onRefresh;
  const mobileCard=()=>!!p.mobileGlass || !platform.desktop;
  return <View testID={p.kind==='tasks'?'inspector-tasks-empty':'inspector-diff-empty'}
    class={mobileCard()?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:`rounded-[10px] bg-sidebar/45 border border-border/70 ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`}
    style={mobileCard()?mobileMinimalCardSurface({radius:20}):undefined}>
    <View class="flex-row flex-wrap items-center justify-between gap-2">
      <View class="flex-row items-center gap-2" style={{minWidth:0}}>
        <View style={{flexShrink:0}}>
          <StatusDot tone={requirementTone(state())} activity={!task() && p.running?'running':requirementActivity(state())}/>
        </View>
        <Text class={`${typeClass.caption} font-semibold text-foreground`}>
          {p.kind==='diff'?'会话'+stageLabel():stageLabel()}
        </Text>
      </View>
      <If when={!!branch()}>
        <View class="flex-row items-center gap-1 px-2 py-1 rounded-md bg-muted/75" style={{maxWidth:'100%',minWidth:0}}>
          <View style={{flexShrink:0}}><Glyph name="branch" size={11} tone="muted"/></View>
          <Text class={`${typeClass.micro} text-muted-foreground`} style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {base()?branch()+' · '+base().slice(0,7):branch()}
          </Text>
        </View>
      </If>
    </View>
    <If when={task()}>{selected=>
      <View testID="inspector-diff-task-status" class="flex-row items-center gap-2" style={{minWidth:0}}>
        <View style={{flexShrink:0}}>
          <StatusDot tone={taskTone(selected().state)} activity={taskActivity(selected())} intensity="strong"/>
        </View>
        <Text class={`flex-1 ${typeClass.caption} font-medium text-foreground`}
          style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
          {getTaskSpec(selected()).title || taskStage(selected())}
        </Text>
      </View>
    }</If>
    <EmptyState
      align="start"
      compact
      class="px-0 py-0"
      icon={task()?undefined:(p.kind==='tasks'?'tree':'fileDiff')}
      title={task()?diffSelectedTaskEmptyStatus(task()!):title()}
      description={hint()}
      actionLabel={showRefresh()?'刷新改动':undefined}
      onAction={showRefresh()?p.onRefresh:undefined}
      actionVariant="secondary"
      actionBusy={p.refreshing}/>
    <If when={planned().length>0}>
      <View class={mobileCard()?`${layoutSpace.rowPad} gap-2`:`rounded-lg bg-card ${layoutSpace.rowPad} gap-2`}
        style={mobileCard()?mobileMinimalCardSurface({level:'inset'}):undefined}>
        <View class="flex-row items-center justify-between gap-2">
          <Text role="header" accessibilityLevel={3} class={`${typeClass.caption} font-medium text-foreground`}>计划任务</Text>
          <Text class={captionClass} style={tabular}>{planned().length+' 项'}</Text>
        </View>
        <View class="gap-1">
          <Each of={planned()} key={t=>t.key}>{(t,idx)=><View class="flex-row items-start gap-2" style={{minWidth:0}}>
            <Text class={captionClass} style={{...tabular,minWidth:16}}>{(idx()+1)+'.'}</Text>
            <View class="flex-1 flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
              <Text class={`${typeClass.caption} text-foreground`} style={{minWidth:0,flexShrink:1,numberOfLines:2,textOverflow:'ellipsis'}}>{t().title}</Text>
              <TaskWorkspaceBadge workspace={t().workspace} mixed={planMixed()}/>
            </View>
          </View>}</Each>
        </View>
      </View>
    </If>
  </View>;
}

export function InspectorAttentionBanner(p:{
  repo:RepoStore;
  compact?:boolean;
  mobileGlass?:boolean;
  inBoard?:boolean;
  onQuotePost?:(post:BoardPost)=>void;
}){
  const r=p.repo;
  const attention=r.sessionAttention;
  const req=r.selectedRequirement;
  const tasks=r.sessionTasks;
  const canResume=computed(()=>!r.readOnly() && canResumeRequirement(req(),r.enabledSessionTasks()));
  const singleSleepingForUser=computed(()=>
    attention().sleepingForUser.length===1 && !r.readOnly() && canWakeSleepingTask(attention().sleepingForUser[0],req())
      ? attention().sleepingForUser[0]
      : undefined
  );
  const mobileSurface=()=>!!p.mobileGlass || !platform.desktop;
  const cardSurface=(tone:'danger'|'warning')=>{
    if(mobileSurface()){
      return tone==='danger'
        ? mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16})
        : {
          ...mobileMinimalCardSurface({level:'inset',radius:16}),
          backgroundColor:color.tintWarning,
          borderWidth:1,
          borderColor:color.tintWarningBorder
        };
    }
    return tone==='danger'
      ? {borderWidth:1,borderColor:color.tintDangerBorder}
      : {borderWidth:1,borderColor:color.tintWarningBorder};
  };
  const cardClass=(tone:'danger'|'warning')=>`${layoutSpace.rowPad} gap-2 `+(mobileSurface()
    ? ''
    : tone==='danger'
      ? 'rounded-[10px] bg-destructive/10'
      : 'rounded-[10px] bg-warning/10');

  return <If when={attention().hasAttention}>
    <View testID="inspector-attention-banner" class="gap-2" style={{minWidth:0}}>
      <If when={attention().watchdogPaused}>
        <View testID="attention-watchdog-banner" accessibilityLiveRegion="polite" class={cardClass('danger')} style={cardSurface('danger')}>
          <View class="flex-row items-center gap-2" style={{minWidth:0}}>
            <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
            <Text class={`flex-1 ${typeClass.caption} font-semibold text-destructive`} style={{minWidth:0}}>
              Watchdog 已暂停协作
            </Text>
          </View>
          <Text class={`${typeClass.caption} text-foreground/90`} style={{userSelect:'text'}}>
            {attention().watchdogMessage}
          </Text>
          <View class="flex-row flex-wrap items-center gap-2">
            <If when={!p.inBoard}>
              <Action variant="secondary" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="查看公告板"
                onPress={()=>r.openBoardInspector(attention().watchdogPost?.id)}/>
            </If>
            <If when={canResume()}>
              <CoordinatorAction repo={r} action="resume" variant="primary" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="继续执行"/>
            </If>
          </View>
        </View>
      </If>

      <If when={attention().latestUserMention}>
        {latest=><View testID="attention-user-mention-banner" accessibilityLiveRegion="polite" class={cardClass('warning')} style={cardSurface('warning')}>
          <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
            <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
              <View style={{flexShrink:0}}><StatusDot tone="warning" activity="waiting"/></View>
              <Text class={`flex-1 ${typeClass.caption} font-semibold text-warning`} style={{minWidth:0}}>
                {attention().userMentions.length>1
                  ? '公告板有 '+attention().userMentions.length+' 条 @你 待关注'
                  : '公告板有 @你 待关注'}
              </Text>
            </View>
            <Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,flexShrink:0}}>
              {'#'+latest().id}
            </Text>
          </View>
          <Text class={`${typeClass.caption} text-foreground/90`} style={{numberOfLines:2,textOverflow:'ellipsis',userSelect:'text'}}>
            {boardAuthorLabel(latest(),tasks())+'：'+latest().body.replace(/\s+/g,' ').trim()}
          </Text>
          <If when={!p.inBoard || (!!p.onQuotePost && !r.readOnly() && !r.disconnected())}>
            <View class="flex-row flex-wrap items-center gap-2">
              <If when={!p.inBoard} else={
                <Action variant="tonal" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile}
                  leadingIcon="quote" label="引用到对话"
                  busy={r.boardAttachments.quotingPostId()===latest().id}
                  busyLabel="准备中"
                  disabled={r.boardAttachments.quotingPostId()!==null && r.boardAttachments.quotingPostId()!==latest().id}
                  onPress={()=>p.onQuotePost!(latest())}/>
              }>
                <Action variant="tonal" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="前往公告板"
                  onPress={()=>r.openBoardInspector(latest().id)}/>
              </If>
            </View>
          </If>
        </View>}
      </If>

      <If when={!attention().watchdogPaused && attention().sleepingForUser.length>0}>
        <View testID="attention-sleeping-user-banner" accessibilityLiveRegion="polite" class={cardClass('warning')} style={cardSurface('warning')}>
          <View class="flex-row items-center gap-2" style={{minWidth:0}}>
            <View style={{flexShrink:0}}><StatusDot tone="warning" activity="waiting"/></View>
            <Text class={`flex-1 ${typeClass.caption} font-semibold text-warning`} style={{minWidth:0}}>
              {attention().sleepingForUser.length>1
                ? attention().sleepingForUser.length+' 项任务休眠等待你回应'
                : '任务休眠等待你回应'}
            </Text>
          </View>
          <If when={p.inBoard}>
            <View class="gap-1">
              <Each of={attention().sleepingForUser} key={t=>t.id}>
                {task=><Text class={`${typeClass.caption} text-foreground/90`} style={{numberOfLines:2,textOverflow:'ellipsis',userSelect:'text'}}>
                  {getTaskSpec(task()).title+'：'+formatTaskSleepSummary(task())}
                </Text>}
              </Each>
            </View>
            <View class="flex-row flex-wrap items-center gap-2">
              <If when={singleSleepingForUser()}>
                {target=><Action variant="secondary" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="唤醒"
                  busy={r.actionBusy('wake-task',r.activeRepo(),r.requirement(),target().id)}
                  busyLabel="唤醒中"
                  onPress={()=>void r.wakeTask(target().id)}/>}
              </If>
            </View>
          </If>
        </View>
      </If>
    </View>
  </If>;
}
