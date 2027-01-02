import {Animated,batch,cleanup,Clipboard,computed,createAnimatedValue,effect,linkedSignal,localeSettings,platform,reduceMotion,signal,Text,untracked,View,type CompositeAnimation,type PressEvent,type ScrollRef,type ViewRef,type ViewStyle} from 'nsh';
import {Button,type TextViewBlock,type TextViewDocument,type TextViewInline,type TextViewTable} from 'nsh/base';
import {formatAccessError} from '../../shared/request';
import {activityTitle,isAgentOperation,shouldShowWorkspaceBadge,taskWorkspace,type TaskActivity} from '../../shared/tasks';
import {ReportBody} from '../WorkbenchUI';
import type {OpenPreviewFn} from './AttachmentPreviewDialog';
import {CoordinatorAction,RestartSleepingRecoveryBanner} from './CoordinatorAction';
import {
  InspectorAttentionBanner,InspectorEmptyCard,TaskStatusHint,TaskWorkspaceBadge,fileKindMeta,formatTaskSleepSummary,
  inspectorBackLabel,isTaskDiffable,normalizeRepoPath,splitPathParts,stripShellWrapper,taskDiffUnavailableReason,taskStage,taskTone
} from './inspectorShared';
import {
  Action,AppProgress,AppScroll,AppTab,AppTabs,Collapsible,Glyph,IconButton,StatusDot,TextView,captionClass,codeFont,color,discussionBadgeSurface,easeOutCurve,focusRingClass,
  formatDuration,formatMessageTime,hapticImpact,hapticSelection,headingClass,layoutSpace,mobileMinimalCardSurface,motion,pressTransition,pushToast,radius,space,spring,tabular,toneTextClass,typeClass,typeScale,
  textScale,type SemanticTone,type SymbolName,type TextViewStyles
} from '../../shared/ui';
import {
  buildStepTitle,canPromoteDirectTask,canRollbackDirectTask,canWakeSleepingTask,formatBoardMentionKey,getTaskSpec,
  canCommitDirectTask,directTaskPaths,isTaskActive,isTaskComplete,isTaskSleeping,parseWorkspaceChanges,selectCanvasBuildView,taskSummary,taskWorkspaceEntries,
  type BuildStep,type RepoInspectorItem,type RepoStore,type TaskChangedFile,type TaskCommand,type TaskContextUsage,type TaskRow
} from '../store/repoStore';
import {
  CATEGORY_GROUP_LABELS,DEFAULT_OPERATION_WINDOW,operationStateMeta,sliceOperationEntries,summarizeTaskOperations,
  type NormalizedTaskOperation,type OperationAutoReviewMeta,type OperationCategory,type OperationDisplayEntry,type OperationFilterMode,type OperationGroupEntry,type OperationStateKey
} from './taskOperationModel';

type TimelineRow=NonNullable<ReturnType<RepoStore['snapshot']>>['timeline'][number];

type DetailTab='overview'|'logs';
type OperationReadingState={
  scope:string;
  filter:OperationFilterMode|null;
  showAll:boolean;
  windowEnd?:string;
  groups:Map<string,boolean>;
  details:Set<string>;
  outputs:Set<string>;
};
type DetailSection='goal'|'error';
type DetailReadingState={
  scope:string;
  tab:DetailTab;
  offset:number;
  tabOffsets:Record<DetailTab,number>;
  expanded:Set<DetailSection>;
  stagesOpen?:boolean;
  error?:string;
  deliveryWidth?:number;
  operations?:{y:number;height:number;count:number;filter:OperationFilterMode};
};
type InspectorEntry=NonNullable<ReturnType<RepoStore['activeInspector']>>;
const detailReadingByEntry=new WeakMap<InspectorEntry,DetailReadingState>();
const operationReadingByEntry=new WeakMap<InspectorEntry,OperationReadingState>();
const pendingDetailTabByEntry=new WeakMap<InspectorEntry,DetailTab>();

function taskMainCardClass(mobile:boolean,extra?:string){
  return (mobile
    ? `${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`
    : `rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`)+(extra?' '+extra:'');
}

function taskMainCardStyle(mobile:boolean):ViewStyle{
  return mobile?{...mobileMinimalCardSurface({radius:20}),minWidth:0}:{minWidth:0};
}

function taskGroupCardClass(mobile:boolean,muted=false){
  if(mobile)return 'p-2 gap-1';
  return muted
    ? 'rounded-[10px] border border-border/70 bg-sidebar/45 p-2 gap-1'
    : 'rounded-[10px] border border-border bg-card p-2 gap-1';
}

function taskGroupCardStyle(mobile:boolean,muted=false):ViewStyle{
  if(!mobile)return {minWidth:0};
  return {
    ...mobileMinimalCardSurface(muted?{level:'inset',radius:20}:{radius:20}),
    minWidth:0
  };
}

function taskInsetClass(mobile:boolean,extra?:string){
  return (mobile
    ? `${layoutSpace.rowPad} gap-2`
    : `rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.rowPad} gap-2`)+(extra?' '+extra:'');
}

function taskInsetStyle(mobile:boolean):ViewStyle{
  return mobile?{...mobileMinimalCardSurface({level:'inset'}),minWidth:0}:{minWidth:0};
}

function taskAlertCardClass(mobile:boolean,tone:'danger'|'warning'|'lead'){
  const pad=mobile?`${layoutSpace.cardPadMobile} gap-2`:`${layoutSpace.cardPadDesktop} gap-2`;
  if(mobile)return pad;
  if(tone==='danger')return `${pad} rounded-[10px] bg-destructive/10`;
  if(tone==='warning')return `${pad} rounded-[10px] bg-warning/10`;
  return `${pad} rounded-[10px] bg-action-soft/45`;
}

function taskAlertCardStyle(mobile:boolean,tone:'danger'|'warning'|'lead'):ViewStyle{
  if(mobile){
    if(tone==='danger')return {...mobileMinimalCardSurface({level:'inset',tone:'danger',radius:20}),minWidth:0};
    if(tone==='warning')return {
      ...mobileMinimalCardSurface({level:'inset',radius:20}),
      backgroundColor:color.tintWarning,
      borderWidth:1,
      borderColor:color.tintWarningBorder,
      minWidth:0
    };
    return {
      ...mobileMinimalCardSurface({level:'inset',radius:20}),
      backgroundColor:color.tintAccent,
      borderWidth:1,
      borderColor:color.tintAccentBorder,
      minWidth:0
    };
  }
  if(tone==='danger')return {borderWidth:1,borderColor:color.tintDangerBorder,minWidth:0};
  if(tone==='warning')return {borderWidth:1,borderColor:color.tintWarningBorder,minWidth:0};
  return {borderWidth:1,borderColor:color.tintAccentBorder,minWidth:0};
}

function taskRedoLabel(task:TaskRow):string{
  const mode=getTaskSpec(task).workspace;
  if(mode==='direct')return '新建执行会话重做';
  if(mode==='readonly')return '在当前目录只读重做';
  if(mode==='canvas')return '新建画布会话重做';
  return '新建工作区重做';
}

function operationCategoryIcon(category:OperationCategory):SymbolName{
  if(category==='file')return 'files';
  if(category==='tool')return 'system';
  return 'terminal';
}

function operationStateTextClass(tone:SemanticTone):string{
  if(tone==='danger')return `${typeClass.caption} font-medium text-destructive`;
  if(tone==='primary')return `${typeClass.caption} font-medium text-primary`;
  if(tone==='warning')return `${typeClass.caption} font-medium text-warning`;
  return captionClass;
}

function isDeclinedWarningOnly(target:{
  state:OperationStateKey;
  autoReview:OperationAutoReviewMeta|null;
  error?:string;
  hasError?:boolean;
}):boolean{
  return target.state==='declined' && !target.autoReview?.escalated && !target.error && !target.hasError;
}

function OperationOutputToggle(p:{itemKey:string;title:string;expanded:boolean;onToggle:()=>void}){
  const id='command-output-'+p.itemKey;
  return <Action testID={id} focusId={id} variant="subtle" size="sm" touch={!platform.desktop}
    expanded={p.expanded} label={p.expanded?'收起输出':'展开输出'}
    accessibilityLabel={(p.expanded?'收起':'展开')+'命令输出 '+p.title}
    onPress={()=>{hapticImpact('light');p.onToggle();}}/>;
}

function OperationRawDetail(p:{item:()=>NormalizedTaskOperation;indentClass:string;showApprovedReview?:boolean}){
  const approvedReview=()=>{
    if(!p.showApprovedReview)return null;
    const review=p.item().autoReview;
    return review && !review.escalated?review:null;
  };
  return <View testID={'operation-detail-'+p.item().key}
    class={p.indentClass+(platform.desktop
      ?' rounded-md bg-secondary/75 px-2 py-1 gap-1'
      :' rounded-md bg-background/60 border border-border/50 px-2 py-1 gap-1')}
    style={{minWidth:0}}>
    <Text class={`${typeClass.caption} text-muted-foreground`} style={{...codeFont,minWidth:0,userSelect:'text'}}>
      {p.item().raw}
    </Text>
    <If when={approvedReview()}>{review=><View class="flex-row flex-wrap items-center gap-2">
      <View class="px-2 rounded bg-muted/80">
        <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>
          {review().badge}
        </Text>
      </View>
      <If when={!!review().detail}>
        <Text class={captionClass} style={{minWidth:0,flexShrink:1,userSelect:'text'}}>
          {review().detail}
        </Text>
      </If>
    </View>}</If>
  </View>;
}

function RoutineOperationRow(p:{
  item:()=>NormalizedTaskOperation;
  compact:boolean;
  expandedDetails:()=>Set<string>;
  onToggleDetail:(key:string)=>void;
}){
  const detailOpen=computed(()=>p.expandedDetails().has(p.item().key));
  const rowHeight=()=>p.compact?28:26;
  const durationLabel=()=>p.item().duration!=null?formatDuration(p.item().duration!):'';
  const rowContent=()=><>
    <View accessible={false} class="shrink-0 w-[5px] h-[5px] rounded-full bg-muted-foreground/45"/>
    <Text class={`flex-1 ${typeClass.caption} text-foreground/85`}
      style={{...codeFont,minWidth:0,numberOfLines:p.item().hasExpandableDetail?1:0,textOverflow:'ellipsis'}}>
      {p.item().title}
    </Text>
    <If when={!!durationLabel()}>
      <Text class={captionClass} style={{...tabular,maxWidth:'40%'}}>{durationLabel()}</Text>
    </If>
    <If when={p.item().hasExpandableDetail}>
      <Glyph name={detailOpen()?'chevronDown':'chevronRight'} size={12} tone="muted"/>
    </If>
  </>;

  return <View class="gap-1" style={{minWidth:0}}>
    <If when={p.item().hasExpandableDetail} else={
      <View class={`flex-row items-center gap-2 ${layoutSpace.compactRowPad} rounded-md`} style={{minWidth:0,minHeight:rowHeight()}}>
        {rowContent()}
      </View>
    }>
      <Button testID={'operation-row-'+p.item().key}
        expanded={detailOpen()}
        accessibilityLabel={(detailOpen()?'收起':'查看')+'操作详情 '+p.item().title+(durationLabel()?'，耗时 '+durationLabel():'')}
        class={'flex-row items-center gap-2 '+layoutSpace.compactRowPad+' rounded-md bg-transparent hover:bg-muted/60 active:bg-accent/65 '+focusRingClass}
        style={{minWidth:0,minHeight:rowHeight(),...pressTransition()}}
        onPress={()=>{hapticImpact('light');p.onToggleDetail(p.item().key);}}>
        {rowContent()}
      </Button>
    </If>
    <If when={detailOpen()}>
      <OperationRawDetail item={p.item} indentClass="ml-3" showApprovedReview/>
    </If>
  </View>;
}

function DetailedOperationRow(p:{
  item:()=>NormalizedTaskOperation;
  isLive:()=>boolean;
  compact:boolean;
  inTintedGroup?:boolean;
  expandedDetails:()=>Set<string>;
  expandedOutputs:()=>Set<string>;
  onToggleDetail:(key:string)=>void;
  onToggleOutput:(key:string)=>void;
}){
  const stateMeta=computed(()=>operationStateMeta(p.item()));
  const detailOpen=computed(()=>p.expandedDetails().has(p.item().key));
  const outputOpen=computed(()=>p.expandedOutputs().has(p.item().key));
  const showStateLabel=()=>p.item().state!=='success' || !!p.item().autoReview?.escalated || p.item().isIssue;
  const stateTextClass=()=>operationStateTextClass(stateMeta().tone);
  const headerHeight=()=>p.compact?28:24;
  const headerContent=()=><>
    <View class="shrink-0">
      <StatusDot tone={stateMeta().tone} activity={p.isLive() && p.item().isRunning?'running':'static'}/>
    </View>
    <Text class={`flex-1 ${typeClass.caption} `+(p.item().isIssue?'font-medium text-foreground':'text-foreground')}
      style={{...codeFont,minWidth:0,numberOfLines:p.item().hasExpandableDetail?1:0,textOverflow:'ellipsis'}}>
      {p.item().title}
    </Text>
    <If when={p.item().hasExpandableDetail}>
      <View class="shrink-0" style={{
        transform:[{rotate:detailOpen()?'180deg':'0deg'}],
        transitionProperty:'transform',
        transitionDuration:reduceMotion()?0:motion.reveal,
        transitionTimingFunction:easeOutCurve
      }}>
        <Glyph name="chevronDown" size={12} tone="muted"/>
      </View>
    </If>
  </>;

  const containerToneClass=()=>{
    if(!p.item().isIssue || p.inTintedGroup)return 'rounded-lg px-2 py-1';
    if(isDeclinedWarningOnly(p.item())){
      return 'rounded-lg bg-warning/[0.08] px-2 py-2';
    }
    return 'rounded-lg bg-destructive/[0.06] px-2 py-2';
  };

  return <View testID={'operation-item-'+p.item().key}
    class={containerToneClass()+' gap-1'}
    style={{minWidth:0}}>
    <If when={p.item().hasExpandableDetail} else={
      <View class="flex-row items-center gap-2" style={{minWidth:0,minHeight:headerHeight()}}>
        {headerContent()}
      </View>
    }>
      <Button testID={'operation-row-'+p.item().key}
        expanded={detailOpen()}
        accessibilityLabel={(detailOpen()?'收起':'查看')+'原始操作 '+p.item().title}
        class={'flex-row items-center gap-2 px-1 py-1 rounded-md bg-transparent hover:bg-muted/55 active:bg-accent/65 '+focusRingClass}
        style={{marginHorizontal:-space.xs,minWidth:0,minHeight:headerHeight(),...pressTransition()}}
        onPress={()=>{hapticImpact('light');p.onToggleDetail(p.item().key);}}>
        {headerContent()}
      </Button>
    </If>
    <View class="flex-row flex-wrap items-center gap-x-2 gap-y-1 pl-4">
      <If when={showStateLabel()}>
        <Text class={stateTextClass()}>{stateMeta().label}</Text>
      </If>
      <If when={p.item().command.rawExitCode!=null}>
        <Text class={captionClass} style={tabular}>{'退出码 '+p.item().command.rawExitCode}</Text>
      </If>
      <If when={p.item().duration!=null}>
        <Text class={captionClass} style={tabular}>{formatDuration(p.item().duration!)}</Text>
      </If>
      <If when={p.item().hasOutput}>
        <OperationOutputToggle itemKey={p.item().key} title={p.item().title}
          expanded={outputOpen()} onToggle={()=>p.onToggleOutput(p.item().key)}/>
      </If>
    </View>
    <If when={p.item().autoReview}>{review=><View class="flex-row flex-wrap items-center gap-2 pl-4">
      <View class={'px-2 rounded '+(review().escalated?'bg-destructive/[0.06]':'bg-muted/80')}>
        <Text class={`${typeClass.micro} font-medium `+(review().escalated?'text-destructive':'text-muted-foreground')}>
          {review().badge}
        </Text>
      </View>
      <If when={!!review().detail}>
        <Text class={captionClass} style={{minWidth:0,flexShrink:1,userSelect:'text'}}>
          {review().detail}
        </Text>
      </If>
    </View>}</If>
    <If when={p.item().error || (p.item().state==='failed' && '命令异常退出')}>
      {error=><Text class={`pl-4 ${typeClass.caption} text-destructive`} style={{userSelect:'text'}}>{error()}</Text>}
    </If>
    <If when={detailOpen()}>
      <OperationRawDetail item={p.item} indentClass="ml-4"/>
    </If>
    <If when={outputOpen() && p.item().command.output}>
      {output=><View class={platform.desktop?'ml-4 rounded-md bg-secondary/75 px-2 py-2':'ml-4 rounded-md bg-background/60 border border-border/50 px-2 py-2'} style={{minWidth:0}}>
        <Text class={`${typeClass.caption} text-foreground`} style={codeFont}>{output()}</Text>
      </View>}
    </If>
  </View>;
}

function OperationItemRow(p:{
  item:()=>NormalizedTaskOperation;
  isLive:()=>boolean;
  compact:boolean;
  inTintedGroup?:boolean;
  expandedDetails:()=>Set<string>;
  expandedOutputs:()=>Set<string>;
  onToggleDetail:(key:string)=>void;
  onToggleOutput:(key:string)=>void;
}){
  const isDetailed=()=>p.item().needsAttention || p.item().hasOutput || p.item().state!=='success';
  return <If when={isDetailed()} else={
    <RoutineOperationRow item={p.item} compact={p.compact}
      expandedDetails={p.expandedDetails} onToggleDetail={p.onToggleDetail}/>
  }>
    <DetailedOperationRow item={p.item} isLive={p.isLive} compact={p.compact}
      inTintedGroup={p.inTintedGroup}
      expandedDetails={p.expandedDetails} expandedOutputs={p.expandedOutputs}
      onToggleDetail={p.onToggleDetail} onToggleOutput={p.onToggleOutput}/>
  </If>;
}

function OperationGroupRow(p:{
  group:()=>OperationGroupEntry;
  isLive:()=>boolean;
  compact:boolean;
  open:()=>boolean;
  expandedDetails:()=>Set<string>;
  expandedOutputs:()=>Set<string>;
  onToggleGroup:(group:OperationGroupEntry)=>void;
  onToggleDetail:(key:string)=>void;
  onToggleOutput:(key:string)=>void;
}){
  const stateMeta=computed(()=>operationStateMeta(p.group()));
  const hasStatus=computed(()=>
    p.group().state!=='success' || !!p.group().autoReview?.escalated || p.group().isIssue || p.group().isRunning
  );
  const isWarningIssue=computed(()=>p.group().isIssue && isDeclinedWarningOnly(p.group()));
  const rowHeight=()=>p.compact?30:28;
  const durationLabel=()=>p.group().totalDuration!=null?formatDuration(p.group().totalDuration!):'';
  const accessibilityLabel=()=>{
    const group=p.group();
    const parts:string[]=[(p.open()?'收起':'展开')+CATEGORY_GROUP_LABELS[group.category],'共 '+group.count+' 项'];
    if(hasStatus())parts.push(stateMeta().label);
    if(durationLabel())parts.push((p.group().count>1?'总耗时 ':'耗时 ')+durationLabel());
    return parts.join('，');
  };
  const outerClass=()=>{
    if(!p.group().isIssue)return 'gap-1';
    if(isWarningIssue())return 'rounded-lg bg-warning/[0.08]';
    return 'rounded-lg bg-destructive/[0.06]';
  };
  const detailContainerClass=()=>{
    if(!p.group().isIssue)return 'ml-2 pl-2 border-l border-border/60 gap-1 pt-1';
    if(isWarningIssue())return 'ml-2 pl-2 pr-1 pb-1 border-l border-warning/30 gap-1';
    return 'ml-2 pl-2 pr-1 pb-1 border-l border-destructive/15 gap-1';
  };

  return <View class={outerClass()} style={{minWidth:0}}>
    <Button testID={'operation-group-'+p.group().key}
      expanded={p.open()}
      accessibilityLabel={accessibilityLabel()}
      class={'flex-row items-center gap-2 '+layoutSpace.compactRowPad+' bg-transparent hover:bg-muted/65 active:bg-accent/70 '
        +(p.group().isIssue?'rounded-lg ':'rounded-md ')+focusRingClass}
      style={{minWidth:0,minHeight:rowHeight(),...pressTransition()}}
      onPress={()=>{hapticImpact('light');p.onToggleGroup(p.group());}}>
      <If when={hasStatus()} else={
        <View class="shrink-0">
          <Glyph name={operationCategoryIcon(p.group().category)} size={12} tone="muted"/>
        </View>
      }>
        <View class="shrink-0">
          <StatusDot tone={stateMeta().tone} activity={p.isLive() && p.group().isRunning?'running':'static'}/>
        </View>
      </If>
      <View class="flex-1 flex-row flex-wrap items-center gap-x-2 gap-y-1" style={{minWidth:0}}>
        <Text class={`${typeClass.caption} font-medium `+(p.group().isIssue?'text-foreground':'text-foreground/85')}
          style={{...tabular,flexShrink:1,minWidth:0}}>
          {p.group().label}
        </Text>
        <If when={hasStatus()}>
          <Text class={operationStateTextClass(stateMeta().tone)}>
            {stateMeta().label}
          </Text>
        </If>
        <If when={!!durationLabel()}>
          <Text class={captionClass} style={{...tabular,marginLeft:'auto',flexShrink:1}}>{durationLabel()}</Text>
        </If>
      </View>
      <View class="shrink-0" style={{
        transform:[{rotate:p.open()?'90deg':'0deg'}],
        transitionProperty:'transform',
        transitionDuration:reduceMotion()?0:motion.reveal,
        transitionTimingFunction:easeOutCurve
      }}>
        <Glyph name="chevronRight" size={12} tone="muted"/>
      </View>
    </Button>
    <Collapsible open={p.open()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
      <View class={detailContainerClass()} style={{minWidth:0}}>
        <Each of={p.group().items} key={item=>item.key}>
          {item=><OperationItemRow item={item} isLive={p.isLive} compact={p.compact}
            inTintedGroup={p.group().isIssue}
            expandedDetails={p.expandedDetails} expandedOutputs={p.expandedOutputs}
            onToggleDetail={p.onToggleDetail} onToggleOutput={p.onToggleOutput}/>}
        </Each>
      </View>
    }/>
  </View>;
}

function formatCompactTokens(tokens:number):string{
  if(!Number.isFinite(tokens) || tokens<=0)return '0';
  if(tokens>=999_500){
    const m=tokens/1_000_000;
    const text=m>=10?String(Math.round(m)):m.toFixed(1).replace(/\.0$/,'');
    return text+'M';
  }
  if(tokens>=10_000)return Math.round(tokens/1000)+'k';
  if(tokens>=1_000)return (tokens/1000).toFixed(1).replace(/\.0$/,'')+'k';
  return String(Math.round(tokens));
}

export function formatContextUsage(usage:TaskContextUsage):string{
  const pct=Math.max(0,Math.round((usage.used/usage.size)*100));
  return '上下文 '+formatCompactTokens(usage.used)+' / '+formatCompactTokens(usage.size)+' ('+pct+'%)';
}

export interface DeliveryTableField{
  label:string;value:string;
  labelContent?:TextViewInline[];valueContent?:TextViewInline[];
}
export interface DeliveryTableRecord{fields:DeliveryTableField[]}
export type DeliverySummarySegment=
  | {kind:'markdown';document:TextViewDocument}
  | {kind:'records';records:DeliveryTableRecord[]};
export interface StructuredDeliverySummary{
  lead:string;
  caveats:string[];
  leadDocument?:TextViewDocument;
  caveatDocument?:TextViewDocument;
  segments:DeliverySummarySegment[];
}

type DeliveryMarkdownVariant='body'|'compact';
const DELIVERY_CAVEAT_PATTERN=/未验证|风险|限制|注意/;
const inspectorCompactBody=platform.desktop
  ? {fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight,fontWeight:400 as const}
  : typeScale.body;
const inspectorCompactHeading=platform.desktop
  ? {fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight,fontWeight:600 as const}
  : typeScale.heading;
const inspectorCodeType=platform.desktop
  ? typeScale.caption
  : {fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight,fontWeight:400 as const};
const inspectorCompactBodyClass=platform.desktop?'text-[13px] leading-[18px]':typeClass.body;
const inspectorCodeClass=platform.desktop?typeClass.caption:'text-sm leading-5';
const deliveryMarkdownStyleCache=new Map<string,TextViewStyles>();

function deliveryMarkdownStyles(variant:DeliveryMarkdownVariant='body'):TextViewStyles{
  const ink=color.ink;
  const muted=color.muted;
  const codeBg=color.source;
  const border=color.line;
  const key=variant+'\0'+ink+'\0'+muted+'\0'+codeBg+'\0'+border;
  const cached=deliveryMarkdownStyleCache.get(key);
  if(cached)return cached;
  if(deliveryMarkdownStyleCache.size>=16)deliveryMarkdownStyleCache.clear();
  const isCompact=variant==='compact' && platform.desktop;
  const bodyStyle=isCompact?inspectorCompactBody:typeScale.body;
  const headingStyle=isCompact?inspectorCompactHeading:typeScale.heading;
  const monoStyle={...codeFont,...inspectorCodeType,color:ink};
  const built:TextViewStyles={
    root:{...bodyStyle,color:ink},
    paragraph:{...bodyStyle,color:ink,marginTop:0,marginBottom:0},
    heading:{...headingStyle,color:ink,marginTop:space.sm,marginBottom:0},
    heading1:{...headingStyle,color:ink},
    heading2:{...headingStyle,color:ink},
    heading3:{...headingStyle,color:ink},
    blockquote:{borderColor:border,color:muted},
    codeBlock:{backgroundColor:codeBg,borderRadius:radius.control,borderWidth:1,borderColor:border,padding:platform.desktop?space.sm:space.md},
    codeBlockCode:monoStyle,
    code:{...monoStyle,backgroundColor:codeBg,borderRadius:space.xs,paddingHorizontal:space.xs},
    rule:{borderColor:border}
  };
  deliveryMarkdownStyleCache.set(key,built);
  return built;
}

function inlinePlainText(inlines:readonly TextViewInline[]|undefined):string{
  if(!inlines?.length)return '';
  let out='';
  for(const node of inlines){
    switch(node.type){
      case 'text':
      case 'keyboard':
        out+=node.text;
        break;
      case 'code':
        out+=node.code;
        break;
      case 'math':
        out+=node.tex;
        break;
      case 'break':
        out+=' ';
        break;
      case 'image':
        out+=node.alt??node.title??'';
        break;
      case 'footnoteReference':
        out+='['+node.label+']';
        break;
      case 'custom':
        out+=node.content?inlinePlainText(node.content):(node.text??'');
        break;
      case 'strong':
      case 'emphasis':
      case 'strikethrough':
      case 'underline':
      case 'superscript':
      case 'subscript':
      case 'small':
      case 'highlight':
      case 'textStyle':
      case 'link':
        out+=inlinePlainText(node.content);
        break;
    }
  }
  return out;
}

function hasInteractiveInline(inlines:readonly TextViewInline[]|undefined):boolean{
  if(!inlines?.length)return false;
  for(const node of inlines){
    if(node.type==='link' || node.type==='image' || node.type==='footnoteReference')return true;
    if('content' in node && Array.isArray(node.content) && hasInteractiveInline(node.content))return true;
  }
  return false;
}

function blockPlainText(block:TextViewBlock):string{
  switch(block.type){
    case 'paragraph':
    case 'heading':
      return inlinePlainText(block.content).replace(/\s+/g,' ').trim();
    case 'blockquote':
      return block.children.map(blockPlainText).filter(Boolean).join(' ');
    case 'list':
      return block.items.map(item=>item.children.map(blockPlainText).filter(Boolean).join(' ')).filter(Boolean).join(' ');
    case 'codeBlock':
      return block.code.trim();
    case 'math':
      return block.tex.trim();
    case 'table':
      return [
        block.head.map(c=>inlinePlainText(c.content).trim()).join(' '),
        ...(block.rows??[]).map(row=>row.map(c=>inlinePlainText(c.content).trim()).join(' '))
      ].filter(Boolean).join(' ');
    case 'details':
      return [inlinePlainText(block.summary).trim(),...block.children.map(blockPlainText)].filter(Boolean).join(' ');
    case 'custom':
      return block.content
        ? inlinePlainText(block.content).trim()
        : block.children
          ? block.children.map(blockPlainText).filter(Boolean).join(' ')
          : (block.text??'').trim();
    case 'rule':
      return '';
  }
}

function extractLeadSentence(text:string):string{
  const normalized=text.replace(/\s+/g,' ').trim();
  if(!normalized)return '';
  for(let i=0;i<normalized.length;i++){
    const ch=normalized[i];
    if(ch==='。' || ch==='！' || ch==='？'){
      return normalized.slice(0,i+1).trim();
    }
    if((ch==='.' || ch==='!' || ch==='?') && (i+1===normalized.length || normalized[i+1]===' ')){
      const prev=i>0?normalized[i-1]:'';
      if(!(ch==='.' && prev>='0' && prev<='9')){
        return normalized.slice(0,i+1).trim();
      }
    }
  }
  return normalized;
}

export function transformTableToRecords(table:TextViewTable):DeliveryTableRecord[]{
  const keepCell=(cell:TextViewTable['head'][number])=>(cell.colspan??1)!==1 || hasInteractiveInline(cell.content);
  if(table.head.some(keepCell) || table.rows?.some(row=>row.some(keepCell) || row.length!==table.head.length))return [];
  return (table.rows??[]).map(row=>({
    fields:row.map((cell,i)=>{
      const header=table.head[i].content;
      const field:DeliveryTableField={
        label:inlinePlainText(header).trim()||'列 '+(i+1),
        value:inlinePlainText(cell.content).trim()
      };
      if(header.some(node=>node.type!=='text'))field.labelContent=header;
      if(cell.content.some(node=>node.type!=='text'))field.valueContent=cell.content;
      return field;
    })
  }));
}

function recordParagraph(record:DeliveryTableRecord):TextViewBlock{
  return {
    type:'paragraph',
    content:record.fields.flatMap((field,i):TextViewInline[]=>[
      ...(i?[{type:'break' as const}]:[]),
      {type:'strong',content:field.labelContent??[{type:'text',text:field.label}]},
      {type:'break'},
      ...(field.valueContent??[{type:'text',text:field.value} as const])
    ])
  };
}

function transformNestedTables(block:TextViewBlock):TextViewBlock[]{
  if(block.type==='table'){
    const records=transformTableToRecords(block);
    return records.length?records.map(recordParagraph):[block];
  }
  if(block.type==='blockquote'){
    return [{...block,children:block.children.flatMap(transformNestedTables)}];
  }
  if(block.type==='list'){
    return [{...block,items:block.items.map(item=>({...item,children:item.children.flatMap(transformNestedTables)}))}];
  }
  if(block.type==='details'){
    return [{...block,children:block.children.flatMap(transformNestedTables)}];
  }
  return [block];
}

export function structureDeliveryDocument(doc:TextViewDocument,narrow=true):StructuredDeliverySummary{
  // Keep references and their targets in the same TextView.
  if(doc.footnotes?.length){
    const document=narrow?{...doc,blocks:doc.blocks.flatMap(transformNestedTables)}:doc;
    return {lead:'',caveats:[],segments:[{kind:'markdown',document}]};
  }

  const blocks:TextViewBlock[]=[];
  const leadBlocks:TextViewBlock[]=[];
  const riskBlocks:TextViewBlock[]=[];
  let riskLevel=0;
  for(const [index,block] of doc.blocks.entries()){
    if(block.type==='rule' || (block.type==='heading' && block.level<=riskLevel))riskLevel=0;
    if(!riskLevel && block.type==='heading' && DELIVERY_CAVEAT_PATTERN.test(blockPlainText(block))){
      riskLevel=block.level;
    }
    const standaloneRisk=(block.type==='paragraph' || block.type==='blockquote') && DELIVERY_CAVEAT_PATTERN.test(blockPlainText(block));
    if(riskLevel || standaloneRisk || (block.type==='blockquote' && (block.alert==='warning' || block.alert==='caution'))){
      const next=doc.blocks[index+1];
      if(!riskLevel && blocks.at(-1)?.type==='heading' && (!next || next.type==='heading' || next.type==='rule')){
        riskBlocks.push(blocks.pop()!);
      }
      riskBlocks.push(block);
    }else if(block.type==='paragraph' && (index===0 || (index===1 && doc.blocks[0].type==='heading'))){
      leadBlocks.push(...blocks.splice(0),block);
    }else if(block.type==='list' && !block.ordered && block.items.every(item=>item.checked==null &&
      item.children.length===1 && item.children[0].type==='paragraph')){
      const risks:typeof block.items=[],rest:typeof block.items=[];
      for(const item of block.items){
        const target=DELIVERY_CAVEAT_PATTERN.test(blockPlainText(item.children[0]))?risks:rest;
        target.push(item);
      }
      if(risks.length)riskBlocks.push({...block,items:risks});
      if(rest.length)blocks.push({...block,items:rest});
    }else blocks.push(block);
  }

  const segments:DeliverySummarySegment[]=[];
  let pendingBlocks:TextViewBlock[]=[];
  const flushMarkdown=()=>{
    if(!pendingBlocks.length)return;
    segments.push({kind:'markdown',document:{blocks:pendingBlocks}});
    pendingBlocks=[];
  };

  for(const block of blocks){
    if(narrow && block.type==='table'){
      const records=transformTableToRecords(block);
      if(records.length){
        flushMarkdown();
        segments.push({kind:'records',records});
        continue;
      }
    }
    if(narrow && block.type!=='table')pendingBlocks.push(...transformNestedTables(block));
    else pendingBlocks.push(block);
  }
  flushMarkdown();

  const lead=leadBlocks.at(-1);
  return {
    lead:lead?blockPlainText(lead):'',
    caveats:riskBlocks.flatMap(block=>block.type==='list'
      ?block.items.map(item=>item.children.map(blockPlainText).join(' '))
      :block.type==='heading'?[]:[blockPlainText(block)]),
    leadDocument:lead?{blocks:leadBlocks}:undefined,
    caveatDocument:riskBlocks.length?{blocks:narrow?riskBlocks.flatMap(transformNestedTables):riskBlocks}:undefined,
    segments
  };
}

export function parseDeliverySummary(raw:string,narrow=true):StructuredDeliverySummary{
  if(!raw.trim())return {lead:'',caveats:[],segments:[]};
  const doc=TextView.parse(raw,{math:false,html:false});
  return structureDeliveryDocument(doc,narrow);
}

function TaskDeliverySummary(p:{repo:RepoStore;onPreview?:OpenPreviewFn;raw:()=>string;reading:DetailReadingState;compact:boolean;title:string;streaming:boolean}){
  const finalText=computed(()=>p.streaming?'':p.raw());
  const width=signal(p.reading.deliveryWidth??0);
  const narrow=computed(()=>width()>0?width()<28*typeScale.body.fontSize*textScale():p.compact);
  const structured=computed(()=>parseDeliverySummary(finalText(),narrow()));
  async function copyRaw(){
    const text=p.raw();
    if(!text)return;
    try{
      await Clipboard.writeText(text);
      pushToast('已复制'+p.title,'success');
    }catch(e){
      pushToast('复制失败：'+formatAccessError(e),'danger');
    }
  }
  return <View testID="task-delivery-summary" class={platform.desktop?'gap-1':'gap-2'} style={{minWidth:0}}
    onLayout={e=>{
      const next=e.bounds.size.width;
      if(next>0 && Math.abs(next-width())>0.5){
        p.reading.deliveryWidth=next;
        width.set(next);
      }
    }}>
    <View class="flex-row flex-wrap items-center justify-between gap-2">
      <Text role="header" accessibilityLevel={3} class={headingClass}>{p.title}</Text>
      <Action variant="ghost" size="sm" compact={!p.repo.mobile} touch={p.repo.mobile} leadingIcon="copy" label="复制原文"
        onPress={()=>void copyRaw()}/>
    </View>
    <View class={platform.desktop?'gap-2':'gap-3'} style={{minWidth:0}}>
      <If when={p.streaming}>
        <ReportBody body={p.raw()} streaming horizontalScrollbars styles={deliveryMarkdownStyles('body')} repo={p.repo} onPreview={p.onPreview}/>
      </If>
      <If when={structured().leadDocument}>{doc=>
        <View testID="task-delivery-lead" style={{minWidth:0}}>
          <ReportBody document={doc()} horizontalScrollbars styles={deliveryMarkdownStyles(structured().segments.length===0?'compact':'body')} repo={p.repo} onPreview={p.onPreview}/>
        </View>
      }</If>
      <If when={structured().caveatDocument}>{doc=>
        <View testID="task-delivery-caveats" class="gap-1 pl-3 border-l-[2px] border-warning/70" style={{minWidth:0}}>
          <If when={doc().blocks[0]?.type!=='heading'}>
            <View class="flex-row items-center gap-2">
              <StatusDot tone="warning"/>
              <Text role="header" accessibilityLevel={4} class={`${typeClass.label} font-semibold text-warning`}>未验证与注意事项</Text>
            </View>
          </If>
          <ReportBody document={doc()} horizontalScrollbars styles={deliveryMarkdownStyles('compact')} repo={p.repo} onPreview={p.onPreview}/>
        </View>
      }</If>
      <If when={structured().segments.length>0}>
        <View class={platform.desktop?'gap-2':'gap-3'} style={{minWidth:0}}>
          <Each of={structured().segments} key={(item,index)=>item.kind+':'+index}>{seg=>{
            const markdownDoc=()=>{const s=seg();return s.kind==='markdown'?s.document:null;};
            const tableRecords=()=>{const s=seg();return s.kind==='records'?s.records:null;};
            return <If when={markdownDoc()} else={
              <If when={tableRecords()}>{records=><View testID="task-delivery-records" style={{minWidth:0}}>
                <Each of={records()} key="index">{(record,idx)=><View
                  class={idx()>0
                    ? (platform.desktop?'border-t border-border/60 py-1 gap-1':'border-t border-border/60 py-2 gap-1')
                    : (platform.desktop?'pb-1 gap-1':'pb-2 gap-1')} style={{minWidth:0}}>
                  <ReportBody document={{blocks:[recordParagraph(record())]}} horizontalScrollbars styles={deliveryMarkdownStyles('compact')} repo={p.repo} onPreview={p.onPreview}/>
                </View>}</Each>
              </View>}</If>
            }>{doc=><ReportBody document={doc()} horizontalScrollbars styles={deliveryMarkdownStyles('body')} repo={p.repo} onPreview={p.onPreview}/>}</If>;
          }}</Each>
        </View>
      </If>
    </View>
  </View>;
}

export const parseTaskSpec=getTaskSpec;

export function selectedInspectorTask(repo:RepoStore):TaskRow|undefined{
  const item=repo.activeInspector();
  if(item?.kind!=='tasks' || !item.task)return undefined;
  return repo.sessionTasksById().get(item.task);
}

function taskEventsFor(repo:RepoStore,task:TaskRow):TimelineRow[]{
  return (repo.snapshot()?.timeline??[]).filter(e=>e.requirement===task.requirement && e.task===task.id
    && (!task.current_attempt || e.attempt===task.current_attempt) && e.event.kind!=='usage');
}

function taskFailure(task:TaskRow,events:()=>TimelineRow[]){
  if(task.error?.trim() || task.state!=='failed')return task.error;
  return events().findLast(row=>row.event.kind==='error' && !!row.event.error)?.event.error;
}

function taskDurationMs(rows:TimelineRow[],isLive:boolean,now:()=>number):number{
  if(!rows.length)return 0;
  let sum=0;
  for(const row of rows)sum+=row.event.duration??0;
  const start=rows[0].at,end=rows[rows.length-1].at;
  if(isLive)return start>0?Math.max(sum,now()-start):sum;
  return end>start?Math.max(sum,end-start):sum;
}

function taskFileSummary(task:TaskRow,rows:TimelineRow[],total:number):string{
  const changes=task.view!==undefined?task.view.fileChanges
    :rows.findLast(({event})=>event.kind==='files' || event.kind==='summary')?.event.fileChanges;
  if(changes?.current!=null){
    const current=changes.current?'本轮改动 '+changes.current+' 个文件':'本轮无改动';
    return changes.inherited?current+'，继承 '+changes.inherited+' 个文件':current;
  }
  if(changes?.inherited)return '启动时继承 '+changes.inherited+' 个文件';
  return total?'累计改动 '+total+' 个文件':'';
}

function taskChangedFiles(rows:TimelineRow[]):TaskChangedFile[]{
  const map=new Map<string,TaskChangedFile>();
  for(const row of rows){
    if(row.event.kind==='files' && row.event.replace)map.clear();
    for(const f of row.event.files??[]){
      if(f.path)map.set(f.path,{path:f.path,repoPath:normalizeRepoPath(f.path),kind:f.kind});
    }
  }
  return [...map.values()];
}

type BuildStatus={label:string;tone:SemanticTone};

function buildStepStatus(step:BuildStep,active:boolean):BuildStatus{
  if(step.phase==='merge_rejected')return {label:'未通过',tone:'warning'};
  if(step.phase==='integration_conflict')return {label:'待处理',tone:'danger'};
  if(step.phase==='manual_confirm')return {label:'待确认',tone:'warning'};
  if(step.phase==='delivered' || step.phase==='conflict_resolved')return {label:'',tone:'success'};
  // 旧版 buildView 只有错误是无耗时的 note。
  if(step.eventKind==='error' || (!step.eventKind && step.kind==='note' && step.duration==null && !step.status && step.exit==null)){
    return {label:'异常',tone:'danger'};
  }
  if(step.status==='cancelled')return {label:'已取消',tone:'muted'};
  if(step.status==='failed' || (step.exit!=null && step.exit!==0))return {label:'验证失败',tone:'danger'};
  if(step.status==='unverified')return {label:'未验证',tone:'warning'};
  if(step.status==='passed')return {label:'验证通过',tone:'success'};
  if(step.kind==='stage'){
    if(step.status==='skipped' || step.text.startsWith('已跳过'))return {label:'已跳过',tone:'warning'};
    if(step.text==='候选合成完成，尚未验证')return {label:'未验证',tone:'warning'};
    if(active && (!step.status || step.status==='running') && step.duration==null && step.text!=='候选合成完成'){
      return {label:'执行中',tone:'primary'};
    }
    return {label:'',tone:'muted'};
  }
  return {label:'验证记录',tone:'muted'};
}

function buildSummary(state:string|undefined,steps:BuildStep[]):BuildStatus{
  if(state==='integration_conflict')return {label:'整合冲突',tone:'danger'};
  if(state==='delivery_interrupted')return {label:'交付中断',tone:'danger'};
  if(state==='failed')return {label:'失败',tone:'danger'};
  if(state==='delivering')return {label:'正在写入目标分支',tone:'primary'};
  if(state==='building'){
    const stage=steps.findLast(step=>step.kind==='stage');
    return {label:stage?buildStepTitle(stage):'处理中',tone:'primary'};
  }
  if(state==='stopped')return {label:'已停止',tone:'muted'};
  if(state==='merged')return {label:'已合并',tone:'muted'};
  if(state==='applied')return {label:'已应用',tone:'muted'};
  const last=steps.at(-1);
  if(last){
    const result=buildStepStatus(last,false);
    if(result.tone==='danger' || result.tone==='warning' || last.eventKind==='verification')return result;
  }
  if(state==='artifact_ready')return {label:'已就绪',tone:'success'};
  return {label:steps.length+' 条',tone:'muted'};
}

function BuildStepRow(p:{step:()=>BuildStep;last:boolean;running:boolean;now:()=>number}){
  const step=p.step;
  const expanded=signal(false);
  const status=computed(()=>buildStepStatus(step(),p.running && p.last));
  const active=()=>status().tone==='primary';
  const timestamp=computed(()=>{
    const at=step().at;
    if(!at || at<0)return '';
    const time=formatMessageTime(at,undefined,localeSettings().timeZone);
    return time?time+':'+String(new Date(at).getSeconds()).padStart(2,'0'):'';
  });
  const duration=computed(()=>{
    const {duration,at}=step();
    if(duration!=null)return formatDuration(duration);
    return active() && at && at>0?formatDuration(p.now()-at,true):'';
  });
  const title=computed(()=>buildStepTitle(step()));
  const context=computed(()=>{
    const {targetBranch,paths,reason,next}=step();
    return [targetBranch && '目标分支 '+targetBranch,paths?.length && paths.length+' 个冲突文件',reason,next]
      .filter(value=>value && value!==title()).join('，');
  });
  const longText=computed(()=>title().length>48 || title().includes('\n'));
  const original=()=>title()!==step().text && !step().command;
  const detailLabel=()=>longText() || original() || step().paths?.length?'详情':step().command?'命令':'';
  const showLabel=()=>!!status().label && !title().includes(status().label);
  const titleClass=()=>{
    const tone=status().tone;
    if(tone==='primary' || tone==='danger')return 'font-semibold '+toneTextClass(tone);
    if(tone!=='muted' && !showLabel())return 'font-medium '+toneTextClass(tone);
    return step().kind==='stage'?'font-medium text-foreground':'text-foreground/85';
  };
  return <View class="flex-row gap-2" style={{minWidth:0}}>
    <View class="shrink-0 items-center pt-1 gap-1">
      <StatusDot tone={status().tone} pulse={active()}/>
      <If when={!p.last}><View class="flex-1 w-px bg-border"/></If>
    </View>
    <View class={'flex-1 '+(p.last?'':'pb-2')} style={{minWidth:0}}>
      <View class="flex-row flex-wrap items-start gap-x-2" style={{minWidth:0}}>
        <Text class={`${typeClass.caption} `+titleClass()}
          style={{flexGrow:1,flexShrink:1,flexBasis:112,minWidth:0,userSelect:'text',...(longText()?{numberOfLines:2,textOverflow:'ellipsis' as const}:{})}}>
          {longText()?title().trim().split('\n',1)[0]:title()}
        </Text>
        <If when={!!timestamp()}>
          <Text class={`shrink-0 ${typeClass.micro} text-muted-foreground`} style={tabular}>{timestamp()}</Text>
        </If>
      </View>
      <If when={!!context()}>
        <Text class={captionClass} style={{minWidth:0,userSelect:'text'}}>
          {context()}
        </Text>
      </If>
      <If when={showLabel() || !!duration() || step().exit!=null || !!detailLabel()}>
        <View class="flex-row flex-wrap items-center gap-x-2 gap-y-1" style={{minWidth:0}}>
          <If when={showLabel()}>
            <Text class={`${typeClass.micro} font-medium `+toneTextClass(status().tone)}>{status().label}</Text>
          </If>
          <If when={!!duration()}>
            <Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>{duration()}</Text>
          </If>
          <If when={step().exit!=null}>
            <Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>{'退出码 '+step().exit}</Text>
          </If>
          <If when={!!detailLabel()}>
            <Button expanded={expanded()} selected={expanded()}
              accessibilityLabel={(expanded()?'收起':'查看')+detailLabel()+' '+title().slice(0,48)}
              class={'flex-row items-center gap-1 rounded-md px-1 hover:bg-muted/60 active:bg-accent/65 '+focusRingClass}
              style={{minHeight:24,...pressTransition()}}
              onPress={()=>{hapticImpact('light');expanded.set(!expanded());}}>
              <Text class={`${typeClass.caption} text-lead-ink`}>{expanded()?'收起':detailLabel()}</Text>
              <Glyph name={expanded()?'chevronDown':'chevronRight'} size={12} tone="muted"/>
            </Button>
          </If>
        </View>
      </If>
      <Collapsible open={expanded()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
        <View class="rounded-md bg-card/80 border border-border/60 px-2 py-1 gap-1" style={{minWidth:0}}>
          <If when={longText() || original()}>
            <Text class={`${typeClass.caption} text-foreground`} style={{minWidth:0,userSelect:'text'}}>{step().text}</Text>
          </If>
          <If when={!!step().paths?.length}>
            <Text class={captionClass} style={{...codeFont,minWidth:0,userSelect:'text'}}>{step().paths?.join('\n')}</Text>
          </If>
          <If when={step().command}>{command=>
            <Text class={`${typeClass.caption} text-foreground`} style={{...codeFont,minWidth:0,userSelect:'text'}}>{command()}</Text>
          }</If>
        </View>
      }/>
    </View>
  </View>;
}

function StageTimelineRow(p:{text:string;tone:SemanticTone}){
  return <View class="flex-row items-start gap-2" style={{minWidth:0}}>
    <View class="shrink-0 mt-1">
      <StatusDot tone={p.tone}/>
    </View>
    <Text class={`flex-1 ${typeClass.caption} text-foreground`}
      style={{minWidth:0,userSelect:'text'}}>{p.text}</Text>
  </View>;
}

function DirectRollbackConflictAlert(p:{
  repo:RepoStore;taskId:string;conflicts:readonly string[];compact:boolean;mobileSurface?:boolean;radius?:number;
  testID:string;list?:boolean;class:string;heading:string;cancelLabel:string;
}){
  const r=p.repo;
  const canForce=()=>!p.list && !r.readOnly() && !!p.conflicts.length
    && canRollbackDirectTask(r.sessionTasksById().get(p.taskId),r.selectedRequirement());
  const mobile=()=>!!p.mobileSurface || !platform.desktop;
  return <View testID={p.testID} accessibilityLiveRegion="polite" class={`${p.class} px-3 py-2 gap-1`+(mobile()?'':' bg-destructive/10')}
    style={mobile()
      ? {...mobileMinimalCardSurface({level:'inset',tone:'danger',radius:p.radius??16}),minWidth:0}
      : {borderWidth:1,borderColor:color.tintDangerBorder,minWidth:0}}>
    <Text class={`${typeClass.caption} font-semibold text-destructive`}>{p.heading}</Text>
    <If when={p.conflicts.length>0}>
      <Text class={`${typeClass.caption} text-foreground`} style={{...codeFont,userSelect:'text'}}>{p.conflicts.join('\n')}</Text>
    </If>
    <If when={canForce()}>
      <Text class={captionClass}>强制回滚会覆盖以上文件的二次修改，无法撤销。</Text>
    </If>
    <View class="flex-row flex-wrap items-center gap-2 pt-1">
      <If when={canForce()}>
        <View testID="task-detail-force-rollback-direct">
          <Action variant="danger" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="强制回滚"
            disabled={r.directBusy()}
            busy={r.actionBusy('rollback-direct-task',r.activeRepo(),r.requirement(),p.taskId)}
            busyLabel="回滚中"
            onPress={()=>{hapticImpact('medium');void r.rollbackDirectTask(p.taskId,{force:true});}}/>
        </View>
      </If>
      <Action variant="subtle" size="sm" compact={!r.mobile} touch={r.mobile} label={p.cancelLabel}
        disabled={r.actionBusy('rollback-direct-task',r.activeRepo(),r.requirement(),p.taskId)}
        onPress={()=>r.clearDirectRollbackConflict(p.taskId)}/>
    </View>
  </View>;
}

function DirectPromoteErrorAlert(p:{
  repo:RepoStore;title:string;conflicts:readonly string[];compact:boolean;mobileSurface?:boolean;radius?:number;
  testID:string;class:string;dismissLabel:string;
}){
  const error=computed(()=>p.repo.directPromoteError());
  const expanded=linkedSignal(()=>{error();return false;});
  const mobile=()=>!!p.mobileSurface || !platform.desktop;
  return <View testID={p.testID} accessibilityLiveRegion="polite" class={`${p.class} px-3 py-2 gap-1`+(mobile()?'':' bg-destructive/10')}
    style={mobile()
      ? {...mobileMinimalCardSurface({level:'inset',tone:'danger',radius:p.radius??16}),minWidth:0}
      : {borderWidth:1,borderColor:color.tintDangerBorder,minWidth:0}}>
    <Text class={`${typeClass.caption} font-semibold text-destructive`}>{p.title}</Text>
    <If when={p.conflicts.length>0}>
      <Text class={`${typeClass.caption} text-foreground`} style={{...codeFont,userSelect:'text'}}>
        {p.conflicts.join('\n')}
      </Text>
    </If>
    <Text class={captionClass}>
      {p.conflicts.length?'请核对冲突文件与会话基线的差异，修正任务改动后再转入候选。':'请查看错误原文，刷新会话并核对候选状态后再重试。'}
    </Text>
    <If when={error()?.detail}>{detail=>
      <Collapsible open={expanded()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
        <Text class={captionClass} style={{...codeFont,userSelect:'text'}}>{detail()}</Text>
      }>
        <Action variant="ghost" size="sm" touch={p.repo.mobile} expanded={expanded()}
          label={expanded()?'收起错误原文':'查看错误原文'} onPress={()=>expanded.set(!expanded())}/>
      </Collapsible>
    }</If>
    <View class="flex-row items-center pt-1">
      <Action variant="subtle" size="sm" compact={!p.repo.mobile} touch={p.repo.mobile} label={p.dismissLabel}
        onPress={()=>p.repo.clearDirectPromoteError()}/>
    </View>
  </View>;
}

function TaskListRow(p:{
  repo:RepoStore;task:()=>TaskRow;now:()=>number;compact:boolean;narrowRow:()=>boolean;mobileGlass?:boolean;mixedWorkspace:()=>boolean;muted?:boolean;
  onOpenDetail?:(id:string,keyboard:boolean,initialTab?:DetailTab)=>void;
  onDetailRef?:(id:string,node:ViewRef)=>void;
}){
  const r=p.repo,t=p.task;
  const spec=computed(()=>getTaskSpec(t()));
  const view=()=>t().view;
  const directSafety=()=>view()?.directSafety??null;
  const events=computed(()=>view()!==undefined ? [] as TimelineRow[] : taskEventsFor(r,t()));
  const active=()=>isTaskActive(t().state);
  const stage=computed(()=>taskStage(t()));
  const failure=computed(()=>{
    const error=taskFailure(t(),events)?.trim();
    return error===stage()?'':error;
  });
  const sleepSummary=computed(()=>{
    const reason=formatTaskSleepSummary(t());
    return reason===stage() || reason===failure()?'':reason;
  });
  const result=computed(()=>{
    const text=taskSummary(t(),events).trim();
    if(!text || text===failure() || text===sleepSummary() || text===stage())return '';
    if(!isTaskComplete(t().state))return text;
    const firstLine=text.split(/\r?\n/).find(line=>line.trim() && line.trim()!=='执行摘要' && !/^\s*#{1,6}\s/.test(line));
    return extractLeadSentence(firstLine || '');
  });
  const liveProgress=computed(()=>{
    if(!active() || failure() || sleepSummary() || result())return '';
    const v=view();
    if(v!==undefined){
      const cur=v.activity?.findLast(row=>row.kind==='commentary' || row.kind==='partial_answer')?.label?.trim();
      const text=cur || v.latestReasoning?.replace(/\s+/g,' ').trim() || '';
      return text && text!==stage()?text:'';
    }
    const cur=events().findLast(e=>(e.event.kind==='commentary' || e.event.kind==='partial_answer' || e.event.kind==='reasoning') && !!e.event.text)?.event.text?.replace(/\s+/g,' ').trim()||'';
    return cur && cur!==stage()?cur:'';
  });
  const secondarySummary=computed(()=>result() || liveProgress());
  const unreadMentions=()=>view()?.unreadMentions??0;
  const canAct=()=>!p.muted && !!t().enabled && !r.readOnly();
  const canWake=computed(()=>canAct() && canWakeSleepingTask(t(),r.selectedRequirement()));
  const isRetry=computed(()=>canAct() && ['failed','stopped'].includes(t().state));
  const isRecover=computed(()=>canAct() && t().state==='resume_failed');
  const failed=()=>['failed','inspect','resume_failed'].includes(t().state);
  const showErrorLogsLink=()=>!p.muted && !!t().enabled && failed();
  const isSleepingRow=()=>!p.muted && !!t().enabled && isTaskSleeping(t().state);
  const showRecoveryRow=()=>isRetry() || isRecover() || canWake() || showErrorLogsLink() || isSleepingRow();
  const rollbackConflict=computed(()=>r.directRollbackConflict(t().id));
  const directBusy=computed(()=>{
    if(!directSafety())return '';
    if(r.actionBusy('promote-direct',r.activeRepo(),r.requirement(),t().id))return '正在转入候选';
    if(r.actionBusy('rollback-direct-task',r.activeRepo(),r.requirement(),t().id))return '正在回滚直改';
    return '';
  });
  const directPending=computed(()=>
    taskWorkspace(spec().workspace)==='direct'
    && !!directSafety()
    && !directSafety()!.rolledBack
    && !directSafety()!.promoted
    && directSafety()!.changedCount>0
    && isTaskComplete(t().state)
  );
  const isLive=()=>t().state==='running';
  const duration=computed(()=>{
    const v=view();
    if(v!==undefined){
      if(isLive())return v.startedAt>0?Math.max(v.durationSum,p.now()-v.startedAt):v.durationSum;
      return v.endedAt>v.startedAt?Math.max(v.durationSum,v.endedAt-v.startedAt):v.durationSum;
    }
    return taskDurationMs(events(),isLive(),p.now);
  });
  const fileSummary=computed(()=>taskFileSummary(t(),events(),view()?.changedFiles.length??taskChangedFiles(events()).length));
  const canvasFileSummary=computed(()=>{
    if(taskWorkspace(spec().workspace)!=='canvas' || fileSummary())return '';
    const count=spec().paths.filter(Boolean).length;
    return count>0?count+' 个画布文件':'';
  });
  const selected=()=>!p.muted && r.draftTask()?.id===t().id;
  const hasMeta=()=>shouldShowWorkspaceBadge(spec().workspace,p.mixedWorkspace()) || selected()
    || directSafety()?.rolledBack || directSafety()?.promoted || directPending()
    || duration()>0 || isLive() || !!fileSummary() || !!canvasFileSummary() || unreadMentions()>0 || !!directBusy();
  const mobileRow=()=>!!p.mobileGlass || !platform.desktop;

  const followUpTask=()=>{
    if(!canAct())return;
    batch(()=>{
      if(!selected()){
        hapticImpact('light');
        r.selectDraftTask(t());
      }
      if(p.compact)r.closeInspector();
    });
    if(!r.mobile)r.focusComposer();
  };

  const detailRef=(node:ViewRef)=>p.onDetailRef?.(t().id,node);
  const openDetail=(e:PressEvent)=>{
    if(p.onOpenDetail)p.onOpenDetail(t().id,e.clickCount===0);
    else r.openInspector({kind:'tasks',task:t().id},{push:true});
  };
  const openDetailToLogs=()=>{
    hapticSelection();
    if(p.onOpenDetail)p.onOpenDetail(t().id,false,'logs');
    else{
      const item:RepoInspectorItem={kind:'tasks',task:t().id};
      pendingDetailTabByEntry.set(item,'logs');
      r.openInspector(item,{push:true});
    }
  };
  const targetTask=()=>{
    if(!selected())followUpTask();
  };
  const titleClass=()=>selected()?'text-action-soft-foreground':p.muted?'text-muted-foreground':'text-foreground';
  const titleWeight=():400|500|600=>p.muted?400:600;
  return <View class="gap-1" style={{minWidth:0}}>
    <View role="button" focusable testID={'inspector-task-'+t().id}
      ref={detailRef}
      accessibilityLabel={'查看任务 '+spec().title}
      accessibilityHint={[stage(),failure(),sleepSummary(),secondarySummary(),fileSummary()].filter(Boolean).join('，')}
      onPress={openDetail} onLongPress={targetTask}
      class={(mobileRow()?'rounded-[14px]':'rounded-lg')+` ${layoutSpace.rowPad} gap-1 hover:bg-muted/55 active:bg-accent/65 `+focusRingClass}
      style={{minWidth:0,minHeight:platform.desktop?44:undefined,...pressTransition()}}>
      <If when={p.narrowRow()} else={
        <View class="flex-row items-start justify-between gap-2" style={{minWidth:0}}>
          <Text class={titleClass()}
            style={{...typeScale.label,fontWeight:titleWeight(),flex:1,minWidth:0}}>
            {spec().title}
          </Text>
          <View class="shrink-0 flex-row items-center gap-1">
            <TaskStatusHint task={t()} title={spec().title} muted={p.muted}/>
            <Glyph name="chevronRight" size={12} tone="muted" animate={false}/>
          </View>
        </View>
      }>
        <View class="gap-1" style={{minWidth:0}}>
          <Text class={titleClass()}
            style={{...typeScale.label,fontWeight:titleWeight(),minWidth:0}}>
            {spec().title}
          </Text>
          <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
            <TaskStatusHint task={t()} title={spec().title} muted={p.muted}/>
            <Glyph name="chevronRight" size={12} tone="muted" animate={false}/>
          </View>
        </View>
      </If>

      <If when={failure()} else={
        <If when={sleepSummary()} else={
          <If when={secondarySummary()}>{text=>
            <Text class={captionClass} style={{numberOfLines:2,textOverflow:'ellipsis'}}>{text()}</Text>
          }</If>
        }>{reason=>
          <Text testID={'inspector-task-sleep-'+t().id} class={`${typeClass.caption} text-foreground`}
            style={{numberOfLines:2,textOverflow:'ellipsis'}}>{reason()}</Text>
        }</If>
      }>{error=>
        <Text class={`${typeClass.caption} text-destructive`}
          style={{numberOfLines:2,textOverflow:'ellipsis'}}>{error()}</Text>
      }</If>

      <If when={hasMeta()}>
        <View class="flex-row flex-wrap items-center gap-x-2 gap-y-1" style={{minWidth:0}}>
          <TaskWorkspaceBadge workspace={spec().workspace} mixed={p.mixedWorkspace()} testID={'inspector-task-workspace-'+t().id}/>
          <If when={selected()}>
            <View testID={'inspector-task-targeted-'+t().id}
              class="px-2 rounded bg-lead-avatar items-center justify-center" style={{minHeight:20}}>
              <Text class={`${typeClass.micro} font-medium text-lead-ink`}>追问中</Text>
            </View>
          </If>
          <If when={directSafety()?.rolledBack}>
            <Text testID={'inspector-task-direct-rolledback-'+t().id} class={captionClass}>已回滚</Text>
          </If>
          <If when={!directSafety()?.rolledBack && directSafety()?.promoted}>
            <Text testID={'inspector-task-direct-promoted-'+t().id} class={captionClass}>已转入候选</Text>
          </If>
          <If when={directPending()}>
            <Text testID={'inspector-task-direct-pending-'+t().id} class={`${typeClass.caption} text-warning`}>待处理直改</Text>
          </If>
          <If when={duration()>0 || isLive()}>
            <Text class={captionClass} style={tabular}>{formatDuration(duration(),isLive())}</Text>
          </If>
          <If when={!!fileSummary()}>
            <Text class={captionClass} style={tabular}>{fileSummary()}</Text>
          </If>
          <If when={!!canvasFileSummary()}>
            <Text class={captionClass} style={tabular}>{canvasFileSummary()}</Text>
          </If>
          <If when={unreadMentions()>0}>
            <Text testID={'inspector-task-unread-'+t().id} class={`${typeClass.caption} font-semibold text-primary`} style={tabular}>
              {'@提及 '+unreadMentions()}
            </Text>
          </If>
          <If when={directBusy()}>{label=>
            <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-primary`}>{label()}</Text>
          }</If>
        </View>
      </If>
    </View>

    <If when={showRecoveryRow()}>
      <View class="flex-row flex-wrap items-center gap-2 px-3 pb-1" style={{minWidth:0}}>
        <If when={isRetry()}>
          <CoordinatorAction repo={r} action="retry" task={t()} variant="tonal"
            size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="重试"/>
        </If>
        <If when={isRecover()}>
          <CoordinatorAction repo={r} action="retry" task={t()} variant="tonal"
            size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="恢复任务"/>
          <CoordinatorAction repo={r} action="new-task-session" task={t()} variant="secondary"
            size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label={taskRedoLabel(t())}/>
        </If>
        <If when={canWake()}>
          <Action testID={'inspector-wake-task-'+t().id} variant="tonal"
            size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="唤醒"
            disabled={!r.canRunTaskAction('wake-task',t())}
            busy={r.actionBusy('wake-task',r.activeRepo(),r.requirement(),t().id)} busyLabel="唤醒中"
            onPress={()=>{hapticImpact('light');void r.wakeTask(t().id);}}/>
        </If>
        <If when={showErrorLogsLink()}>
          <Action variant="ghost" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile}
            label="查看异常日志" onPress={openDetailToLogs}/>
        </If>
        <If when={isSleepingRow()}>
          <Action variant="ghost" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile}
            label="查看公告板"
            onPress={()=>r.openInspector(t().view?.sleep?.sincePostId?{kind:'board',postId:t().view!.sleep!.sincePostId}:{kind:'board'},{push:true})}/>
        </If>
      </View>
    </If>

    <If when={rollbackConflict()}>{conflict=>
      <View class="px-3 pb-1" style={{minWidth:0}}>
        <DirectRollbackConflictAlert repo={r} taskId={t().id}
          conflicts={conflict().conflicts} compact={p.compact} mobileSurface={p.mobileGlass}
          testID={'inspector-direct-conflict-'+t().id} list class="rounded-[10px]"
          heading={'已取消回滚，'+conflict().conflicts.length+' 个文件在直改后被再次修改'}
          cancelLabel="关闭提示"/>
      </View>
    }</If>
  </View>;
}

function mobileGlassScrollStyle(p:{mobileGlass?:boolean;topInset?:()=>number;bottomInset?:()=>number}){
  return p.mobileGlass?{paddingTop:(p.topInset?.()??0)+space.sm,paddingBottom:(p.bottomInset?.()??0)+space.lg}:undefined;
}

function TaskDetailActionFeedback(p:{repo:RepoStore;task:()=>TaskRow}){
  const r=p.repo;
  const issue=()=>r.taskAccessIssue(p.task());
  const directRedo=()=>!issue() && p.task().state==='resume_failed' && getTaskSpec(p.task()).workspace==='direct';
  const message=()=>r.taskActionError()?.message.trim()??'';
  const expanded=linkedSignal(()=>{void r.taskActionError();return false;});
  const refreshing=linkedSignal(()=>{void r.taskActionError();return false;});
  const refresh=async()=>{
    const error=r.taskActionError();
    if(!error || refreshing() || r.disconnected())return;
    refreshing.set(true);
    try{
      await r.refresh(r.activeRepo());
    }finally{
      if(error===r.taskActionError())refreshing.set(false);
    }
  };
  const summary=computed(()=>message().split(/\r?\n/,1)[0].slice(0,120));
  const actionLabel=()=>({
    'wake-task':'唤醒','stop-task':'停止',retry:p.task().state==='resume_failed'?'恢复':'重试','new-task-session':'重做'
  });
  return <>
    <If when={issue()}>{reason=>
      <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-muted-foreground`}>{reason()}</Text>
    }</If>
    <If when={directRedo()}>
      <Text class={`${typeClass.caption} text-warning`}>重做仍会直接修改当前工作区。之后回滚只能恢复到本次重做前的文件状态。</Text>
    </If>
    <If when={r.taskActionError()}>{error=><View class="gap-1">
      <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`} style={{userSelect:'text'}}>
        {actionLabel()[error().action]+'任务失败。'+(expanded()?message():summary())}
      </Text>
      <Text class={`${typeClass.caption} text-muted-foreground`}>请核对任务状态后重试。</Text>
      <View class="flex-row flex-wrap items-center gap-2">
        <Action variant="secondary" size={r.mobile?'md':'sm'} centered touch={r.mobile} label="刷新任务状态"
          disabled={r.disconnected()} busy={refreshing()} busyLabel="正在刷新" onPress={()=>void refresh()}/>
        <If when={summary()!==message()}>
          <Action variant="subtle" size="sm" centered touch={r.mobile} expanded={expanded()}
            label={expanded()?'收起错误原文':'查看错误原文'} onPress={()=>expanded.set(!expanded())}/>
        </If>
      </View>
    </View>}</If>
  </>;
}

function TaskDetailView(p:{repo:RepoStore;task:()=>TaskRow;docked:boolean;now:()=>number;mixedWorkspace:()=>boolean;mobileGlass?:boolean;topInset?:()=>number;bottomInset?:()=>number;onOpenPreview?:OpenPreviewFn}){
  const r=p.repo,t=p.task,compact=()=>!p.docked;
  const taskId=computed(()=>t().id);
  const detailScope=computed(()=>JSON.stringify([r.activeRepo(),r.requirement(),taskId(),t().current_attempt]));
  const operationReading=linkedSignal<OperationReadingState>(()=>{
    const scope=detailScope(),entry=r.activeInspector();
    const saved=entry && operationReadingByEntry.get(entry);
    return saved?.scope===scope?saved:{
      scope,filter:null,showAll:false,groups:new Map<string,boolean>(),details:new Set<string>(),outputs:new Set<string>()
    };
  });
  function operationWindowEnd(){
    const last=operationWindow().entries.at(-1);
    return last?.kind==='group'?last.items.at(-1)?.key:last?.item.key;
  }
  function saveOperationReading(patch:Partial<OperationReadingState>){
    const entry=r.activeInspector();
    if(entry?.kind!=='tasks' || entry.task!==taskId())return;
    const next={...operationReading(),...patch};
    // Keep the same boundary as new operations arrive above the row being read.
    if(!next.windowEnd && (patch.groups || patch.details || patch.outputs || patch.showAll) && cmdFilter()==='all'){
      next.windowEnd=operationWindowEnd();
    }
    operationReadingByEntry.set(entry,next);
    operationReading.set(next);
  }
  const expandedDetails=computed(()=>operationReading().details);
  const expandedOutputs=computed(()=>operationReading().outputs);
  const reading=computed<DetailReadingState>(()=>{
    const scope=detailScope(),entry=r.activeInspector();
    const saved=entry && detailReadingByEntry.get(entry);
    if(saved?.scope===scope)return saved;
    const initialTab=entry?pendingDetailTabByEntry.get(entry):undefined;
    if(entry && initialTab)pendingDetailTabByEntry.delete(entry);
    const state:DetailReadingState={
      scope,
      tab:initialTab??'overview',
      offset:0,
      tabOffsets:{overview:0,logs:0},
      expanded:new Set<DetailSection>()
    };
    if(entry?.kind==='tasks' && entry.task===taskId())detailReadingByEntry.set(entry,state);
    return state;
  });
  const detailTab=linkedSignal<DetailTab>(()=>reading().tab);
  let detailScroll:ScrollRef|undefined;
  const detailOpacity=createAnimatedValue(1);
  const detailShift=createAnimatedValue(0);
  let lastDetailReq=untracked(()=>r.requirement());
  let lastDetailTask:string|undefined;
  let detailDirty=false;
  let detailDisposed=false;
  cleanup(()=>{detailDisposed=true;});
  effect(()=>{
    const reqId=r.requirement();
    const id=taskId();
    const switchedSession=reqId!==lastDetailReq;
    const sameTask=id===lastDetailTask;
    lastDetailReq=reqId;
    lastDetailTask=id;
    if(reduceMotion() || switchedSession || sameTask || untracked(reading).offset>0){
      if(detailDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || detailDisposed)return;
          detailDirty=false;
          detailOpacity.set(1);detailShift.set(0);
        });
        return ()=>{active=false;};
      }
      return;
    }
    let active=true;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || detailDisposed)return;
      detailDirty=true;
      detailOpacity.set(0);detailShift.set(14);
      anim=Animated.parallel([
        Animated.timing(detailOpacity,{toValue:1,duration:motion.fast,easing:'easeOut'}),
        Animated.spring(detailShift,{toValue:0,...spring.snappy})
      ]);
      void anim.start();
    });
    return ()=>{active=false;anim?.stop();};
  });

  function selectDetailTab(next:DetailTab){
    if(detailTab()===next)return;
    const state=reading();
    state.tab=next;
    state.operations=undefined;
    const nextOffset=state.tabOffsets[next]??0;
    state.offset=nextOffset;
    detailTab.set(next);
    hapticSelection();
    queueMicrotask(()=>{
      if(!detailDisposed && reading()===state){
        detailScroll?.scrollTo({y:nextOffset,animated:false});
      }
    });
  }

  const spec=computed(()=>getTaskSpec(t()));
  const view=()=>t().view;
  const events=computed(()=>view()!==undefined ? [] as TimelineRow[] : taskEventsFor(r,t()));
  const active=()=>isTaskActive(t().state);
  const runningOrWaiting=()=>t().state==='running' || t().state==='waiting';
  const sleeping=()=>isTaskSleeping(t().state);
  const sleepInfo=computed(()=>sleeping()?(view()?.sleep??null):null);
  const waitingOnUser=computed(()=>(sleepInfo()?.waitFor??[]).some(key=>key.toLowerCase()==='user'));
  const unreadMentions=()=>view()?.unreadMentions??0;
  const canWake=computed(()=>!r.readOnly() && canWakeSleepingTask(t(),r.selectedRequirement()));
  const isRetry=()=>['failed','stopped'].includes(t().state);
  const isRecover=()=>t().state==='resume_failed';
  const isLive=()=>t().state==='running';
  const duration=computed(()=>{
    const v=view();
    if(v!==undefined){
      if(isLive())return v.startedAt>0?Math.max(v.durationSum,p.now()-v.startedAt):v.durationSum;
      return v.endedAt>v.startedAt?Math.max(v.durationSum,v.endedAt-v.startedAt):v.durationSum;
    }
    return taskDurationMs(events(),isLive(),p.now);
  });
  const stages=computed(()=>{
    const v=view();
    if(v!==undefined)return v.stages;
    const out:string[]=[];
    for(const row of events()){
      if(row.event.kind==='stage' && row.event.text){
        if(out[out.length-1]!==row.event.text)out.push(row.event.text);
      }
    }
    return out;
  });
  const failure=computed(()=>taskFailure(t(),events) || (t().state==='failed'?'任务执行失败，未返回具体原因。':undefined));
  const goal=computed(()=>spec().delivery?.trim()??'');
  const failureSummary=computed(()=>{
    const first=failure()?.trim().split(/\r?\n/,1)[0]??'';
    return first.length>120?first.slice(0,120)+'...':first;
  });
  const lastStage=computed(()=>stages().at(-1)?.trim());
  const showLastStage=()=>!!failure() && !!lastStage() && lastStage()!==taskStage(t());
  const latestReasoning=computed(()=>{
    const v=view();
    if(v!==undefined)return v.latestReasoning;
    return events().findLast(e=>e.event.kind==='reasoning' && !!e.event.text)?.event.text?.replace(/\s+/g,' ').trim()||'';
  });
  const activity=computed(()=>{
    const v=view();
    const items=new Map<string,TaskActivity>();
    for(const {id,event} of events()){
      if(event.text && activityTitle(event.kind)){
        items.set(event.op||String(id),{kind:event.kind,label:event.text});
      }
    }
    return v?.activity??Array.from(items.values());
  });
  const finalAnswer=computed(()=>activity().findLast(row=>row.kind==='final_answer'));
  const summary=computed(()=>taskSummary(t(),events) || finalAnswer()?.label || '');
  const currentActivity=computed(()=>active() && !summary()
    ?activity().findLast(row=>row.kind==='commentary' || row.kind==='partial_answer')
    :undefined);
  const currentProgress=computed(()=>active() && !summary()?currentActivity()?.label || latestReasoning():'');
  const history=computed(()=>activity().filter(row=>row!==currentActivity() && row!==finalAnswer()
    && !(row.kind==='final_answer' && row.label===summary())));
  const warningCount=computed(()=>history().filter(row=>row.kind==='warning').length);
  const nonWarningActivityCount=computed(()=>history().length-warningCount());
  const changedFiles=computed(()=>{
    const v=view();
    if(v!==undefined)return v.changedFiles;
    return taskChangedFiles(events());
  });
  const fileSummary=computed(()=>taskFileSummary(t(),events(),changedFiles().length));
  const contextUsage=computed<TaskContextUsage|undefined>(()=>{
    const v=view();
    if(v!==undefined)return v.contextUsage && v.contextUsage.size>0 ? v.contextUsage : undefined;
    const row=events().findLast(e=>e.event.kind==='context_usage' && typeof e.event.used==='number' && typeof e.event.size==='number' && e.event.size>0);
    return row ? {used:row.event.used!,size:row.event.size!} : undefined;
  });
  const commands=computed(()=>{
    const v=view();
    if(v!==undefined)return v.commands;
    // Match view.commands: updates replace the original slot in launch order.
    const out:TaskCommand[]=[];
    const byOp=new Map<string,number>();
    for(const row of events()){
      const ev=row.event;
      if(!isAgentOperation(ev.kind) && !ev.command && ev.exit==null)continue;
      const raw=ev.command||ev.text||'';
      const prevIdx=ev.op ? byOp.get(ev.op) : undefined;
      const item:TaskCommand={
        key:ev.op||String(row.id),
        label:stripShellWrapper(raw),
        raw,
        running:ev.outcome==null && ev.exit==null,
        failed:ev.outcome!=null ? ev.outcome==='failed' : ev.exit!=null && ev.exit!==0,
        outcome:ev.outcome,
        rawStatus:ev.rawStatus,
        rawExitCode:ev.rawExitCode,
        duration:ev.duration??undefined,
        error:ev.error?.trim()||undefined,
        output:typeof ev.output==='string' ? ev.output.trim()||undefined : undefined,
        autoReview:ev.autoReview??(prevIdx!==undefined ? out[prevIdx].autoReview : undefined)
      };
      if(prevIdx!==undefined)out[prevIdx]=item;
      else{if(ev.op)byOp.set(ev.op,out.length);out.push(item);}
    }
    return out;
  });
  function toggleOperation(field:'details'|'outputs',key:string,groupKey?:string){
    const next=new Set(operationReading()[field]);
    if(!next.delete(key))next.add(key);
    const groups=operationReading().groups;
    saveOperationReading({
      [field]:next,
      groups:groupKey && !groups.has(groupKey)?new Map(groups).set(groupKey,true):groups
    });
  }
  function groupOpen(group:OperationGroupEntry){
    const currentReading=operationReading();
    // An expanded file or tool can become part of a group on the next snapshot.
    return currentReading.groups.get(group.key)??group.items.some(item=>currentReading.details.has(item.key) || currentReading.outputs.has(item.key));
  }
  function toggleGroup(group:OperationGroupEntry){
    saveOperationReading({groups:new Map(operationReading().groups).set(group.key,!groupOpen(group))});
  }
  const operationSummary=computed(()=>summarizeTaskOperations(commands()));
  const hasOperations=computed(()=>operationSummary().totalCount>0);
  const logsBadgeTone=computed<SemanticTone>(()=>{
    const sum=operationSummary();
    if(sum.issueCount>0)return 'danger';
    if(sum.runningCount>0)return 'primary';
    return 'muted';
  });
  function LogsCountBadge(){
    return <View class="px-1 rounded-full items-center justify-center"
      style={{minWidth:20,minHeight:20,...discussionBadgeSurface(logsBadgeTone())}}>
      <Text class={`${typeClass.micro} font-semibold ${toneTextClass(logsBadgeTone())}`} style={tabular}>
        {String(operationSummary().totalCount)}
      </Text>
    </View>;
  }
  const cmdFilter=computed<OperationFilterMode>(()=>{
    const sum=operationSummary();
    return sum.hasFilterToggle ? operationReading().filter??sum.defaultFilter : 'all';
  });
  function selectCmdFilter(mode:OperationFilterMode){
    if(!operationSummary().hasFilterToggle || mode===cmdFilter())return;
    saveOperationReading({filter:mode});
    hapticSelection();
  }
  const operationWindow=computed(()=>{
    const sum=operationSummary();
    if(cmdFilter()==='attention')return sliceOperationEntries(sum.attentionEntries,true);
    const end=operationReading().windowEnd;
    const index=end===undefined?-1:sum.allEntries.findIndex(entry=>entry.kind==='group'
      ? entry.items.some(item=>item.key===end)
      : entry.item.key===end);
    return sliceOperationEntries(sum.allEntries,false,Math.max(DEFAULT_OPERATION_WINDOW,index+1));
  });
  const opsVisible=()=>detailTab()==='logs' && operationSummary().totalCount>0;
  function rememberOffset(state:DetailReadingState,y:number){
    const clamped=Math.max(0,y);
    state.offset=clamped;
    state.tabOffsets[detailTab()]=clamped;
    if(!state.operations || state.offset+(p.topInset?.()??0)<=state.operations.y || state!==reading())return;
    if(!operationReading().windowEnd && cmdFilter()==='all' && opsVisible()){
      saveOperationReading({windowEnd:operationWindowEnd()});
    }
  }
  function trackOperations(state:DetailReadingState,y:number,height:number){
    if(state!==reading())return;
    const previous=state.operations;
    const count=operationSummary().totalCount,filter=cmdFilter();
    state.operations=opsVisible()?{y,height,count,filter}:undefined;
    if(!previous || !opsVisible() || previous.filter!==filter)return;
    if(state.offset+(p.topInset?.()??0)<=previous.y)return;
    // Operations are newest first. Keep the visible history in place when items arrive above it.
    const growth=count>previous.count?Math.max(0,height-previous.height):0;
    const delta=y-previous.y+growth;
    if(Math.abs(delta)<=0.5)return;
    state.offset=Math.max(0,state.offset+delta);
    state.tabOffsets.logs=state.offset;
    detailScroll?.scrollTo({y:state.offset,animated:false});
  }
  const showMoreLabel=()=>{
    const {hiddenCount,hiddenAttentionCount}=operationWindow();
    return (operationReading().showAll?'收起其余 ':'展开其余 ')+hiddenCount+' 项操作记录'+(hiddenAttentionCount>0?'（含 '+hiddenAttentionCount+' 项需关注）':'');
  };
  function operationRow(entry:()=>OperationDisplayEntry){
    const singleItem=()=>{const e=entry();return e.kind==='item'?e.item:null;};
    const groupEntry=()=>{const e=entry();return e.kind==='group'?e:null;};
    return <If when={singleItem()} else={
      <If when={groupEntry()}>{group=><OperationGroupRow group={group} isLive={isLive} compact={compact()}
        open={()=>groupOpen(group())}
        expandedDetails={expandedDetails}
        expandedOutputs={expandedOutputs}
        onToggleGroup={toggleGroup}
        onToggleDetail={key=>toggleOperation('details',key,group().key)}
        onToggleOutput={key=>toggleOperation('outputs',key,group().key)}/>}</If>
    }>{item=><OperationItemRow item={item} isLive={isLive} compact={compact()}
      expandedDetails={expandedDetails}
      expandedOutputs={expandedOutputs}
      onToggleDetail={key=>toggleOperation('details',key)}
      onToggleOutput={key=>toggleOperation('outputs',key)}/>}</If>;
  }

  const errorRawOpen=linkedSignal(()=>{
    const state=reading();
    return state.error===failure() && state.expanded.has('error');
  });
  function toggleErrorRaw(){
    const state=reading();
    const next=!errorRawOpen();
    if(next){
      state.expanded.add('error');
      state.error=failure()??undefined;
    }else{
      state.expanded.delete('error');
      state.error=undefined;
    }
    errorRawOpen.set(next);
    hapticImpact('light');
  }

  const goalOpen=linkedSignal(()=>reading().expanded.has('goal'));
  function toggleGoal(){
    const state=reading();
    const next=!goalOpen();
    if(next)state.expanded.add('goal');
    else state.expanded.delete('goal');
    goalOpen.set(next);
    hapticImpact('light');
  }

  const defaultStagesOpen=computed(()=>warningCount()>0 || operationSummary().totalCount===0);
  const stagesOpen=linkedSignal<boolean>(()=>{
    const saved=reading().stagesOpen;
    return saved!==undefined?saved:defaultStagesOpen();
  });
  function toggleStages(){
    const next=!stagesOpen();
    reading().stagesOpen=next;
    stagesOpen.set(next);
    hapticImpact('light');
  }

  const workspaceMode=computed(()=>taskWorkspace(spec().workspace));
  const directSafety=()=>view()?.directSafety??null;
  const taskDirtyPaths=computed(()=>{
    const files=directTaskPaths(t());
    return taskWorkspaceEntries(parseWorkspaceChanges(r.repo()),files).map(entry=>entry.path);
  });
  const directConflict=computed(()=>r.directRollbackConflict(t().id));
  const canCommitDirect=computed(()=>!r.readOnly() && canCommitDirectTask(t()) && taskDirtyPaths().length>0);
  const canRollbackDirect=computed(()=>!r.readOnly() && canRollbackDirectTask(t(),r.selectedRequirement()));
  const canPromoteDirect=computed(()=>!r.readOnly() && canPromoteDirectTask(t(),r.selectedRequirement()));
  const directResult=computed(()=>{
    const safety=directSafety();
    if(safety?.rolledBack)return safety.promoted?'直改已转入候选，主工作区已回滚':'直改已回滚';
    if(safety?.promoted)return '直改已转入候选';
    if(t().state==='stopped')return '直改任务已停止';
    if(t().state==='failed')return '直改任务失败';
    if(['inspect','resume_failed'].includes(t().state))return '直改任务执行异常';
    if(active())return '任务直接修改主工作区';
    if(!safety)return '暂无直改快照';
    return safety.changedCount?'主工作区直改':'快照无文件差异';
  });
  const directHint=computed(()=>{
    const safety=directSafety();
    if(active())return '任务在当前目录执行，不经过候选合并。';
    const count=taskDirtyPaths().length;
    const result=safety?.rolledBack?'已按任务范围恢复到执行前的快照。'
      :safety?.promoted?'转入候选不会清理主工作区。'
      :!isTaskComplete(t().state)?(count?'':'请检查主工作区是否留有未提交的改动。')
      :!safety?'请刷新会话并核对主工作区。':'';
    const remaining=count?`任务路径下仍有 ${count} 项未提交改动。`
      :safety?.changedCount && !safety.rolledBack?'当前工作区未匹配到可提交的任务文件。':'';
    const reason=!t().enabled?'任务已替换，仅可查看。'
      :r.disconnected()?'连接已断开，请重新连接后再操作。'
      :r.readOnly()?'当前会话只读。'
      :!safety?.rolledBack && safety?.changedCount && isTaskComplete(t().state)
        && !canRollbackDirect() && !canPromoteDirect() && !canCommitDirect()
        ? '当前会话状态暂不允许操作，请刷新后核对。':'';
    return result+remaining+reason;
  });
  const promoteError=computed(()=>{
    const err=r.directPromoteError();
    if(!err)return null;
    return !err.task || err.task===t().id?err:null;
  });
  const canViewDiff=()=>isTaskDiffable(t());
  const blockers=computed(()=>r.boardOverview()?.blockers.filter(item=>item.authorTaskId===taskId())??[]);
  function openBoard(postId?:number){
    r.openInspector(postId?{kind:'board',postId}:{kind:'board'},{push:true});
  }
  function openDiff(file?:string){
    if(!canViewDiff())return;
    r.openInspector({kind:'diff',task:taskId(),file},{push:true});
  }
  const followUp=()=>{
    if(r.taskAccessIssue(t()))return;
    hapticImpact('light');
    batch(()=>{
      r.selectDraftTask(t());
      if(compact())r.closeInspector();
    });
    if(!r.mobile)r.focusComposer();
  };
  const replacedBadge=()=>!t().enabled && taskStage(t())!=='已替换';
  const mobileSurface=()=>!!p.mobileGlass || !platform.desktop;
  const hasDetailActionButtons=()=>runningOrWaiting() || isRetry() || isRecover() || canWake() || !r.readOnly();
  const actionWrapStyle=():ViewStyle|undefined=>r.mobile?{flexGrow:1,flexShrink:1,flexBasis:120,minWidth:0}:undefined;

  const showReadonly=()=>workspaceMode()==='readonly';
  const showCanvas=()=>workspaceMode()==='canvas';
  const canvasPaths=computed(()=>showCanvas()?spec().paths.filter(Boolean):[]);
  const canvasSlug=computed(()=>showCanvas()?(spec().canvasSlug?.trim() || ''):'');
  const targetCanvasId=computed(()=>{
    if(!showCanvas())return '';
    const slug=canvasSlug();
    const build=selectCanvasBuildView(r.selectedRequirement(),slug?{canvasSlug:slug}:undefined);
    const list=r.canvases().filter(c=>!c.archived);
    if(build?.canvasId && list.some(c=>c.id===build.canvasId))return build.canvasId;
    if(slug){
      const bySlug=list.find(c=>c.slug===slug);
      if(bySlug)return bySlug.id;
    }
    return list[0]?.id??'';
  });
  const openTargetCanvas=()=>{
    const id=targetCanvasId();
    if(!id)return;
    hapticSelection();
    batch(()=>{
      r.enterCanvasStage(id);
      if(compact())r.closeInspector();
    });
  };
  const showProgressOrSummary=()=>!!currentProgress() || !!summary();
  const showFiles=()=>changedFiles().length>0;
  const showGoal=()=>!!goal();
  const hasResultCard=()=>showReadonly() || showCanvas() || showProgressOrSummary() || showFiles() || showGoal();
  const hasOverviewAlerts=()=>blockers().length>0 || !!failure() || sleeping() || (!sleeping() && unreadMentions()>0) || workspaceMode()==='direct';
  const hasStagesOrHistory=()=>stages().length>0 || history().length>0;

  return <View class="flex-1" style={{minHeight:0,...(reduceMotion()?{}:{opacity:detailOpacity,transform:[{translateX:detailShift}]})}}>
    <If when={p.docked}>
      <View class="flex-row items-center justify-between gap-2 px-3 py-1 bg-sidebar/40 border-b border-border/60" style={{minHeight:38}}>
        <View style={{marginLeft:-space.sm,flexShrink:0,maxWidth:'100%'}}>
          <Action variant="ghost" size="sm" compact leadingIcon="back"
            initialFocus={platform.desktop} label={inspectorBackLabel(r)} onPress={r.stepBackInspector}/>
        </View>
        <If when={canViewDiff()}>
          <IconButton size="sm" compact icon="fileDiff" label="查看改动" onPress={()=>openDiff()}/>
        </If>
      </View>
    </If>

    <Each of={[reading()]}>{state=><AppScroll class="flex-1" style={{minHeight:0,minWidth:0}}
      ref={node=>{detailScroll=node;}} contentOffset={{y:state().offset}}
      onScroll={e=>rememberOffset(state(),e.offset.y)}>
      <View class={`${layoutSpace.cardPad} ${layoutSpace.sectionGap}`} style={mobileGlassScrollStyle(p)}>
        <View testID="task-detail-summary-card" class={taskMainCardClass(mobileSurface())} style={taskMainCardStyle(mobileSurface())}>
          <View class="gap-2" style={{minWidth:0}}>
            <Text role="header" accessibilityLevel={2} class={`${typeClass.title} text-foreground`}
              style={{userSelect:'text'}}>
              {spec().title}
            </Text>
            <View class="flex-row flex-wrap items-center gap-x-2 gap-y-1" style={{minWidth:0}}>
              <TaskStatusHint task={t()} title={spec().title} current detail/>
              <TaskWorkspaceBadge workspace={spec().workspace} mixed={p.mixedWorkspace()} testID="task-detail-workspace-badge"/>
              <If when={replacedBadge()}>
                <View class="px-2 rounded bg-muted">
                  <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>已替换</Text>
                </View>
              </If>
              <If when={duration()>0 || isLive()}>
                <Text class={captionClass} style={tabular}>{formatDuration(duration(),isLive())}</Text>
              </If>
              <If when={!!fileSummary()}>
                <Text class={captionClass} style={tabular}>{fileSummary()}</Text>
              </If>
              <If when={showCanvas() && !fileSummary() && canvasPaths().length>0}>
                <Text class={captionClass} style={tabular}>{canvasPaths().length+' 个画布文件'}</Text>
              </If>
              <If when={contextUsage()}>
                {usage=>{
                  const pct=()=>Math.max(0,Math.round((usage().used/usage().size)*100));
                  return <Text testID="task-context-usage"
                    class={pct()>=80?`${typeClass.caption} font-medium text-warning`:captionClass}
                    style={tabular}>
                    {formatContextUsage(usage())}
                  </Text>;
                }}
              </If>
            </View>
            <If when={!canViewDiff() && (!t().enabled || changedFiles().length>0)}>
              <Text class={captionClass}>{taskDiffUnavailableReason(t())}</Text>
            </If>
          </View>

          <If when={!!t().enabled}>
            <View accessible={false} class="border-t border-border/50"/>
            <View class="gap-2" style={{minWidth:0}}>
              <TaskDetailActionFeedback repo={r} task={t}/>
              <If when={hasDetailActionButtons()}>
                <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0,maxWidth:'100%'}}>
                  <If when={runningOrWaiting()}>
                    <View style={actionWrapStyle()}>
                      <CoordinatorAction repo={r} action="stop-task" task={t()} variant="danger"
                        size="md" centered touch={r.mobile} fullWidth={r.mobile} label="停止此任务"/>
                    </View>
                  </If>
                  <If when={isRetry() || isRecover()}>
                    <View style={actionWrapStyle()}>
                      <CoordinatorAction repo={r} action="retry" task={t()} variant="primary"
                        size="md" centered touch={r.mobile} fullWidth={r.mobile}
                        label={isRecover()?'恢复任务':'重试此任务'}/>
                    </View>
                  </If>
                  <If when={isRecover()}>
                    <View style={actionWrapStyle()}>
                      <CoordinatorAction repo={r} action="new-task-session" task={t()} variant="secondary"
                        size="md" centered touch={r.mobile} fullWidth={r.mobile} label={taskRedoLabel(t())}/>
                    </View>
                  </If>
                  <If when={canWake()}>
                    <View style={actionWrapStyle()}>
                      <CoordinatorAction repo={r} action="wake-task" task={t()} variant="primary"
                        size="md" centered touch={r.mobile} fullWidth={r.mobile} label="唤醒任务"/>
                    </View>
                  </If>
                  <If when={!r.readOnly()}>
                    <View style={actionWrapStyle()}>
                      <Action variant="secondary" leadingIcon="chat" size="md" centered touch={r.mobile} fullWidth={r.mobile}
                        label="追问此任务" hint={'在会话输入区追问'+spec().title}
                        selected={r.draftTask()?.id===t().id}
                        disabled={!!r.taskAccessIssue(t())} onPress={followUp}/>
                    </View>
                  </If>
                </View>
              </If>
            </View>
          </If>
        </View>

        <AppTabs testID="task-detail-tabs" variant="segmented" equal compact={platform.desktop}
          orientation="horizontal" accessibilityLabel="任务详情视图">
          <AppTab testID="task-detail-tab-overview" label="概览"
            selected={detailTab()==='overview'} onPress={()=>selectDetailTab('overview')}/>
          <AppTab testID="task-detail-tab-logs" label="过程与日志"
            accessibilityLabel={hasOperations()?'过程与日志，共 '+operationSummary().totalCount+' 项操作记录':'过程与日志'}
            selected={detailTab()==='logs'}
            dot={!hasOperations() && warningCount()>0?'warning':undefined}
            trailing={hasOperations()?<LogsCountBadge/>:undefined}
            onPress={()=>selectDetailTab('logs')}/>
        </AppTabs>

        <If when={detailTab()==='overview'} else={
          <View testID="task-detail-logs-card" class={taskMainCardClass(mobileSurface())} style={taskMainCardStyle(mobileSurface())}>
            <If when={hasStagesOrHistory()}>
              <View class={taskInsetClass(mobileSurface())} style={taskInsetStyle(mobileSurface())}>
                <Button testID="task-detail-history-toggle" expanded={stagesOpen()}
                  accessibilityLabel={(stagesOpen()?'收起':'展开')+'执行阶段与活动，'+stages().length+' 个阶段'+(warningCount()>0?'，'+warningCount()+' 条警告':'')}
                  onPress={toggleStages}
                  class={'flex-row items-center justify-between gap-2 rounded-md hover:bg-muted/55 active:bg-accent/65 '+focusRingClass}
                  style={{minWidth:0,minHeight:32,...pressTransition()}}>
                  <View class="flex-1 flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
                    <Text class={`${typeClass.label} font-semibold text-foreground`}>执行阶段与活动</Text>
                    <If when={stages().length>0}>
                      <Text class={captionClass} style={tabular}>{stages().length+' 个阶段'}</Text>
                    </If>
                    <If when={nonWarningActivityCount()>0}>
                      <Text class={captionClass} style={tabular}>{nonWarningActivityCount()+' 条活动'}</Text>
                    </If>
                    <If when={warningCount()>0}>
                      <View class="px-2 rounded-full items-center justify-center"
                        style={{minHeight:20,...discussionBadgeSurface('warning')}}>
                        <Text class={`${typeClass.micro} font-semibold text-warning`} style={tabular}>
                          {warningCount()+' 条警告'}
                        </Text>
                      </View>
                    </If>
                  </View>
                  <View class="shrink-0" style={{transform:[{rotate:stagesOpen()?'180deg':'0deg'}],transitionProperty:'transform',
                    transitionDuration:reduceMotion()?0:motion.reveal,transitionTimingFunction:easeOutCurve}}>
                    <Glyph name="chevronDown" size={12} tone="muted"/>
                  </View>
                </Button>
                <Collapsible open={stagesOpen()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                  <View class={platform.desktop?'gap-2 pt-1':'gap-3 pt-1'} style={{minWidth:0}}>
                    <If when={stages().length>0}>
                      <View testID="task-stages" class={platform.desktop?'gap-1':'gap-2'}>
                        <Each of={stages()} key="index">{(st,idx)=>
                          <StageTimelineRow text={st()} tone={idx()===stages().length-1?taskTone(t().state):'muted'}/>
                        }</Each>
                      </View>
                    </If>
                    <Each of={history()} key="index">{row=>
                      <If when={row().kind==='warning'} else={
                        <View class="gap-1" style={{minWidth:0}}>
                          <Text class={`${typeClass.caption} font-medium text-muted-foreground`}>
                            {activityTitle(row().kind)}
                          </Text>
                          <Text class={`${inspectorCompactBodyClass} text-foreground`} style={{userSelect:'text'}}>{row().label}</Text>
                        </View>
                      }>
                        <View class={`${layoutSpace.rowPad} gap-1 `+(mobileSurface()?'':'rounded-lg bg-warning/10')}
                          style={mobileSurface()
                            ? {...mobileMinimalCardSurface({level:'inset',radius:radius.dialog}),backgroundColor:color.tintWarning,borderWidth:1,borderColor:color.tintWarningBorder,minWidth:0}
                            : {borderWidth:1,borderColor:color.tintWarningBorder,minWidth:0}}>
                          <Text class={`${typeClass.caption} font-medium text-warning`} style={{userSelect:'text'}}>{row().label}</Text>
                        </View>
                      </If>
                    }</Each>
                  </View>
                }/>
              </View>
            </If>

            <If when={hasStagesOrHistory() && operationSummary().totalCount>0}>
              <View accessible={false} class="border-t border-border/50"/>
            </If>

            <If when={operationSummary().totalCount>0}>
              <View testID="task-operations-panel" class={platform.desktop?'gap-2':'gap-3'} style={{minWidth:0}}
                onLayout={e=>trackOperations(state(),e.bounds.origin.y,e.bounds.size.height)}>
                <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
                  <Text role="header" accessibilityLevel={3} class={headingClass} style={tabular}>
                    {'操作记录 ('+operationSummary().totalCount+')'}
                  </Text>
                  <If when={!!operationSummary().breakdownText}>
                    <Text testID="task-operations-breakdown" class={captionClass} style={{...tabular,flexShrink:1,minWidth:0}}>
                      {operationSummary().breakdownText}
                    </Text>
                  </If>
                </View>

                <If when={operationSummary().hasFilterToggle}>
                  <AppTabs testID="task-operations-filter" variant="segmented" compact equal orientation="horizontal" accessibilityLabel="筛选操作记录">
                    <AppTab testID="task-operations-filter-attention" tabular
                      label={operationSummary().attentionFilterLabel+' '+operationSummary().attentionCount}
                      accessibilityLabel={operationSummary().attentionFilterLabel+'，共 '+operationSummary().attentionCount+' 项操作记录'}
                      selected={cmdFilter()==='attention'}
                      onPress={()=>selectCmdFilter('attention')}/>
                    <AppTab testID="task-operations-filter-all" tabular
                      label={'全部 '+operationSummary().totalCount}
                      accessibilityLabel={'查看全部操作记录，共 '+operationSummary().totalCount+' 项'}
                      selected={cmdFilter()==='all'}
                      onPress={()=>selectCmdFilter('all')}/>
                  </AppTabs>
                </If>

                <View class="gap-1" style={{minWidth:0}}>
                  <Each of={operationWindow().entries} key={entry=>entry.key}>{entry=>operationRow(entry)}</Each>
                </View>

                <If when={cmdFilter()==='all' && operationWindow().truncated}>
                  <Action testID="task-operations-show-more" expanded={operationReading().showAll}
                    variant={r.mobile?'ghost':'chip'} size="sm" compact={!r.mobile} touch={r.mobile}
                    fullWidth tabular label={showMoreLabel()}
                    onPress={()=>{hapticImpact('light');saveOperationReading({showAll:!operationReading().showAll});}}/>
                  <If when={operationReading().showAll}>
                    <View class="gap-1" style={{minWidth:0}}>
                      <Each of={operationSummary().allEntries.slice(operationWindow().entries.length)} key={entry=>entry.key}>{entry=>operationRow(entry)}</Each>
                    </View>
                  </If>
                </If>
              </View>
            </If>

            <If when={!hasStagesOrHistory() && operationSummary().totalCount===0}>
              <Text class={captionClass}>暂无执行阶段或操作记录。</Text>
            </If>
          </View>
        }>
          <View class={layoutSpace.sectionGap} style={{minWidth:0}}>
            <Each of={blockers()} key={item=>item.id}>{item=>
              <View class={taskAlertCardClass(mobileSurface(),'danger')} style={taskAlertCardStyle(mobileSurface(),'danger')}>
                <View class="flex-row items-center gap-2">
                  <StatusDot tone="danger"/>
                  <Text role="header" accessibilityLevel={3} class={`${typeClass.label} font-semibold text-destructive`}>未解决阻塞</Text>
                </View>
                <Text class={`${inspectorCompactBodyClass} text-foreground`} style={{userSelect:'text'}}>
                  {item().excerpt?.trim() || '请查看公告板原帖了解阻塞原因。'}
                </Text>
                <Action variant="subtle" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile}
                  label={'查看公告板 #'+item().id} onPress={()=>openBoard(item().id)}/>
              </View>
            }</Each>

            <If when={failure()}>{e=>
              <View class={taskAlertCardClass(mobileSurface(),'danger')} style={taskAlertCardStyle(mobileSurface(),'danger')}>
                <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
                  <StatusDot tone="danger"/>
                  <Text role="header" accessibilityLevel={3} class={`${typeClass.label} font-semibold text-destructive`}>执行异常</Text>
                  <If when={showLastStage()}>
                    <Text class={captionClass} style={{minWidth:0,flexShrink:1,userSelect:'text'}}>{'· '+lastStage()}</Text>
                  </If>
                </View>
                <Text accessibilityLiveRegion="polite" class={`${inspectorCompactBodyClass} text-foreground`} style={{userSelect:'text'}}>
                  {failureSummary()}
                </Text>
                <If when={e().trim()!==failureSummary() || operationSummary().totalCount>0 || hasStagesOrHistory()}>
                  <View class="flex-row flex-wrap items-center gap-2">
                    <If when={e().trim()!==failureSummary()}>
                      <Action testID="task-detail-error-toggle" variant="subtle" size="sm" compact={!r.mobile} touch={r.mobile}
                        expanded={errorRawOpen()} label={errorRawOpen()?'收起错误原文':'展开错误原文'} onPress={toggleErrorRaw}/>
                    </If>
                    <If when={operationSummary().totalCount>0 || hasStagesOrHistory()}>
                      <Action variant="subtle" size="sm" compact={!r.mobile} touch={r.mobile}
                        label={operationSummary().issueCount>0?'查看异常操作日志':'查看过程与日志'}
                        onPress={()=>selectDetailTab('logs')}/>
                    </If>
                  </View>
                </If>
                <If when={e().trim()!==failureSummary()}>
                  <Collapsible open={errorRawOpen()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                    <View class={platform.desktop?'rounded-md bg-card/80 px-2 py-2':'rounded-lg bg-background/60 border border-border/50 px-2 py-2'} style={{minWidth:0}}>
                      <Text class={`${inspectorCodeClass} text-foreground`} style={{...codeFont,userSelect:'text'}}>{e()}</Text>
                    </View>
                  }/>
                </If>
              </View>
            }</If>

            <If when={sleeping()}>
              <View testID="task-sleep-card"
                class={taskAlertCardClass(mobileSurface(),waitingOnUser()?'warning':'lead')}
                style={taskAlertCardStyle(mobileSurface(),waitingOnUser()?'warning':'lead')}>
                <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                  <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
                    <View class="shrink-0">
                      <StatusDot tone={waitingOnUser()?'warning':'lead'} activity="waiting"/>
                    </View>
                    <Text class={`flex-1 ${typeClass.label} font-semibold `+(waitingOnUser()?'text-warning':'text-lead-ink')} style={{minWidth:0}}>
                      {waitingOnUser()?'休眠中 · 等待你回应':'休眠等待中'}
                    </Text>
                  </View>
                  <If when={unreadMentions()>0}>
                    <View class="shrink-0 px-2 rounded-full items-center justify-center"
                      style={{minHeight:20,...discussionBadgeSurface('primary')}}>
                      <Text class={`${typeClass.micro} font-semibold text-primary`} style={tabular}>
                        {'未读 @提及 '+unreadMentions()}
                      </Text>
                    </View>
                  </If>
                </View>
                <Text testID="task-sleep-reason" class={`${inspectorCompactBodyClass} text-foreground`} style={{userSelect:'text'}}>
                  {sleepInfo()?.reason?.trim() || '任务已释放执行槽位，等待公告板协作消息或人工唤醒。'}
                </Text>
                <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
                  <Each of={sleepInfo()?.waitFor??[]} key={(item,idx)=>item+':'+idx}>{target=>
                    <View class="px-2 rounded-full items-center justify-center"
                      style={{minHeight:20,...discussionBadgeSurface(target().toLowerCase()==='user'?'warning':'muted')}}>
                      <Text class={`${typeClass.micro} font-medium `+(target().toLowerCase()==='user'?'text-warning':'text-foreground')} style={codeFont}>
                        {formatBoardMentionKey(target())}
                      </Text>
                    </View>
                  }</Each>
                  <If when={(sleepInfo()?.sincePostId??0)>0}>
                    <Text class={captionClass} style={tabular}>
                      {'水位线 #'+sleepInfo()!.sincePostId}
                    </Text>
                  </If>
                  <Action variant="subtle" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile}
                    label="查看公告板" onPress={()=>openBoard(sleepInfo()?.sincePostId)}/>
                </View>
              </View>
            </If>

            <If when={!sleeping() && unreadMentions()>0}>
              <View testID="task-unread-mentions-hint"
                class={taskInsetClass(mobileSurface(),'flex-row items-center justify-between')}
                style={taskInsetStyle(mobileSurface())}>
                <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
                  <StatusDot tone="lead"/>
                  <Text class={`flex-1 ${typeClass.caption} text-foreground`} style={{...tabular,minWidth:0}}>
                    {'公告板有 '+unreadMentions()+' 条未读 @提及'}
                  </Text>
                </View>
                <Action variant="subtle" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="查看公告板"
                  onPress={()=>openBoard()}/>
              </View>
            </If>

            <If when={workspaceMode()==='direct'}>
              <View testID="task-direct-safety-card" class={taskMainCardClass(mobileSurface())} style={taskMainCardStyle(mobileSurface())}>
                <View testID="task-workspace-hint" class="flex-row items-center justify-between flex-wrap gap-2" style={{minWidth:0}}>
                  <Text role="header" accessibilityLevel={3} class={headingClass} style={{minWidth:0}}>{directResult()}</Text>
                  <If when={(directSafety()?.changedCount??0)>0}>
                    <Text class={captionClass} style={tabular}>{'快照记录 '+directSafety()?.changedCount+' 个文件'}</Text>
                  </If>
                </View>
                <If when={directHint()}>{hint=>
                  <Text class={captionClass} style={{userSelect:'text'}}>{hint()}</Text>
                }</If>
                <If when={directSafety()?.paths?.length?directSafety()?.paths:null}>{paths=>
                  <Text class={`${typeClass.caption} text-foreground`} style={{...codeFont,userSelect:'text'}}>
                    {paths().slice(0,4).join('、')+(paths().length>4?` 等 ${paths().length} 个路径`:'')}
                  </Text>
                }</If>
                <If when={canPromoteDirect() || canCommitDirect() || (canRollbackDirect() && !directConflict())}>
                  <View class="flex-row flex-wrap items-center gap-2">
                    <If when={canPromoteDirect()}>
                      <View testID="task-detail-promote-direct">
                        <Action variant="primary" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="转入候选"
                          disabled={r.directBusy()}
                          busy={r.actionBusy('promote-direct',r.activeRepo(),r.requirement(),t().id)}
                          busyLabel="正在转入候选"
                          onPress={()=>{hapticImpact('light');void r.promoteDirectTasks({task:t().id});}}/>
                      </View>
                    </If>
                    <If when={canCommitDirect()}>
                      <View testID="task-detail-commit-direct">
                        <Action variant={canPromoteDirect()?'tonal':'primary'} size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="提交改动"
                          disabled={r.directBusy()}
                          busy={r.actionBusy('commit-workspace') && r.commitWorkspaceDialog()?.task?.id===t().id}
                          busyLabel="提交中"
                          onPress={()=>{
                            const matched=taskDirtyPaths();
                            if(!canCommitDirect() || r.directBusy())return;
                            hapticImpact('light');
                            r.openCommitWorkspaceDialog({
                              initialMessage:spec().title.trim() || undefined,
                              initialPaths:matched,
                              task:{id:t().id,attempt:t().current_attempt},
                              allowMergeCandidate:false
                            });
                          }}/>
                      </View>
                    </If>
                    <If when={canRollbackDirect() && !directConflict()}>
                      <View testID="task-detail-rollback-direct">
                        <Action variant="danger" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} label="回滚直改"
                          disabled={r.directBusy()}
                          busy={r.actionBusy('rollback-direct-task',r.activeRepo(),r.requirement(),t().id)}
                          busyLabel="回滚中"
                          onPress={()=>{hapticImpact('medium');void r.rollbackDirectTask(t().id);}}/>
                      </View>
                    </If>
                  </View>
                </If>
                <If when={r.directRollbackError(t().id)}>{message=>
                  <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`} style={{userSelect:'text'}}>
                    {'回滚失败，请刷新工作区并核对改动。\n'+message()}
                  </Text>
                }</If>
                <If when={directConflict()}>{conflict=><DirectRollbackConflictAlert repo={r} taskId={t().id}
                  conflicts={conflict().conflicts} compact={compact()} mobileSurface={p.mobileGlass} radius={radius.dialog}
                  testID="task-detail-direct-conflict"
                  class="rounded-lg"
                  heading={'检测到 '+conflict().conflicts.length+' 个文件在直改后被再次修改'}
                  cancelLabel="保留本地改动"/>}</If>
                <If when={promoteError()}>{err=><DirectPromoteErrorAlert repo={r} title={err().title}
                  conflicts={err().conflicts} compact={compact()} mobileSurface={p.mobileGlass} radius={radius.dialog}
                  testID="task-detail-direct-promote-error" class="rounded-lg" dismissLabel="关闭提示"/>}</If>
              </View>
            </If>

            <If when={hasResultCard()}>
              <View testID="task-detail-result-card" class={taskMainCardClass(mobileSurface())} style={taskMainCardStyle(mobileSurface())}>
                <If when={showReadonly()}>
                  <View testID="task-workspace-hint"
                    class={taskInsetClass(mobileSurface(),'flex-row items-start')}
                    style={taskInsetStyle(mobileSurface())}>
                    <View class="shrink-0 mt-1"><StatusDot tone="muted"/></View>
                    <Text class={`flex-1 ${typeClass.caption} text-muted-foreground`} style={{minWidth:0,userSelect:'text'}}>
                      {active()?'只读任务在当前目录运行，不会修改仓库文件。':'只读任务在当前目录运行，不产生代码改动或候选提交。'}
                    </Text>
                  </View>
                </If>

                <If when={showCanvas()}>
                  <View testID="task-workspace-hint"
                    class={taskInsetClass(mobileSurface())}
                    style={taskInsetStyle(mobileSurface())}>
                    <View class="flex-row items-start justify-between gap-2" style={{minWidth:0}}>
                      <View class="flex-1 flex-row items-start gap-2" style={{minWidth:0}}>
                        <View class="shrink-0 mt-0.5"><Glyph name="files" size={14} tone="link" animate={false}/></View>
                        <Text class={`flex-1 ${typeClass.caption} text-muted-foreground`} style={{minWidth:0,userSelect:'text'}}>
                          {active()?'画布任务并发编写会话画布虚拟文件，不修改仓库代码。':'画布任务仅编辑会话画布虚拟文件，不产生仓库改动或候选提交。'}
                        </Text>
                      </View>
                      <If when={!!targetCanvasId()}>
                        <Action variant="subtle" size="sm" compact={!r.mobile} touch={r.mobile}
                          label="查看画布" onPress={openTargetCanvas}/>
                      </If>
                    </View>
                    <If when={!!canvasSlug() || canvasPaths().length>0}>
                      <View class="gap-1 pl-5" style={{minWidth:0}}>
                        <If when={!!canvasSlug()}>
                          <Text class={`${typeClass.micro} font-medium text-link`} style={{...codeFont,userSelect:'text'}}>
                            {'画布 '+canvasSlug()}
                          </Text>
                        </If>
                        <If when={canvasPaths().length>0}>
                          <Text class={`${typeClass.caption} text-foreground`} style={{...codeFont,userSelect:'text'}}>
                            {canvasPaths().join('、')}
                          </Text>
                        </If>
                      </View>
                    </If>
                  </View>
                </If>

                <If when={(showReadonly() || showCanvas()) && showProgressOrSummary()}>
                  <View accessible={false} class="border-t border-border/50"/>
                </If>

                <If when={!!currentProgress()}>
                  <View testID="task-detail-progress" class="gap-2" style={{minWidth:0}}>
                    <View class="flex-row items-center justify-between gap-2">
                      <Text role="header" accessibilityLevel={3} class={headingClass}>当前进展</Text>
                      <If when={isLive()}>
                        <Text class={`${typeClass.caption} text-primary`}>实时更新</Text>
                      </If>
                    </View>
                    <Text class={`${inspectorCompactBodyClass} text-foreground`} style={{userSelect:'text'}}>{currentProgress()}</Text>
                    <If when={!!latestReasoning() && latestReasoning()!==currentProgress()}>
                      <Text class={captionClass} style={{userSelect:'text'}}>{latestReasoning()}</Text>
                    </If>
                  </View>
                </If>

                <If when={!!summary()}>
                  <TaskDeliverySummary repo={r} onPreview={p.onOpenPreview} raw={summary} reading={state()} streaming={isLive()} compact={compact()} title="交付说明"/>
                </If>

                <If when={(showReadonly() || showCanvas() || showProgressOrSummary()) && showFiles()}>
                  <View accessible={false} class="border-t border-border/50"/>
                </If>

                <If when={showFiles()}>
                  <View class="gap-2" style={{minWidth:0}}>
                    <View class="flex-row items-center justify-between gap-2">
                      <Text role="header" accessibilityLevel={3} class={headingClass} style={tabular}>
                        {'累计改动文件 ('+changedFiles().length+')'}
                      </Text>
                      <If when={canViewDiff()}>
                        <Action variant="subtle" size="sm" compact={!r.mobile} touch={r.mobile}
                          label="全部 Diff" onPress={()=>openDiff()}/>
                      </If>
                    </View>
                    <View class="gap-1" style={{marginHorizontal:-space.sm}}>
                      <Each of={changedFiles()} key={f=>f.path}>{f=>{
                        const targetFile=()=>f().repoPath;
                        const parts=computed(()=>splitPathParts(targetFile()),{equals:(a,b)=>a===b || (!!a && !!b && a.name===b.name && a.dir===b.dir)});
                        const meta=computed(()=>fileKindMeta(f().kind),{equals:(a,b)=>a===b || (!!a && !!b && a.label===b.label && a.cls===b.cls)});
                        return <Button accessibilityLabel={(canViewDiff()?'查看文件改动，':'')+meta().label+'，'+targetFile()}
                          disabled={!canViewDiff()}
                          onPress={()=>openDiff(targetFile())}
                          class={'flex-row items-center gap-2 px-2 py-2 '+(mobileSurface()?'rounded-[14px]':'rounded-lg')+' bg-transparent hover:bg-muted/65 active:bg-accent/70 '+focusRingClass}
                          style={{minWidth:0,minHeight:r.mobile?36:32,...pressTransition()}}>
                          <View class="shrink-0"><Glyph name="file" size={14} tone="muted" animate={false}/></View>
                          <View class="flex-1" style={{minWidth:0}}>
                            <Text class={`${platform.desktop?typeClass.caption:typeClass.label} font-medium text-foreground`}
                              style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                              {parts().name}
                            </Text>
                            <If when={!!parts().dir}>
                              <Text class={`${platform.desktop?typeClass.micro:typeClass.caption} text-muted-foreground`}
                                style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                                {parts().dir}
                              </Text>
                            </If>
                          </View>
                          <Text class={`shrink-0 ${typeClass.caption} font-medium ${meta().cls}`}>{meta().label}</Text>
                          <If when={canViewDiff()}>
                            <Glyph name="chevronRight" size={12} tone="muted" animate={false}/>
                          </If>
                        </Button>;
                      }}</Each>
                    </View>
                  </View>
                </If>

                <If when={(showReadonly() || showCanvas() || showProgressOrSummary() || showFiles()) && showGoal()}>
                  <View accessible={false} class="border-t border-border/50"/>
                </If>

                <If when={showGoal()}>
                  <View class="gap-1" style={{minWidth:0}}>
                    <Button testID="task-detail-goal-toggle" expanded={goalOpen()}
                      accessibilityLabel={(goalOpen()?'收起':'展开')+'任务目标与验收边界'}
                      onPress={toggleGoal}
                      class={'flex-row items-center justify-between gap-2 '+layoutSpace.compactRowPad+' rounded-lg hover:bg-muted/60 active:bg-accent/65 '+focusRingClass}
                      style={{marginHorizontal:-space.sm,minHeight:32,...pressTransition()}}>
                      <Text role="header" accessibilityLevel={3} class={`${typeClass.label} font-semibold text-foreground`}>
                        任务目标与验收边界
                      </Text>
                      <View class="shrink-0" style={{transform:[{rotate:goalOpen()?'180deg':'0deg'}],transitionProperty:'transform',
                        transitionDuration:reduceMotion()?0:motion.reveal,transitionTimingFunction:easeOutCurve}}>
                        <Glyph name="chevronDown" size={12} tone="muted"/>
                      </View>
                    </Button>
                    <If when={!goalOpen()}>
                      <Text class={captionClass} style={{numberOfLines:2,textOverflow:'ellipsis'}}>{goal()}</Text>
                    </If>
                    <Collapsible open={goalOpen()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                      <Text class={`${inspectorCompactBodyClass} text-foreground`} style={{minWidth:0,userSelect:'text'}}>{goal()}</Text>
                    }/>
                  </View>
                </If>
              </View>
            </If>

            <If when={!hasResultCard() && !hasOverviewAlerts()}>
              <View class={taskMainCardClass(mobileSurface())} style={taskMainCardStyle(mobileSurface())}>
                <Text class={captionClass}>任务尚未产出进展或交付内容。</Text>
              </View>
            </If>
          </View>
        </If>
      </View>
    </AppScroll>}</Each>
  </View>;
}

// Popping the inspector stack restores the same list entry, even after visiting a diff.
const taskListReturns=new WeakMap<RepoInspectorItem,{
  session:string;id:string;offset:number;keyboard:boolean;
  stepsExpanded?:boolean;showReplaced:boolean;
}>();

export function RepoInspectorTasks(p:{repo:RepoStore;docked:boolean;now:()=>number;mobileGlass?:boolean;topInset?:()=>number;bottomInset?:()=>number;onOpenPreview?:OpenPreviewFn}){
  const r=p.repo;
  const req=r.selectedRequirement;
  const compact=()=>!p.docked;
  const execution=computed(()=>req()?.executionState??req()?.state);
  const building=()=>execution()==='building' || execution()==='delivering';
  const failedWithoutCandidate=()=>execution()==='failed' && !req()?.candidate;
  const listWidth=signal(0);
  const narrowRow=computed(()=>(r.mobile && textScale()>1.15) || (listWidth()>0 && listWidth()<300*textScale()));
  const session=computed(()=>r.activeRepo()+'\0'+r.requirement());
  const savedGroups=untracked(()=>{
    const item=r.activeInspector();
    const list=item?.task?r.previousInspector():item;
    return list?taskListReturns.get(list):undefined;
  });
  const stepsExpanded=linkedSignal(()=>session()===savedGroups?.session?savedGroups.stepsExpanded:undefined);
  const showReplaced=linkedSignal(()=>session()===savedGroups?.session && savedGroups.showReplaced);

  const tasks=r.sessionTasks;
  const activeTasks=r.enabledSessionTasks;
  const replacedTasks=computed(()=>tasks().filter(t=>!t.enabled).sort((a,b)=>a.ordinal-b.ordinal));
  const mixedWorkspace=computed(()=>tasks().some(t=>taskWorkspace(getTaskSpec(t).workspace)!=='worktree'));
  const selectedTask=computed(()=>selectedInspectorTask(r));

  const steps=computed(()=>{
    const rows=r.selectedBuild()?.steps??[];
    return rows.filter((step,i)=>{
      const next=rows[i+1];
      return !(step.phase==='verify' && step.kind==='stage' && next?.eventKind==='verification_phase' &&
        step.text===next.text && step.round===next.round);
    });
  });
  const recordTitle=computed(()=>{
    if(steps().some(s=>s.source==='rebase'))return '候选重建记录';
    if(steps().some(s=>s.source==='delivery' || s.phase?.startsWith('delivery_') ||
      ['manual_confirm','await_write','delivered'].includes(s.phase??'')) || execution()==='delivering')return '交付记录';
    if(steps().some(s=>s.phase==='integrate_target'))return '预整合记录';
    if(steps().some(s=>s.phase==='candidate_build'))return '候选合成记录';
    if(steps().some(s=>s.phase?.startsWith('merge_') || s.phase==='integration_conflict'))return '冲突处理记录';
    if(steps().some(s=>s.phase==='verify'))return '候选验证记录';
    return '候选处理记录';
  });
  const summary=computed(()=>buildSummary(execution(),r.selectedBuild()?.steps??[]));
  const showSteps=()=>stepsExpanded()??(failedWithoutCandidate() || execution()==='failed' || execution()==='integration_conflict' || execution()==='delivery_interrupted' || summary().tone==='danger');
  const summaryText=computed(()=>{
    const view=r.selectedBuild();
    const start=view?.startedAt || steps()[0]?.at;
    const duration=building() && start && start>0?p.now()-start:view?.duration;
    return duration!=null?summary().label+' '+formatDuration(duration,building()):summary().label;
  });

  const readyCount=computed(()=>activeTasks().filter(t=>isTaskComplete(t.state)).length);
  const runningCount=computed(()=>activeTasks().filter(t=>t.state==='running').length);
  const waitingCount=computed(()=>activeTasks().filter(t=>t.state==='waiting').length);
  const failedCount=computed(()=>activeTasks().filter(t=>['failed','inspect','resume_failed'].includes(t.state)).length);
  const sleepingCount=computed(()=>activeTasks().filter(t=>isTaskSleeping(t.state)).length);
  const canvasTaskCount=computed(()=>activeTasks().filter(t=>taskWorkspace(getTaskSpec(t).workspace)==='canvas').length);
  const progressPct=computed(()=>{
    const total=activeTasks().length;
    return total>0?Math.round((readyCount()/total)*100):0;
  });
  const progressTone=computed<SemanticTone>(()=>{
    if(failedCount()>0)return 'danger';
    if(runningCount()>0 || waitingCount()>0)return 'primary';
    if(sleepingCount()>0)return 'warning';
    return 'success';
  });
  const hasOverviewStats=()=>runningCount()>0 || waitingCount()>0 || failedCount()>0 || sleepingCount()>0 || canvasTaskCount()>0;
  const promotableDirectTasks=computed(()=>
    !r.readOnly()
      ? activeTasks().filter(t=>canPromoteDirectTask(t,req()))
      : []
  );
  const promoteSessionError=computed(()=>r.directPromoteError());
  const mobileSurface=()=>!!p.mobileGlass || !platform.desktop;

  function TaskList(){
    const entry=untracked(r.activeInspector);
    let logHeader:ViewRef|undefined;
    let revealLog=false;
    const revealHeader=()=>{
      if(revealLog && logHeader){
        logHeader.reveal({vertical:'start',animated:false});
        revealLog=false;
      }
    };
    effect(()=>{
      const current=r.activeInspector();
      revealLog=!!current?.buildLog && !(current===entry && savedGroups);
      if(revealLog){
        stepsExpanded.set(true);
        revealHeader();
      }
    });
    let pending=untracked(()=>{
      if(!entry)return;
      const state=taskListReturns.get(entry);
      if(!state)return;
      taskListReturns.delete(entry);
      if(session()!==state.session)return;
      const task=r.sessionTasksById().get(state.id);
      return task && (task.enabled || showReplaced())?state:undefined;
    });
    const startOffset=pending?.offset??0;
    let offset=startOffset;
    let origin:ViewRef|undefined;
    const onDetailRef=(id:string,node:ViewRef)=>{
      if(id===pending?.id)origin=node;
    };
    const openDetail=(id:string,keyboard:boolean,initialTab?:DetailTab)=>{
      const list=r.activeInspector();
      if(list?.kind==='tasks' && !list.task){
        taskListReturns.set(list,{session:session(),id,offset,keyboard,
          stepsExpanded:stepsExpanded(),showReplaced:showReplaced()});
      }
      const item:RepoInspectorItem={kind:'tasks',task:id};
      if(initialTab)pendingDetailTabByEntry.set(item,initialTab);
      r.openInspector(item,{push:true});
    };
    const restore=()=>{
      const target=pending;
      pending=undefined;
      const node=origin;
      origin=undefined;
      if(!node || !target || session()!==target.session || r.activeInspector()!==entry || !r.sessionTasksById().has(target.id))return;
      node.reveal({vertical:'nearest',animated:false});
      if(platform.desktop && target.keyboard)node.focus();
    };
    return <AppScroll class="flex-1" style={{minHeight:0,minWidth:0}}
      contentOffset={{y:startOffset}} onScroll={e=>{offset=Math.max(0,e.offset.y);}}
      onLayout={e=>{
        const width=e.bounds.size.width;
        if(width>0 && Math.abs(width-listWidth())>0.5)listWidth.set(width);
      }}>
      <View class={`${layoutSpace.cardPad} ${layoutSpace.cardGap}`} style={mobileGlassScrollStyle(p)} onLayout={restore}>
        <InspectorAttentionBanner repo={r} compact={compact()} mobileGlass={p.mobileGlass}/>
        <RestartSleepingRecoveryBanner repo={r} compact={compact()} mobileGlass={p.mobileGlass}/>
        <If when={promoteSessionError()}>{err=><DirectPromoteErrorAlert repo={r} title={err().title}
          conflicts={err().conflicts} compact={compact()} mobileSurface={p.mobileGlass}
          testID="inspector-direct-promote-error" class="rounded-[10px]" dismissLabel="关闭"/>}</If>

        <If when={!tasks().length && !steps().length}>
          <InspectorEmptyCard repo={r} kind="tasks" compact={compact()} mobileGlass={p.mobileGlass}/>
        </If>

        <If when={activeTasks().length>0 || steps().length>0}>
          <View testID="inspector-tasks-overview-card" class={taskMainCardClass(mobileSurface())} style={taskMainCardStyle(mobileSurface())}>
            <If when={activeTasks().length>0}>
              <View class="gap-2" style={{minWidth:0}}>
                <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                  <Text role="header" accessibilityLevel={2} class={headingClass}>执行总览</Text>
                  <Text class={`${typeClass.caption} font-semibold text-muted-foreground`} style={tabular}>
                    {'已完成 '+readyCount()+'/'+activeTasks().length}
                  </Text>
                </View>
                <AppProgress value={progressPct()} tone={progressTone()} class="w-full"
                  accessibilityLabel={`任务完成进度 ${readyCount()}/${activeTasks().length} (${progressPct()}%)`}/>
                <If when={hasOverviewStats()}>
                  <View class="flex-row flex-wrap items-center gap-3" style={{minWidth:0}}>
                    <If when={runningCount()>0}>
                      <View class="flex-row items-center gap-1">
                        <StatusDot tone="primary" activity="running"/>
                        <Text class={`${typeClass.caption} font-medium text-primary`} style={tabular}>
                          {'运行 '+runningCount()}
                        </Text>
                      </View>
                    </If>
                    <If when={waitingCount()>0}>
                      <View class="flex-row items-center gap-1">
                        <StatusDot tone="primary" activity="waiting"/>
                        <Text class={`${typeClass.caption} font-medium text-muted-foreground`} style={tabular}>
                          {'等待 '+waitingCount()}
                        </Text>
                      </View>
                    </If>
                    <If when={failedCount()>0}>
                      <View class="flex-row items-center gap-1">
                        <StatusDot tone="danger"/>
                        <Text class={`${typeClass.caption} font-medium text-destructive`} style={tabular}>
                          {'异常 '+failedCount()}
                        </Text>
                      </View>
                    </If>
                    <If when={sleepingCount()>0}>
                      <View class="flex-row items-center gap-1">
                        <StatusDot tone="warning" activity="waiting"/>
                        <Text class={`${typeClass.caption} font-medium text-warning`} style={tabular}>
                          {'待回应 '+sleepingCount()}
                        </Text>
                      </View>
                    </If>
                    <If when={canvasTaskCount()>0}>
                      <View class="flex-row items-center gap-1">
                        <Glyph name="files" size={12} tone="link" animate={false}/>
                        <Text class={`${typeClass.caption} font-medium text-link`} style={tabular}>
                          {'画布 '+canvasTaskCount()}
                        </Text>
                      </View>
                    </If>
                  </View>
                </If>
                <If when={promotableDirectTasks().length>=2}>
                  <View testID="inspector-promote-all-direct" style={{maxWidth:'100%'}}>
                    <Action variant="tonal" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} fullWidth={r.mobile}
                      label={'全部直改转入候选 ('+promotableDirectTasks().length+')'}
                      disabled={r.busy()}
                      busy={r.actionBusy('promote-direct',r.activeRepo(),r.requirement())}
                      busyLabel="正在转入候选"
                      onPress={()=>{hapticImpact('light');void r.promoteDirectTasks();}}/>
                  </View>
                </If>
              </View>
            </If>

            <If when={steps().length>0}>
              <View testID="inspector-build-steps-card" ref={node=>{logHeader=node;}} onLayout={revealHeader}
                class={taskInsetClass(mobileSurface())} style={taskInsetStyle(mobileSurface())}>
                <Button accessibilityLabel={(showSteps()?'收起':'展开')+recordTitle()+' '+summary().label} expanded={showSteps()} selected={showSteps()}
                  onPress={()=>{hapticImpact('light');stepsExpanded.set(!showSteps());}}
                  class={'flex-row items-center justify-between gap-2 rounded-md hover:bg-muted/55 active:bg-accent/65 '+focusRingClass}
                  style={{minWidth:0,minHeight:32,...pressTransition()}}>
                  <View class="flex-1 flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
                    <Text class={`${typeClass.label} text-foreground`}>{recordTitle()}</Text>
                    <If when={summary().tone!=='muted'} else={
                      <Text class={captionClass} style={{...tabular,minWidth:0,flexShrink:1}}>{summaryText()}</Text>
                    }>
                      <View class="flex-row items-center gap-1 px-2 rounded-full"
                        style={{minHeight:20,maxWidth:'100%',minWidth:0,...discussionBadgeSurface(summary().tone)}}>
                        <StatusDot tone={summary().tone} activity={building()?'running':'static'}/>
                        <Text class={`${typeClass.micro} font-semibold `+toneTextClass(summary().tone)}
                          style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {summaryText()}
                        </Text>
                      </View>
                    </If>
                  </View>
                  <View class="shrink-0" style={{transform:[{rotate:showSteps()?'180deg':'0deg'}],transitionProperty:'transform',
                    transitionDuration:reduceMotion()?0:motion.reveal,transitionTimingFunction:easeOutCurve}}>
                    <Glyph name="chevronDown" size={12} tone="muted"/>
                  </View>
                </Button>
                <Collapsible open={showSteps()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                  <View class="pt-1" style={{minWidth:0}}>
                    <Each of={steps()} key={e=>e.id}>{(row,idx)=>
                      <BuildStepRow step={row} last={idx()===steps().length-1} running={building()} now={p.now}/>
                    }</Each>
                  </View>
                }/>
              </View>
            </If>
          </View>
        </If>

        <If when={activeTasks().length>0}>
          <View testID="inspector-tasks-group-card" class={taskGroupCardClass(mobileSurface())} style={taskGroupCardStyle(mobileSurface())}>
            <View class="flex-row items-center justify-between px-2 py-1">
              <Text role="header" accessibilityLevel={2} class={`${typeClass.caption} font-semibold text-muted-foreground`} style={tabular}>
                {'当前任务 ('+activeTasks().length+')'}
              </Text>
            </View>
            <Each of={activeTasks()} key={t=>t.id}>{(t,idx)=>
              <View style={{minWidth:0}}>
                <If when={idx()>0}>
                  <View accessible={false} class="mx-2 my-1 border-t border-border/50"/>
                </If>
                <TaskListRow repo={r} task={t} now={p.now} compact={compact()} narrowRow={narrowRow}
                  mobileGlass={p.mobileGlass} mixedWorkspace={mixedWorkspace}
                  onOpenDetail={openDetail} onDetailRef={onDetailRef}/>
              </View>
            }</Each>
          </View>
        </If>

        <If when={replacedTasks().length>0}>
          <View class="gap-2" style={{minWidth:0}}>
            <Button accessibilityLabel={(showReplaced()?'收起':'展开')+'已替换任务 ('+replacedTasks().length+')'} expanded={showReplaced()} selected={showReplaced()}
              onPress={()=>{hapticImpact('light');showReplaced.set(!showReplaced());}}
              class={`flex-row items-center justify-between gap-2 ${layoutSpace.rowPad} rounded-[10px] hover:bg-muted/55 active:bg-accent/65 `+focusRingClass}
              style={{minHeight:36,...pressTransition()}}>
              <Text class={`flex-1 ${typeClass.caption} font-medium text-muted-foreground`} style={{minWidth:0,...tabular}}>
                {'已替换任务 ('+replacedTasks().length+')'}
              </Text>
              <View class="shrink-0" style={{transform:[{rotate:showReplaced()?'180deg':'0deg'}],transitionProperty:'transform',
                transitionDuration:reduceMotion()?0:motion.reveal,transitionTimingFunction:easeOutCurve}}>
                <Glyph name="chevronDown" size={12} tone="muted"/>
              </View>
            </Button>
            <Collapsible open={showReplaced()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
              <View testID="inspector-replaced-tasks-card" class={taskGroupCardClass(mobileSurface(),true)} style={taskGroupCardStyle(mobileSurface(),true)}>
                <Each of={replacedTasks()} key={t=>t.id}>{(t,idx)=>
                  <View style={{minWidth:0}}>
                    <If when={idx()>0}>
                      <View accessible={false} class="mx-2 my-1 border-t border-border/50"/>
                    </If>
                    <TaskListRow repo={r} task={t} now={p.now} compact={compact()} narrowRow={narrowRow}
                      mobileGlass={p.mobileGlass} mixedWorkspace={mixedWorkspace}
                      onOpenDetail={openDetail} onDetailRef={onDetailRef} muted/>
                  </View>
                }</Each>
              </View>
            }/>
          </View>
        </If>
      </View>
    </AppScroll>;
  }

  return <If when={selectedTask()} else={<Each of={[session()]}>{()=><TaskList/>}</Each>}>
    {task=><TaskDetailView repo={r} task={task} docked={p.docked} now={p.now} mixedWorkspace={mixedWorkspace}
      mobileGlass={p.mobileGlass} topInset={p.topInset} bottomInset={p.bottomInset} onOpenPreview={p.onOpenPreview}/>}
  </If>;
}
