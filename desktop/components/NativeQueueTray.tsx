import {computed,effect,keyboardFrame,linkedSignal,reduceMotion,Text,untracked,View,windowSize} from 'nsh';
import {Button} from 'nsh/base';
import {
  Action,AppScroll,Glyph,IconButton,Spinner,StatusDot,
  captionClass,color,focusRingClass,hapticImpact,hapticSelection,mobileMinimalCardSurface,mobileTouchSize,
  pressScale,pressTransition,radius,softShadow,space,springLayout,tabular,typeClass
} from '../../shared/ui';
import {getMessageAttachments,getTaskSpec,type QueuedNativeMessage,type RepoStore} from '../store/repoStore';

export function queuedAttachmentCount(item:Pick<QueuedNativeMessage,'attachments'|'parsedAttachments'>):number{
  return getMessageAttachments(item).length;
}

export function summarizeQueuedMessage(item:Pick<QueuedNativeMessage,'content'|'attachments'|'parsedAttachments'>):string{
  const single=item.content.replace(/\s+/g,' ').trim();
  if(single)return single;
  const count=queuedAttachmentCount(item);
  return count>0?'仅附件消息':'待发送消息';
}

function queueTouchHitSlop(visualHeight:number,horizontal=2){
  const target=mobileTouchSize();
  if(!target)return undefined;
  const y=Math.max(0,Math.ceil((target-visualHeight)/2));
  return y>0 || horizontal>0?{top:y,bottom:y,left:horizontal,right:horizontal}:undefined;
}

export function NativeQueueTray(p:{
  repo:RepoStore;
  compact:()=>boolean;
  hidden?:()=>boolean;
  onPromote?:()=>void;
}){
  const r=p.repo;
  const req=()=>r.selectedRequirement();
  const items=computed(()=>r.queuedMessages());
  const visible=computed(()=>!p.hidden?.() && items().length>0);
  const isRunning=computed(()=>(req()?.nativeLive ?? req()?.state==='planning') || r.interrupting());
  const isInterrupting=computed(()=>r.interrupting());
  const isCompact=()=>r.mobile || p.compact();
  const mobileKeyboardOpen=computed(()=>r.mobile && keyboardFrame().height>0);

  const expanded=linkedSignal<boolean>(()=>{
    void r.draftKey();
    void mobileKeyboardOpen();
    return !mobileKeyboardOpen();
  });

  const layoutSig=computed(()=>items().length+':'+(expanded()?1:0)+':'+(isRunning()?1:0));
  let lastDraftKey=untracked(()=>r.draftKey());
  let lastLayoutSig=untracked(layoutSig);
  effect(()=>{
    const key=r.draftKey(),sig=layoutSig();
    if(key!==lastDraftKey){
      lastDraftKey=key;
      lastLayoutSig=sig;
      return;
    }
    if(sig===lastLayoutSig)return;
    lastLayoutSig=sig;
    if(!reduceMotion())springLayout('fluid');
  });

  const boundedScroll=computed(()=>expanded() && items().length>(r.mobile?2:3));
  const scrollMaxHeight=computed(()=>r.mobile
    ? Math.max(88,Math.round(windowSize().height*(mobileKeyboardOpen()?0.18:0.24)))
    : 168);

  const headerTitle=()=>'待发送队列 ('+items().length+')';
  const headerStateText=()=>{
    if(isRunning()){
      if(isInterrupting())return isCompact()?'正在打断':'正在打断上一轮，其余保持排队';
      return isCompact()?'完成后续发':'回复完成后自动续发';
    }
    if(req()?.state==='planning'){
      return isCompact()?'分析后续发':'当前分析完成后自动续发';
    }
    return isCompact()?'已暂停':'已暂停 · 不会自动发送';
  };
  const firstPreview=()=>items().length?summarizeQueuedMessage(items()[0]):'';
  const actionsDisabled=computed(()=>r.readOnly() || r.disconnected() || r.busy());

  const headerHeight=()=>r.mobile?34:30;

  function toggleExpanded(){
    hapticSelection();
    if(!reduceMotion())springLayout('fluid');
    expanded.set(!expanded());
  }

  function renderItem(item:()=>QueuedNativeMessage,index:()=>number){
    const isPending=()=>item().id<=0 || !!item().clientId;
    const summary=()=>summarizeQueuedMessage(item());
    const attCount=()=>queuedAttachmentCount(item());
    const targetTaskTitle=()=>{
      const taskId=item().targetTaskId?.trim();
      if(!taskId)return '';
      const task=r.sessionTasksById().get(taskId);
      return (task && getTaskSpec(task).title) || taskId;
    };
    const promoting=()=>!isPending() && r.actionBusy('promote-queued',r.activeRepo(),r.requirement(),String(item().id));
    const recalling=()=>!isPending() && r.actionBusy('recall-queued',r.activeRepo(),r.requirement(),String(item().id));
    const deleting=()=>!isPending() && r.actionBusy('delete-queued',r.activeRepo(),r.requirement(),String(item().id));
    const rowActionBusy=()=>promoting() || recalling() || deleting();
    const rowDisabled=()=>actionsDisabled() || rowActionBusy();
    const promoteLabel=()=>isRunning()?'立即打断':'立即发送';
    const promoteHint=()=>isRunning()?'立即打断当前回复并发送此条':'立即发送此条消息';

    return <View testID={'native-queue-item-'+item().id}
      class="flex-row items-center gap-2 border-t border-border/55"
      style={{
        minWidth:0,
        minHeight:r.mobile?44:34,
        paddingHorizontal:r.mobile?space.md:space.sm,
        paddingVertical:r.mobile?space.sm:space.xs
      }}>
      <View class="shrink-0 items-center justify-center rounded-full bg-secondary/90"
        style={{minWidth:18,height:18,paddingHorizontal:4}}>
        <Text class={`${typeClass.micro} font-medium text-muted-foreground`} style={tabular}>
          {String(index()+1)}
        </Text>
      </View>
      <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
        <If when={!!targetTaskTitle()}>
          <View testID={'native-queue-task-'+item().id}
            accessibilityLabel={'目标任务 '+targetTaskTitle()}
            class="shrink-0 flex-row items-center gap-1 rounded-md bg-task-avatar/85 px-2"
            style={{minHeight:18,maxWidth:isCompact()?96:140,minWidth:0}}>
            <View accessible={false} style={{flexShrink:0}}>
              <Glyph name="tree" size={11} tone="muted" animate={false}/>
            </View>
            <Text class={`${typeClass.micro} font-medium text-task-ink`}
              style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {targetTaskTitle()}
            </Text>
          </View>
        </If>
        <Text class={`${isCompact()?typeClass.caption:typeClass.label} text-foreground`}
          style={{flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
          {summary()}
        </Text>
        <If when={attCount()>0}>
          <View testID={'native-queue-attachments-'+item().id}
            accessibilityLabel={attCount()+' 个附件'}
            class="shrink-0 flex-row items-center gap-1 rounded-md bg-secondary/85 px-2"
            style={{minHeight:18}}>
            <Glyph name="attach" size={11} tone="muted" animate={false}/>
            <Text class={`${typeClass.micro} font-medium text-muted-foreground`} style={tabular}>
              {String(attCount())}
            </Text>
          </View>
        </If>
      </View>
      <If when={isPending()} else={
        <View class={`shrink-0 flex-row items-center ${r.mobile?'gap-2':'gap-1'}`}>
          <Action testID={'native-queue-promote-'+item().id}
            size={r.mobile?'md':'sm'}
            compact={!r.mobile}
            touch={r.mobile}
            variant={isRunning()?'tonal':'secondary'}
            leadingIcon={isRunning()?'send':'play'}
            label={promoteLabel()}
            hint={promoteHint()}
            disabled={rowDisabled()}
            busy={promoting()}
            onPress={()=>{
              if(rowDisabled())return;
              hapticImpact(isRunning()?'medium':'light');
              p.onPromote?.();
              void r.promoteQueuedMessage(item().id);
            }}/>
          <IconButton testID={'native-queue-recall-'+item().id}
            size="sm"
            compact={!r.mobile}
            touch={r.mobile}
            icon="edit"
            iconSize={13}
            label="撤回编辑"
            hint="撤回并放入输入框编辑"
            disabled={rowDisabled()}
            busy={recalling()}
            onPress={()=>{
              if(rowDisabled())return;
              hapticImpact('light');
              void r.recallQueuedMessage(item().id);
            }}/>
          <IconButton testID={'native-queue-delete-'+item().id}
            size="sm"
            compact={!r.mobile}
            touch={r.mobile}
            danger
            icon="trash"
            iconSize={13}
            label="删除"
            hint="从待发送队列删除"
            disabled={rowDisabled()}
            busy={deleting()}
            onPress={()=>{
              if(rowDisabled())return;
              hapticImpact('light');
              void r.deleteQueuedMessage(item().id);
            }}/>
        </View>
      }>
        <View testID={'native-queue-pending-'+item().id} accessibilityLiveRegion="polite" class="shrink-0 flex-row items-center gap-1 px-1">
          <Spinner size={12} tone="muted"/>
          <Text class={captionClass}>入队中</Text>
        </View>
      </If>
    </View>;
  }

  function renderRows(){
    return <View style={{minWidth:0}}>
      <Each of={items()} key={item=>item.clientId??String(item.id)}>
        {(item,index)=>renderItem(item,index)}
      </Each>
    </View>;
  }

  return <If when={visible()}>
    <View testID="native-queue-tray"
      class="mb-2 overflow-hidden"
      style={{
        minWidth:0,
        ...(r.mobile
          ? {
            ...mobileMinimalCardSurface({tone:isRunning()?'default':'muted',radius:16}),
            ...(!isRunning()?{borderWidth:1,borderColor:color.tintWarningBorder}:{})
          }
          : {
            borderRadius:radius.dialog,
            backgroundColor:color.paper,
            borderWidth:1,
            borderColor:isRunning()?color.line:color.tintWarningBorder,
            boxShadow:softShadow()
          })
      }}>
      <Button testID="native-queue-tray-header"
        expanded={expanded()}
        accessibilityLabel={headerTitle()+'，'+headerStateText()}
        accessibilityHint={expanded()?'收期待发送队列':'展开待发送队列'}
        hitSlop={queueTouchHitSlop(headerHeight(),0)}
        onPress={toggleExpanded}
        class={'flex-row items-center gap-2 hover:bg-muted/45 active:bg-accent/50 '+focusRingClass}
        activeStyle={pressScale()}
        style={{
          minWidth:0,
          minHeight:headerHeight(),
          paddingHorizontal:r.mobile?space.md:space.sm,
          paddingVertical:space.xs,
          backgroundColor:isRunning()?'transparent':color.tintWarningSubtle,
          ...pressTransition()
        }}>
        <View accessible={false} class="shrink-0">
          <StatusDot
            tone={isRunning()?(isInterrupting()?'warning':'primary'):'warning'}
            activity={isRunning()?(isInterrupting()?'waiting':'running'):'static'}/>
        </View>
        <Text class={`${typeClass.caption} font-semibold shrink-0`}
          classList={{
            'text-foreground':isRunning(),
            'text-warning':!isRunning()
          }}
          style={tabular}>
          {headerTitle()}
        </Text>
        <Text class={typeClass.caption}
          classList={{
            'text-muted-foreground':isRunning() && !isInterrupting(),
            'text-warning':!isRunning() || isInterrupting()
          }}
          style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
          {headerStateText()}
        </Text>
        <If when={!expanded()}>
          <Text class={`flex-1 ${captionClass}`}
            style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {'· '+firstPreview()}
          </Text>
        </If>
        <If when={expanded()}>
          <View class="flex-1" style={{minWidth:0}}/>
        </If>
        <View class="shrink-0 flex-row items-center gap-1">
          <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>
            {expanded()?'收起':'展开'}
          </Text>
          <Glyph name={expanded()?'chevronDown':'chevronUp'} size={12} tone="muted" animate={false}/>
        </View>
      </Button>
      <If when={expanded()}>
        <If when={boundedScroll()} else={renderRows()}>
          <AppScroll testID="native-queue-tray-scroll" style={{maxHeight:scrollMaxHeight()}} keyboardShouldPersistTaps="handled">
            {renderRows()}
          </AppScroll>
        </If>
      </If>
    </View>
  </If>;
}
