import {Animated,batch,cleanup,Clipboard,computed,createAnimatedValue,effect,linkedSignal,localeSettings,platform,reduceMotion,signal,Text,untracked,View,type CompositeAnimation} from 'nsh';
import {Button,type TextViewBlock,type TextViewDocument,type TextViewInline,type TextViewTable} from 'nsh/base';
import {formatAccessError} from '../../shared/request';
import {activityTitle,isAgentOperation,shouldShowWorkspaceBadge,taskWorkspace,type TaskActivity} from '../../shared/tasks';
import {ReportBody} from '../WorkbenchUI';
import type {OpenPreviewFn} from './AttachmentPreviewDialog';
import {CoordinatorAction,RestartSleepingRecoveryBanner,TaskActions} from './CoordinatorAction';
import {
  InspectorAttentionBanner,InspectorEmptyCard,TaskStatusHint,TaskWorkspaceBadge,fileKindMeta,formatTaskSleepSummary,
  isTaskDiffable,normalizeRepoPath,splitPathParts,stageToneClass,stripShellWrapper,taskStage
} from './inspectorShared';
import {
  Action,AppScroll,Collapsible,Glyph,IconButton,StatusDot,TextView,actionRef,captionClass,chatType,codeFont,color,easeOutCurve,focusRingClass,
  formatDuration,formatMessageTime,hapticImpact,hapticSelection,layoutSpace,mobileMinimalCardSurface,mobileTouchSize,motion,pressScale,pressTransition,pushToast,space,spring,tabular,toneTextClass,typeClass,typeScale,
  type SemanticTone,type SymbolName,type TextViewStyles
} from '../../shared/ui';
import {
  canPromoteDirectTask,canRollbackDirectTask,canWakeSleepingTask,formatBoardMentionKey,getTaskSpec,
  isTaskActive,isTaskComplete,isTaskSleeping,matchWorkspacePaths,parseWorkspaceChanges,taskSummary,
  type BuildStep,type RepoStore,type TaskChangedFile,type TaskCommand,type TaskContextUsage,type TaskRow
} from '../store/repoStore';
import {
  operationStateMeta,sliceOperationEntries,summarizeTaskOperations,
  type NormalizedTaskOperation,type OperationAutoReviewMeta,type OperationCategory,type OperationDisplayEntry,type OperationFilterMode,type OperationGroupEntry,type OperationStateKey
} from './taskOperationModel';

type TimelineRow=NonNullable<ReturnType<RepoStore['snapshot']>>['timeline'][number];

function operationRowHitSlop(visualHeight:number,horizontal=0){
  const target=mobileTouchSize();
  if(!target || visualHeight>=target)return undefined;
  const y=Math.ceil((target-visualHeight)/2);
  return {top:y,bottom:y,left:horizontal,right:horizontal};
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
  const origin=actionRef('command-output-'+p.itemKey);
  const visualHeight=mobileTouchSize()?26:22;
  const hitSlop=operationRowHitSlop(visualHeight,4);
  return <Button testID={'command-output-'+p.itemKey} ref={origin.bind}
    expanded={p.expanded} selected={p.expanded} hitSlop={hitSlop}
    accessibilityLabel={(p.expanded?'收起':'展开')+'命令输出 '+p.title}
    class={'flex-row items-center px-2 rounded-[5px] '+focusRingClass}
    style={{
      minHeight:visualHeight,
      backgroundColor:p.expanded?color.leadAvatar:color.tintAccentSubtle,
      ...pressTransition()
    }}
    hoverStyle={{backgroundColor:color.leadAvatar}}
    activeStyle={pressScale()}
    onPress={()=>{hapticImpact('light');p.onToggle();}}>
    <Text class={p.expanded?`${typeClass.caption} font-semibold text-lead-ink`:`${typeClass.caption} text-foreground`}>
      {p.expanded?'收起输出':'展开输出'}
    </Text>
  </Button>;
}

function OperationRawDetail(p:{item:()=>NormalizedTaskOperation;indentClass:string;showApprovedReview?:boolean}){
  const approvedReview=()=>{
    if(!p.showApprovedReview)return null;
    const review=p.item().autoReview;
    return review && !review.escalated?review:null;
  };
  return <View testID={'operation-detail-'+p.item().key}
    class={p.indentClass+' rounded-md bg-background/60 border border-border/50 px-2 py-1 gap-1'}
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
  const rowHeight=()=>p.compact?(mobileTouchSize()?34:28):26;
  const hitSlop=()=>p.compact?operationRowHitSlop(rowHeight()):undefined;
  const rowContent=()=><>
    <View accessible={false} class="shrink-0 w-[5px] h-[5px] rounded-full bg-muted-foreground/45"/>
    <Text class={`flex-1 ${typeClass.caption} text-foreground/85`}
      style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
      {p.item().title}
    </Text>
    <If when={p.item().duration!=null}>
      <Text class={`shrink-0 ${typeClass.caption} text-muted-foreground/80`} style={tabular}>
        {formatDuration(p.item().duration!)}
      </Text>
    </If>
  </>;

  return <View class="gap-1" style={{minWidth:0}}>
    <If when={p.item().hasExpandableDetail} else={
      <View class="flex-row items-center gap-2 px-2 py-1 rounded-md" style={{minWidth:0,minHeight:rowHeight()}}>
        {rowContent()}
      </View>
    }>
      <Button testID={'operation-row-'+p.item().key}
        expanded={detailOpen()} selected={detailOpen()} hitSlop={hitSlop()}
        accessibilityLabel={(detailOpen()?'收起':'查看')+'操作详情 '+p.item().title}
        class={'flex-row items-center gap-2 px-2 py-1 rounded-md bg-transparent hover:bg-muted/60 active:bg-accent/65 '+focusRingClass}
        activeStyle={pressScale()}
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
  const headerHeight=()=>p.compact?(mobileTouchSize()?34:28):24;
  const headerHitSlop=()=>p.compact?operationRowHitSlop(headerHeight()):undefined;
  const headerContent=()=><>
    <View class="shrink-0">
      <StatusDot tone={stateMeta().tone} activity={p.isLive() && p.item().isRunning?'running':'static'}/>
    </View>
    <Text class={`flex-1 ${typeClass.caption} `+(p.item().isIssue?'font-medium text-foreground':'text-foreground')}
      style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
      {p.item().title}
    </Text>
    <If when={p.item().hasExpandableDetail}>
      <View class="shrink-0" style={{
        transform:[{rotate:detailOpen()?'180deg':'0deg'}],
        transitionProperty:'transform',
        transitionDuration:reduceMotion()?0:motion.reveal,
        transitionTimingFunction:easeOutCurve
      }}>
        <Glyph name="chevronDown" size={11} tone="muted"/>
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
        expanded={detailOpen()} selected={detailOpen()} hitSlop={headerHitSlop()}
        accessibilityLabel={(detailOpen()?'收起':'查看')+'原始操作 '+p.item().title}
        class={'flex-row items-center gap-2 px-1 py-1 rounded-md bg-transparent hover:bg-muted/55 active:bg-accent/65 '+focusRingClass}
        activeStyle={pressScale()}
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
      <View class={'px-2 rounded '+(review().escalated?'bg-destructive/12':'bg-muted/80')}>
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
      {output=><View class="ml-4 rounded-md bg-background/60 border border-border/50 px-2 py-2" style={{minWidth:0}}>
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
  userToggled:()=>boolean;
  expandedDetails:()=>Set<string>;
  expandedOutputs:()=>Set<string>;
  onToggleGroup:(key:string)=>void;
  onToggleDetail:(key:string)=>void;
  onToggleOutput:(key:string)=>void;
}){
  const stateMeta=computed(()=>operationStateMeta(p.group()));
  const hasStatus=computed(()=>
    p.group().state!=='success' || !!p.group().autoReview?.escalated || p.group().isIssue || p.group().isRunning
  );
  const isWarningIssue=computed(()=>p.group().isIssue && isDeclinedWarningOnly(p.group()));
  const rowHeight=()=>p.compact?(mobileTouchSize()?36:30):28;
  const hitSlop=()=>p.compact?operationRowHitSlop(rowHeight()):undefined;
  const durationLabel=()=>p.group().totalDuration!=null?formatDuration(p.group().totalDuration!):'';
  const accessibilityLabel=()=>{
    const parts:string[]=[(p.open()?'收起':'展开')+p.group().label];
    if(hasStatus())parts.push(stateMeta().label);
    if(durationLabel())parts.push((p.group().count>1?'总耗时 ':'耗时 ')+durationLabel());
    return parts.join('，');
  };
  const outerClass=()=>{
    if(!p.group().isIssue)return 'gap-1';
    if(isWarningIssue())return 'rounded-lg bg-warning/[0.08]';
    return 'rounded-lg bg-destructive/[0.06]';
  };
  const buttonClass=()=>{
    if(!p.group().isIssue){
      return 'flex-row items-center gap-2 px-2 py-1 rounded-md bg-transparent hover:bg-muted/65 active:bg-accent/70 '+focusRingClass;
    }
    if(isWarningIssue()){
      return 'flex-row items-center gap-2 px-2 py-1 rounded-lg bg-transparent hover:bg-warning/15 active:bg-warning/20 '+focusRingClass;
    }
    return 'flex-row items-center gap-2 px-2 py-1 rounded-lg bg-transparent hover:bg-destructive/10 active:bg-destructive/15 '+focusRingClass;
  };
  const detailContainerClass=()=>{
    if(!p.group().isIssue)return 'ml-2 pl-2 border-l border-border/60 gap-1 pt-1';
    if(isWarningIssue())return 'ml-2 pl-2 pr-1 pb-1 border-l border-warning/30 gap-1';
    return 'ml-2 pl-2 pr-1 pb-1 border-l border-destructive/15 gap-1';
  };

  return <View class={outerClass()} style={{minWidth:0}}>
    <Button testID={'operation-group-'+p.group().key}
      expanded={p.open()} selected={p.open()} hitSlop={hitSlop()}
      accessibilityLabel={accessibilityLabel()}
      class={buttonClass()}
      activeStyle={pressScale()}
      style={{minWidth:0,minHeight:rowHeight(),...pressTransition()}}
      onPress={()=>{hapticImpact('light');p.onToggleGroup(p.group().key);}}>
      <If when={hasStatus()} else={
        <View class="shrink-0">
          <Glyph name={operationCategoryIcon(p.group().category)} size={12} tone="muted"/>
        </View>
      }>
        <View class="shrink-0">
          <StatusDot tone={stateMeta().tone} activity={p.isLive() && p.group().isRunning?'running':'static'}/>
        </View>
      </If>
      <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
        <Text class={`${typeClass.caption} font-medium `+(p.group().isIssue?'text-foreground':'text-foreground/85')}
          style={{...tabular,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
          {p.group().label}
        </Text>
        <If when={hasStatus()}>
          <Text class={`shrink-0 ${operationStateTextClass(stateMeta().tone)}`}>
            {stateMeta().label}
          </Text>
        </If>
      </View>
      <If when={!!durationLabel()}>
        <Text class={`shrink-0 ${typeClass.caption} text-muted-foreground/80`} style={tabular}>
          {durationLabel()}
        </Text>
      </If>
      <View class="shrink-0" style={{
        transform:[{rotate:p.open()?'90deg':'0deg'}],
        transitionProperty:'transform',
        transitionDuration:reduceMotion()?0:motion.reveal,
        transitionTimingFunction:easeOutCurve
      }}>
        <Glyph name="chevronRight" size={11} tone="muted"/>
      </View>
    </Button>
    <Collapsible open={p.open()} reveal={!reduceMotion() && p.userToggled()} revealSpring={spring.fluid} content={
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

export interface DeliveryTableField{label:string;value:string}
export interface DeliveryTableRecord{fields:DeliveryTableField[]}
export type DeliverySummarySegment=
  | {kind:'markdown';document:TextViewDocument}
  | {kind:'records';records:DeliveryTableRecord[]};
export interface StructuredDeliverySummary{
  lead:string;
  caveats:string[];
  segments:DeliverySummarySegment[];
}

const DELIVERY_CAVEAT_PATTERN=/未验证|风险|限制|注意/;
const deliveryBody={fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight} as const;
const deliveryMarkdownStyleCache=new Map<string,TextViewStyles>();

function deliveryMarkdownStyles():TextViewStyles{
  const ink=color.ink;
  const muted=color.muted;
  const codeBg=color.source;
  const border=color.line;
  const key=ink+'\0'+muted+'\0'+codeBg+'\0'+border;
  const cached=deliveryMarkdownStyleCache.get(key);
  if(cached)return cached;
  if(deliveryMarkdownStyleCache.size>=16)deliveryMarkdownStyleCache.clear();
  const monoStyle={...codeFont,...typeScale.caption,color:ink};
  const built:TextViewStyles={
    root:{...deliveryBody,color:ink},
    paragraph:{...deliveryBody,color:ink,marginTop:0,marginBottom:0},
    heading:{...deliveryBody,fontWeight:600,color:ink,marginTop:space.sm,marginBottom:0},
    heading1:{...typeScale.heading,color:ink},
    heading2:{...chatType.role,color:ink},
    heading3:{...chatType.role,color:ink},
    blockquote:{borderColor:border,color:muted},
    codeBlock:{backgroundColor:codeBg,borderRadius:7,borderWidth:1,borderColor:border,padding:space.md},
    codeBlockCode:monoStyle,
    code:{...monoStyle,backgroundColor:codeBg,borderRadius:4,paddingHorizontal:space.xs},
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
  if(table.head.some(cell=>hasInteractiveInline(cell.content)) ||
    table.rows?.some(row=>row.some(cell=>hasInteractiveInline(cell.content))))return [];
  const headers:string[]=[];
  for(const cell of table.head){
    const label=inlinePlainText(cell.content).replace(/\s+/g,' ').trim();
    const span=Math.max(1,cell.colspan??1);
    for(let i=0;i<span;i++)headers.push(label);
  }
  const records:DeliveryTableRecord[]=[];
  for(const row of table.rows??[]){
    const fields:DeliveryTableField[]=[];
    let col=0;
    for(const cell of row){
      const startCol=col;
      const value=inlinePlainText(cell.content).replace(/\s+/g,' ').trim();
      const label=headers[startCol]||'';
      col+=Math.max(1,cell.colspan??1);
      if(value){
        fields.push({label:label||('列 '+(startCol+1)),value});
      }
    }
    if(fields.length>0)records.push({fields});
  }
  return records;
}

function transformNestedTables(block:TextViewBlock):TextViewBlock[]{
  if(block.type==='table'){
    const records=transformTableToRecords(block);
    if(!records.length)return [block];
    return records.map(rec=>({
      type:'paragraph' as const,
      content:rec.fields.flatMap((f,idx):TextViewInline[]=>{
        const prefix:TextViewInline[]=idx>0?[{type:'break'}]:[];
        const label:TextViewInline[]=f.label?[{type:'strong',content:[{type:'text',text:f.label+'：'}]}]:[];
        return [...prefix,...label,{type:'text',text:f.value}];
      })
    }));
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
  const blocks=doc.blocks??[];
  const caveats:string[]=[];
  const seenCaveats=new Set<string>();
  const addCaveat=(text:string)=>{
    const clean=text.replace(/\s+/g,' ').trim();
    if(!clean || seenCaveats.has(clean))return;
    seenCaveats.add(clean);
    caveats.push(clean);
  };

  let caveatHeadingLevel:number|null=null;
  const caveatBlockIndices=new Set<number>();
  for(let i=0;i<blocks.length;i++){
    const block=blocks[i];
    if(block.type==='heading'){
      const text=blockPlainText(block);
      if(DELIVERY_CAVEAT_PATTERN.test(text)){
        caveatHeadingLevel=block.level;
        caveatBlockIndices.add(i);
      }else if(caveatHeadingLevel!==null && block.level<=caveatHeadingLevel){
        caveatHeadingLevel=null;
      }
      continue;
    }
    if(block.type==='rule'){
      caveatHeadingLevel=null;
      continue;
    }
    if(block.type==='list'){
      if(caveatHeadingLevel!==null)caveatBlockIndices.add(i);
      for(const item of block.items){
        const itemText=item.children.map(blockPlainText).filter(Boolean).join(' ').replace(/\s+/g,' ').trim();
        if(itemText && (caveatHeadingLevel!==null || DELIVERY_CAVEAT_PATTERN.test(itemText))){
          addCaveat(itemText);
        }
      }
      continue;
    }
    if(block.type==='blockquote'){
      const text=blockPlainText(block);
      if(text && (caveatHeadingLevel!==null || block.alert==='warning' || block.alert==='caution' || DELIVERY_CAVEAT_PATTERN.test(text))){
        caveatBlockIndices.add(i);
        addCaveat(text);
      }
      continue;
    }
    if(block.type==='paragraph'){
      const text=blockPlainText(block);
      if(text && (caveatHeadingLevel!==null || DELIVERY_CAVEAT_PATTERN.test(text))){
        caveatBlockIndices.add(i);
        addCaveat(text);
      }
    }
  }

  let lead='';
  let omitBlockIndex=-1;
  if(blocks.length>1){
    const candidateIndex=blocks[0].type==='paragraph'
      ? 0
      : (blocks[0].type==='heading' && !caveatBlockIndices.has(0) && blocks[1]?.type==='paragraph' ? 1 : -1);
    if(candidateIndex>=0 && !caveatBlockIndices.has(candidateIndex)){
      const para=blocks[candidateIndex];
      if(para.type==='paragraph'){
        const fullText=blockPlainText(para);
        lead=extractLeadSentence(fullText);
        if(lead && lead===fullText && !hasInteractiveInline(para.content)){
          omitBlockIndex=candidateIndex;
        }
      }
    }
  }else if(blocks.length===1 && blocks[0].type==='paragraph' && caveats.length===1 && blocks[0].content.every(node=>node.type==='text')){
    omitBlockIndex=0;
  }

  const segments:DeliverySummarySegment[]=[];
  let pendingBlocks:TextViewBlock[]=[];
  const flushMarkdown=()=>{
    if(!pendingBlocks.length)return;
    segments.push({kind:'markdown',document:{blocks:pendingBlocks}});
    pendingBlocks=[];
  };

  for(let i=0;i<blocks.length;i++){
    if(i===omitBlockIndex)continue;
    const block=blocks[i];
    if(narrow && block.type==='table'){
      const records=transformTableToRecords(block);
      if(records.length>0){
        flushMarkdown();
        segments.push({kind:'records',records});
        continue;
      }
    }
    if(narrow && block.type!=='table'){
      pendingBlocks.push(...transformNestedTables(block));
    }else{
      pendingBlocks.push(block);
    }
  }
  flushMarkdown();

  if(doc.footnotes?.length){
    let lastMarkdownIdx=-1;
    for(let i=segments.length-1;i>=0;i--){
      if(segments[i].kind==='markdown'){lastMarkdownIdx=i;break;}
    }
    if(lastMarkdownIdx>=0){
      const target=segments[lastMarkdownIdx];
      if(target.kind==='markdown'){
        segments[lastMarkdownIdx]={kind:'markdown',document:{...target.document,footnotes:doc.footnotes}};
      }
    }else{
      segments.push({kind:'markdown',document:{blocks:[],footnotes:doc.footnotes}});
    }
  }

  return {lead,caveats,segments};
}

export function parseDeliverySummary(raw:string,narrow=true):StructuredDeliverySummary{
  const trimmed=raw.trim();
  if(!trimmed)return {lead:'',caveats:[],segments:[]};
  const doc=TextView.parse(trimmed,{math:false,html:false});
  return structureDeliveryDocument(doc,narrow);
}

function TaskDeliverySummary(p:{repo:RepoStore;onPreview?:OpenPreviewFn;raw:()=>string;compact:boolean;title:string;streaming:boolean}){
  const finalText=computed(()=>p.streaming?'':p.raw());
  const structured=computed(()=>parseDeliverySummary(finalText()));
  const hasTopSummary=computed(()=>!!structured().lead || structured().caveats.length>0);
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
  return <View testID="task-delivery-summary" class="gap-2" style={{minWidth:0}}>
    <View class="flex-row items-center justify-between gap-2">
      <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>{p.title}</Text>
      <Action variant="ghost" size="sm" compact touch={p.compact} leadingIcon="copy" label="复制原文"
        onPress={()=>void copyRaw()}/>
    </View>
    <View class="gap-3 border-t border-border/70 pt-3" style={{minWidth:0}}>
      <If when={p.streaming}>
        <ReportBody body={p.raw()} streaming styles={deliveryMarkdownStyles()} repo={p.repo} onPreview={p.onPreview}/>
      </If>
      <If when={!!structured().lead}>
        <Text testID="task-delivery-lead" class={`${typeClass.label} text-foreground`}
          style={{userSelect:'text'}}>
          {structured().lead}
        </Text>
      </If>
      <If when={structured().caveats.length>0}>
        <View testID="task-delivery-caveats" class="gap-2 pl-3 border-l-[2px] border-warning/70" style={{minWidth:0}}>
          <View class="flex-row items-center gap-2">
            <StatusDot tone="warning"/>
            <Text class={`${typeClass.caption} font-semibold text-warning`}>未验证与注意事项</Text>
          </View>
          <Each of={structured().caveats} key="index">{item=><Text class={`${typeClass.caption} text-foreground/90`}
            style={{userSelect:'text'}}>
            {item()}
          </Text>}</Each>
        </View>
      </If>
      <If when={structured().segments.length>0}>
        <View class={hasTopSummary()?'gap-3 border-t border-border/70 pt-3':'gap-3'} style={{minWidth:0}}>
          <Each of={structured().segments} key={(item,index)=>item.kind+':'+index}>{seg=>{
            const markdownDoc=()=>{const s=seg();return s.kind==='markdown'?s.document:null;};
            const tableRecords=()=>{const s=seg();return s.kind==='records'?s.records:null;};
            return <If when={markdownDoc()} else={
              <If when={tableRecords()}>{records=><View testID="task-delivery-records" style={{minWidth:0}}>
                <Each of={records()} key="index">{(record,idx)=><View
                  class={idx()>0?'border-t border-border/60 py-2 gap-1':'pb-2 gap-1'} style={{minWidth:0}}>
                  <Each of={record().fields} key="index">{field=><View class="flex-row items-start gap-3" style={{minWidth:0}}>
                    <If when={!!field().label}>
                      <Text class={`shrink-0 ${typeClass.caption} font-medium text-muted-foreground`}
                        style={{minWidth:60,maxWidth:104,numberOfLines:2,textOverflow:'ellipsis'}}>
                        {field().label}
                      </Text>
                    </If>
                    <Text class="flex-1 text-foreground" style={{...typeScale.label,fontWeight:400,minWidth:0,userSelect:'text'}}>
                      {field().value}
                    </Text>
                  </View>}</Each>
                </View>}</Each>
              </View>}</If>
            }>{doc=><ReportBody document={doc()} styles={deliveryMarkdownStyles()} repo={p.repo} onPreview={p.onPreview}/>}</If>;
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

function taskDurationMs(rows:TimelineRow[],isLive:boolean,now:()=>number):number{
  if(!rows.length)return 0;
  let sum=0;
  for(const row of rows)sum+=row.event.duration??0;
  const start=rows[0].at,end=rows[rows.length-1].at;
  if(isLive)return start>0?Math.max(sum,now()-start):sum;
  return end>start?Math.max(sum,end-start):sum;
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

function buildStepLines(rows:TimelineRow[]):BuildStep[]{
  const out:BuildStep[]=[];
  for(const {id,at,event:ev} of rows){
    const last=out.at(-1);
    const step={id,at,eventKind:ev.kind,status:ev.status,command:ev.command,exit:ev.exit,duration:ev.duration??undefined};
    if((ev.kind==='stage' || ev.kind==='delivery_reason') && ev.text){
      if(!last || last.text!==ev.text || last.duration!=null)out.push({...step,text:ev.text,kind:'stage'});
    }else if(ev.kind==='verification_phase' && ev.text){
      out.push({...step,text:ev.text,kind:'note'});
    }else if(ev.kind==='verification'){
      const failed=ev.status==='failed';
      let text=failed?'候选验证失败':ev.status==='passed'?'候选验证通过':ev.status==='unverified'?'候选尚未验证':'';
      if(!text)continue;
      if(last?.kind==='stage' && ((ev.status==='passed' && last.text==='候选合成完成')
        || (ev.status==='unverified' && last.text==='候选合成完成，尚未验证'))){
        text=last.text;
        out.pop();
      }
      out.push({...step,text,kind:'note',command:failed?ev.failedCommand || ev.command:ev.command,
        exit:failed && ev.exitCode!==undefined?ev.exitCode:ev.exit});
    }else if(ev.kind==='error' && ev.error){
      out.push({...step,text:ev.error,kind:'note'});
    }
  }
  return out;
}

type BuildStatus={label:string;tone:SemanticTone};

function buildStepStatus(step:BuildStep,active:boolean):BuildStatus{
  // 旧版 buildView 只有错误是无耗时的 note。
  if(step.eventKind==='error' || (!step.eventKind && step.kind==='note' && step.duration==null && !step.status && step.exit==null)){
    return {label:'异常',tone:'danger'};
  }
  if(step.status==='cancelled')return {label:'已取消',tone:'muted'};
  if(step.status==='failed' || (step.exit!=null && step.exit!==0))return {label:'验证失败',tone:'danger'};
  if(step.status==='unverified')return {label:'未验证',tone:'warning'};
  if(step.status==='passed')return {label:'验证通过',tone:'success'};
  if(step.kind==='stage'){
    if(step.text.startsWith('已跳过'))return {label:'已跳过',tone:'warning'};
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
  if(state==='building' || state==='delivering')return {label:state==='building'?'处理中':'交付中',tone:'primary'};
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
  const title=computed(()=>{
    const {text,command,kind}=step();
    return kind==='stage' && command && text==='正在验证候选：'+command?'正在验证候选':text;
  });
  const longText=computed(()=>title().length>48 || title().includes('\n'));
  const detailLabel=()=>longText()?'详情':step().command?'命令':'';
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
            <Button expanded={expanded()} selected={expanded()} hitSlop={operationRowHitSlop(24,4)}
              accessibilityLabel={(expanded()?'收起':'查看')+detailLabel()+' '+title().slice(0,48)}
              class={'flex-row items-center gap-1 rounded-md px-1 hover:bg-muted/60 active:bg-accent/65 '+focusRingClass}
              style={{minHeight:24,...pressTransition()}} activeStyle={pressScale()}
              onPress={()=>{hapticImpact('light');expanded.set(!expanded());}}>
              <Text class={`${typeClass.caption} text-lead-ink`}>{expanded()?'收起':detailLabel()}</Text>
              <Glyph name={expanded()?'chevronDown':'chevronRight'} size={11} tone="muted"/>
            </Button>
          </If>
        </View>
      </If>
      <If when={expanded()}>
        <View class="rounded-md bg-sidebar/55 px-2 py-1 gap-1" style={{minWidth:0}}>
          <If when={longText()}>
            <Text class={`${typeClass.caption} text-foreground`} style={{minWidth:0,userSelect:'text'}}>{title()}</Text>
          </If>
          <If when={step().command}>{command=>
            <Text class={`${typeClass.caption} text-foreground`} style={{...codeFont,minWidth:0,userSelect:'text'}}>{command()}</Text>
          }</If>
        </View>
      </If>
    </View>
  </View>;
}

function ProgressLine(p:{text:string;active?:boolean;failed?:boolean;note?:boolean}){
  return <View class="flex-row items-start gap-2" style={{minWidth:0}}>
    <View class="shrink-0 mt-1">
      <StatusDot tone={p.failed?'danger':p.active?'warning':'muted'}/>
    </View>
    <Text class={`flex-1 ${typeClass.caption} `+(p.failed?'text-destructive':p.active?'text-warning font-medium':p.note?'text-muted-foreground':'text-foreground')}
      style={{minWidth:0,userSelect:'text'}}>{p.text}</Text>
  </View>;
}

function DirectRollbackConflictAlert(p:{
  repo:RepoStore;taskId:string;conflicts:readonly string[];compact:boolean;mobileSurface?:boolean;radius?:number;
  testID:string;forceTestID:string;class:string;heading:string;cancelLabel:string;maxPaths?:number;
}){
  const pathText=()=>p.maxPaths && p.conflicts.length>p.maxPaths
    ? p.conflicts.slice(0,p.maxPaths).join('\n')+`\n… 等共 ${p.conflicts.length} 个文件`
    : p.conflicts.join('\n');
  const mobile=()=>!!p.mobileSurface || !platform.desktop;
  return <View testID={p.testID} class={`${p.class} px-3 py-2 gap-1`+(mobile()?'':' bg-destructive/10')}
    style={mobile()
      ? {...mobileMinimalCardSurface({tone:'danger',radius:p.radius??16}),minWidth:0}
      : {borderWidth:1,borderColor:color.tintDangerBorder,minWidth:0}}>
    <Text class={`${typeClass.caption} font-semibold text-destructive`}>{p.heading}</Text>
    <If when={p.conflicts.length>0}>
      <Text class={`${typeClass.micro} text-foreground/90`} style={{...codeFont,userSelect:'text'}}>{pathText()}</Text>
    </If>
    <View class="flex-row flex-wrap items-center gap-2 pt-1">
      <View testID={p.forceTestID}>
        <Action variant="danger" size="sm" compact touch={p.compact} label="强制回滚"
          disabled={p.repo.busy()}
          busy={p.repo.actionBusy('rollback-direct-task',p.repo.activeRepo(),p.repo.requirement(),p.taskId)}
          busyLabel="回滚中"
          onPress={()=>{hapticImpact('medium');void p.repo.rollbackDirectTask(p.taskId,{force:true,skipConfirm:true});}}/>
      </View>
      <Action variant="subtle" size="sm" compact touch={p.compact} label={p.cancelLabel}
        onPress={()=>p.repo.clearDirectRollbackConflict(p.taskId)}/>
    </View>
  </View>;
}

function DirectPromoteErrorAlert(p:{
  repo:RepoStore;title:string;conflicts:readonly string[];compact:boolean;mobileSurface?:boolean;radius?:number;
  testID:string;class:string;dismissLabel:string;
}){
  const mobile=()=>!!p.mobileSurface || !platform.desktop;
  return <View testID={p.testID} class={`${p.class} px-3 py-2 gap-1`+(mobile()?'':' bg-destructive/10')}
    style={mobile()
      ? {...mobileMinimalCardSurface({tone:'danger',radius:p.radius??16}),minWidth:0}
      : {borderWidth:1,borderColor:color.tintDangerBorder,minWidth:0}}>
    <Text class={`${typeClass.caption} font-semibold text-destructive`}>{p.title}</Text>
    <If when={p.conflicts.length>0}>
      <Text class={`${typeClass.micro} text-foreground/90`} style={{...codeFont,userSelect:'text'}}>
        {p.conflicts.join('\n')}
      </Text>
    </If>
    <View class="flex-row items-center pt-1">
      <Action variant="subtle" size="sm" compact touch={p.compact} label={p.dismissLabel}
        onPress={()=>p.repo.clearDirectPromoteError()}/>
    </View>
  </View>;
}

function TaskListRow(p:{repo:RepoStore;task:()=>TaskRow;now:()=>number;compact:boolean;mobileGlass?:boolean;mixedWorkspace:()=>boolean;muted?:boolean}){
  const r=p.repo,t=p.task;
  const spec=computed(()=>getTaskSpec(t()));
  const view=()=>t().view;
  const directSafety=()=>view()?.directSafety??null;
  const events=computed(()=>view()!==undefined ? [] as TimelineRow[] : taskEventsFor(r,t()));
  const active=()=>isTaskActive(t().state);
  const sleeping=()=>isTaskSleeping(t().state);
  const sleepSummary=computed(()=>formatTaskSleepSummary(t()));
  const unreadMentions=()=>view()?.unreadMentions??0;
  const canWake=computed(()=>!p.muted && !r.readOnly() && canWakeSleepingTask(t(),r.selectedRequirement()));
  const canRollback=computed(()=>!p.muted && !r.readOnly() && canRollbackDirectTask(t(),r.selectedRequirement()));
  const canPromote=computed(()=>!p.muted && !r.readOnly() && canPromoteDirectTask(t(),r.selectedRequirement()));
  const rollbackConflict=computed(()=>r.directRollbackConflict(t().id));
  const failed=()=>['failed','inspect','resume_failed'].includes(t().state);
  const isLive=()=>t().state==='running';
  const duration=computed(()=>{
    const v=view();
    if(v!==undefined){
      if(isLive())return v.startedAt>0?Math.max(v.durationSum,p.now()-v.startedAt):v.durationSum;
      return v.endedAt>v.startedAt?Math.max(v.durationSum,v.endedAt-v.startedAt):v.durationSum;
    }
    return taskDurationMs(events(),isLive(),p.now);
  });
  const fileCount=computed(()=>{
    const v=view();
    if(v!==undefined)return v.changedFiles.length;
    return taskChangedFiles(events()).length;
  });

  const openDetail=()=>r.openInspector({kind:'tasks',task:t().id},{push:true});
  const targetTask=()=>{
    if(r.readOnly() || !t().enabled || r.draftTask()?.id===t().id)return;
    r.selectDraftTask(t());
    if(p.compact)r.closeInspector();
  };
  return <View class="gap-1">
    <View class="flex-row items-center gap-1">
      <TaskStatusHint task={t()} title={spec().title} muted={p.muted}/>
      <View role="button" focusable testID={'inspector-task-'+t().id}
        accessibilityLabel={'查看任务 '+spec().title}
        accessibilityHint={sleepSummary() || taskStage(t())}
        onPress={openDetail} onLongPress={targetTask}
        class={'flex-1 flex-row items-center px-3 py-1 rounded-[10px] bg-transparent hover:bg-muted/65 active:bg-accent/70 '+focusRingClass}
        activeStyle={pressScale()}
        style={{minWidth:0,minHeight:mobileTouchSize()??44,...pressTransition()}}>
        <View class="flex-1" style={{minWidth:0}}>
          <Text
            class={p.muted?'text-muted-foreground':'text-foreground'}
            style={{...typeScale.label,fontWeight:p.muted?400:(active() || failed())?600:500,minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
            {spec().title}
          </Text>
          <View class="flex-row flex-wrap items-center gap-x-2 gap-y-1">
            <TaskWorkspaceBadge workspace={spec().workspace} mixed={p.mixedWorkspace()} testID={'inspector-task-workspace-'+t().id}/>
            <If when={!!directSafety()?.rolledBack}>
              <View testID={'inspector-task-direct-rolledback-'+t().id} class="shrink-0 px-2 rounded bg-muted/80">
                <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>已回滚</Text>
              </View>
            </If>
            <If when={!directSafety()?.rolledBack && !!directSafety()?.promoted}>
              <View testID={'inspector-task-direct-promoted-'+t().id} class="shrink-0 px-2 rounded bg-success/12">
                <Text class={`${typeClass.micro} font-medium text-success`}>已转入候选</Text>
              </View>
            </If>
            <Text class={`${typeClass.caption} `+(p.muted?'text-muted-foreground font-normal':stageToneClass(t().state))}
              style={{minWidth:0,flexShrink:1,maxWidth:'100%'}}>
              {taskStage(t())}
            </Text>
            <If when={unreadMentions()>0}>
              <View testID={'inspector-task-unread-'+t().id} class="shrink-0 px-2 rounded bg-action-soft">
                <Text class={`${typeClass.micro} font-medium text-action-soft-foreground`} style={tabular}>
                  {'@提及 '+unreadMentions()}
                </Text>
              </View>
            </If>
            <If when={duration()>0 || isLive()}>
              <Text class={captionClass} style={tabular}>{formatDuration(duration(),isLive())}</Text>
            </If>
            <If when={fileCount()>0}>
              <Text class={captionClass} style={tabular}>{fileCount()+' 个文件'}</Text>
            </If>
          </View>
          <If when={sleeping() && !!sleepSummary()}>
            <Text testID={'inspector-task-sleep-'+t().id} class={`${typeClass.micro} text-muted-foreground pt-0.5`}
              style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
              {sleepSummary()}
            </Text>
          </If>
        </View>
      </View>
      <If when={canWake()}>
        <View testID={'inspector-wake-task-'+t().id} class="shrink-0">
          <Action variant="tonal" size="sm" compact touch={p.compact} label="唤醒"
            busy={r.actionBusy('wake-task',r.activeRepo(),r.requirement(),t().id)}
            busyLabel="唤醒中"
            onPress={()=>void r.wakeTask(t().id)}/>
        </View>
      </If>
    </View>
    <If when={canRollback() || canPromote()}>
      <View testID={'inspector-direct-actions-'+t().id} class="flex-row flex-wrap items-center gap-2 pl-9 pr-2 pb-1">
        <If when={canPromote()}>
          <View testID={'inspector-promote-direct-'+t().id}>
            <Action variant="tonal" size="sm" compact touch={p.compact} label="转入候选"
              disabled={r.busy()}
              busy={r.actionBusy('promote-direct',r.activeRepo(),r.requirement(),t().id)}
              busyLabel="转正中"
              onPress={()=>{hapticImpact('light');void r.promoteDirectTasks({task:t().id});}}/>
          </View>
        </If>
        <If when={canRollback()}>
          <View testID={'inspector-rollback-direct-'+t().id}>
            <Action variant="danger-chip" size="sm" compact touch={p.compact} label="回滚直改"
              disabled={r.busy()}
              busy={r.actionBusy('rollback-direct-task',r.activeRepo(),r.requirement(),t().id)}
              busyLabel="回滚中"
              onPress={()=>{hapticImpact('medium');void r.rollbackDirectTask(t().id);}}/>
          </View>
        </If>
      </View>
    </If>
    <If when={rollbackConflict()}>{conflict=><DirectRollbackConflictAlert repo={r} taskId={t().id}
      conflicts={conflict().conflicts} compact={p.compact} mobileSurface={p.mobileGlass}
      testID={'inspector-direct-conflict-'+t().id} forceTestID={'inspector-force-rollback-direct-'+t().id}
      class="ml-9 mr-2 mb-1 rounded-[10px]"
      heading={'检测到 '+conflict().conflicts.length+' 个文件存在二次修改冲突'}
      cancelLabel="取消" maxPaths={4}/>}</If>
  </View>;
}

function mobileGlassScrollStyle(p:{mobileGlass?:boolean;topInset?:()=>number;bottomInset?:()=>number}){
  return p.mobileGlass?{paddingTop:(p.topInset?.()??0)+space.sm,paddingBottom:(p.bottomInset?.()??0)+space.lg}:undefined;
}

function TaskDetailView(p:{repo:RepoStore;task:()=>TaskRow;docked:boolean;now:()=>number;mixedWorkspace:()=>boolean;mobileGlass?:boolean;topInset?:()=>number;bottomInset?:()=>number;onOpenPreview?:OpenPreviewFn}){
  const r=p.repo,t=p.task,compact=()=>!p.docked;
  const taskId=computed(()=>t().id);
  const showProgress=linkedSignal(()=>{void r.requirement();void taskId();return false;});
  const showCmds=linkedSignal(()=>{void r.requirement();void taskId();return false;});
  const cmdFilterOverride=linkedSignal<OperationFilterMode|null>(()=>{void r.requirement();void taskId();return null;});
  const expandedGroups=linkedSignal(()=>{void r.requirement();void taskId();return new Set<string>();});
  const expandedDetails=linkedSignal(()=>{void r.requirement();void taskId();return new Set<string>();});
  const expandedOutputs=linkedSignal(()=>{void r.requirement();void taskId();return new Set<string>();});
  const showAllEntries=linkedSignal(()=>{void r.requirement();void taskId();return false;});
  const cmdGroupToggled=linkedSignal(()=>{void r.requirement();void taskId();return false;});
  const detailUserToggled=linkedSignal(()=>{void r.requirement();void taskId();return false;});
  const detailOpacity=createAnimatedValue(1);
  const detailShift=createAnimatedValue(0);
  let lastDetailReq=untracked(()=>r.requirement());
  let detailDirty=false;
  let detailDisposed=false;
  cleanup(()=>{detailDisposed=true;});
  effect(()=>{
    const reqId=r.requirement();
    taskId();
    const switchedSession=reqId!==lastDetailReq;
    lastDetailReq=reqId;
    if(reduceMotion() || switchedSession){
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
        Animated.timing(detailOpacity,{toValue:1,duration:150,easing:'easeOut'}),
        Animated.spring(detailShift,{toValue:0,...spring.snappy})
      ]);
      void anim.start();
    });
    return ()=>{active=false;anim?.stop();};
  });

  const spec=computed(()=>getTaskSpec(t()));
  const view=()=>t().view;
  const events=computed(()=>view()!==undefined ? [] as TimelineRow[] : taskEventsFor(r,t()));
  const active=()=>isTaskActive(t().state);
  const sleeping=()=>isTaskSleeping(t().state);
  const sleepInfo=computed(()=>sleeping()?(view()?.sleep??null):null);
  const waitingOnUser=computed(()=>(sleepInfo()?.waitFor??[]).some(key=>key.toLowerCase()==='user'));
  const unreadMentions=()=>view()?.unreadMentions??0;
  const canWake=computed(()=>!r.readOnly() && canWakeSleepingTask(t(),r.selectedRequirement()));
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
  const failure=computed(()=>{
    if(t().error || t().state!=='failed')return t().error;
    return events().findLast(row=>row.event.kind==='error' && !!row.event.error)?.event.error;
  });
  const summary=computed(()=>taskSummary(t(),events));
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
    const rows=v?.activity??Array.from(items.values());
    return summary()?rows.filter(row=>row.kind!=='final_answer'):rows;
  });
  const changedFiles=computed(()=>{
    const v=view();
    if(v!==undefined)return v.changedFiles;
    return taskChangedFiles(events());
  });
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
  function toggleOutput(key:string){
    const next=new Set(expandedOutputs());
    if(!next.delete(key))next.add(key);
    expandedOutputs.set(next);
  }
  function toggleDetail(key:string){
    const next=new Set(expandedDetails());
    if(!next.delete(key))next.add(key);
    expandedDetails.set(next);
  }
  function toggleGroup(key:string){
    batch(()=>{
      cmdGroupToggled.set(true);
      const next=new Set(expandedGroups());
      if(!next.delete(key))next.add(key);
      expandedGroups.set(next);
    });
  }
  const operationSummary=computed(()=>summarizeTaskOperations(commands()));
  const cmdFilter=computed<OperationFilterMode>(()=>{
    const sum=operationSummary();
    return sum.hasFilterToggle ? cmdFilterOverride()??sum.defaultFilter : 'all';
  });
  const operationWindow=computed(()=>{
    const sum=operationSummary();
    const attention=cmdFilter()==='attention';
    return sliceOperationEntries(attention?sum.attentionEntries:sum.allEntries,attention || showAllEntries());
  });
  const filterButtonHeight=()=>compact()?(mobileTouchSize()?28:24):24;
  const filterButtonHitSlop=()=>compact()?operationRowHitSlop(filterButtonHeight(),2):undefined;
  const cmdsHeaderLabel=()=>{
    const sum=operationSummary();
    const parts:string[]=[(showCmds()?'收起':'展开')+'操作记录','共 '+sum.totalCount+' 项'];
    if(sum.issueCount>0)parts.push(sum.issueCount+' 项异常');
    if(sum.runningCount>0)parts.push(sum.runningCount>1?sum.runningCount+' 项运行中':'运行中');
    return parts.join('，');
  };
  const workspaceMode=computed(()=>taskWorkspace(spec().workspace));
  const directSafety=()=>view()?.directSafety??null;
  const dirtyEntries=computed(()=>parseWorkspaceChanges(r.repo()));
  const taskDirtyPaths=computed(()=>{
    const safety=directSafety();
    const actualScopes=[
      ...(safety?.paths??[]),
      ...changedFiles().map(f=>f.repoPath || f.path)
    ].filter(Boolean);
    const scopes=actualScopes.length>0
      ? actualScopes
      : (safety && safety.changedCount>0?spec().paths:[]);
    return matchWorkspacePaths(dirtyEntries(),scopes);
  });
  const canCommitDirect=computed(()=>{
    const safety=directSafety();
    return !!t().enabled
      && isTaskComplete(t().state)
      && !r.readOnly()
      && !r.disconnected()
      && !!safety
      && !safety.rolledBack
      && safety.changedCount>0
      && taskDirtyPaths().length>0;
  });
  const canRollbackDirect=computed(()=>!r.readOnly() && canRollbackDirectTask(t(),r.selectedRequirement()));
  const canPromoteDirect=computed(()=>!r.readOnly() && canPromoteDirectTask(t(),r.selectedRequirement()));
  const directConflict=computed(()=>r.directRollbackConflict(t().id));
  const promoteError=computed(()=>{
    const err=r.directPromoteError();
    if(!err)return null;
    return !err.task || err.task===t().id?err:null;
  });
  const showWorkspaceBadge=computed(()=>shouldShowWorkspaceBadge(spec().workspace,p.mixedWorkspace()));
  const canViewDiff=()=>isTaskDiffable(t());
  const showStopIcon=()=>r.mobile && compact() && !!t().enabled && active();
  const replacedBadge=()=>!t().enabled && taskStage(t())!=='已替换';
  const mobileSurface=()=>!!p.mobileGlass || !platform.desktop;

  return <View class="flex-1" style={{minHeight:0,...(reduceMotion()?{}:{opacity:detailOpacity,transform:[{translateX:detailShift}]})}}>
    <If when={p.docked}>
      <View class={`flex-row items-center justify-between gap-2 ${layoutSpace.rowPad} bg-sidebar/40 border-b border-border/60`} style={{minHeight:38}}>
        <Button accessibilityLabel="返回任务列表" onPress={()=>r.openInspector({kind:'tasks'})}
          class={'shrink-0 flex-row items-center gap-1 px-2 py-1 rounded-[7px] hover:bg-muted/75 active:bg-accent '+focusRingClass}
          activeStyle={pressScale()}
          style={{minHeight:28,marginLeft:-space.sm,...pressTransition()}}>
          <Glyph name="back" size={14} tone="muted"/>
          <Text class={`${typeClass.caption} font-medium text-foreground`}>任务列表</Text>
        </Button>
        <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
          <TaskStatusHint task={t()} title={spec().title} current detail/>
          <If when={canViewDiff()}>
            <IconButton size="sm" compact icon="fileDiff" label="查看改动"
              onPress={()=>r.openInspector({kind:'diff',task:t().id},{push:true})}/>
          </If>
        </View>
      </View>
    </If>

    <AppScroll class="flex-1">
      <View class={`${layoutSpace.cardPad} ${layoutSpace.sectionGapMobile}`} style={mobileGlassScrollStyle(p)}>
        <View class="gap-2">
          <Text class={`${typeClass.title} text-foreground`}
            style={{userSelect:'text'}}>
            {spec().title}
          </Text>
          <If when={compact()} else={
            <If when={showWorkspaceBadge() || replacedBadge() || duration()>0 || isLive() || changedFiles().length>0 || !!contextUsage()}>
              <View class="flex-row flex-wrap items-center gap-x-2 gap-y-1">
                <TaskWorkspaceBadge workspace={spec().workspace} mixed={p.mixedWorkspace()} testID="task-detail-workspace-badge"/>
                <If when={replacedBadge()}>
                  <View class="px-2 rounded bg-muted">
                    <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>已替换</Text>
                  </View>
                </If>
                <If when={duration()>0 || isLive()}>
                  <Text class={captionClass} style={tabular}>{formatDuration(duration(),isLive())}</Text>
                </If>
                <If when={changedFiles().length>0}>
                  <Text class={captionClass} style={tabular}>{changedFiles().length+' 个文件'}</Text>
                </If>
                <If when={contextUsage()}>
                  {usage=><Text testID="task-context-usage" class={captionClass} style={tabular}>{formatContextUsage(usage())}</Text>}
                </If>
              </View>
            </If>
          }>
            <View class="flex-row flex-wrap items-center justify-between gap-2">
              <View class="flex-row flex-wrap items-center gap-x-2 gap-y-1 flex-1" style={{minWidth:0}}>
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
                <If when={contextUsage()}>
                  {usage=><Text testID="task-context-usage" class={captionClass} style={tabular}>{formatContextUsage(usage())}</Text>}
                </If>
              </View>
              <If when={canViewDiff() || showStopIcon()}>
                <View class="shrink-0 flex-row items-center gap-3">
                  <If when={canViewDiff()}>
                    <IconButton size="sm" compact touch icon="fileDiff" label="查看改动"
                      onPress={()=>r.openInspector({kind:'diff',task:t().id},{push:true})}/>
                  </If>
                  <If when={showStopIcon()}>
                    <CoordinatorAction repo={r} action="stop-task" task={t().id} variant="danger"
                      iconOnly icon="stop" compact touch label="停止此任务"/>
                  </If>
                </View>
              </If>
            </View>
          </If>
        </View>

        <If when={workspaceMode()==='readonly' || workspaceMode()==='direct'}>
          <View testID="task-workspace-hint"
            class={`${layoutSpace.rowPad} flex-row items-start gap-2 `+(mobileSurface()
              ? ''
              : workspaceMode()==='direct'
                ? 'rounded-[10px] bg-warning/10'
                : 'rounded-[10px] bg-sidebar/55 border border-border/70')}
            style={mobileSurface()
              ? (workspaceMode()==='direct'
                ? {...mobileMinimalCardSurface({tone:'muted',radius:14}),backgroundColor:color.tintWarning,borderWidth:1,borderColor:color.tintWarningBorder}
                : mobileMinimalCardSurface({tone:'muted',radius:14}))
              : (workspaceMode()==='direct'
                ? {borderWidth:1,borderColor:color.tintWarningBorder}
                : undefined)}>
            <View class="shrink-0 mt-1">
              <StatusDot tone={workspaceMode()==='direct'?'warning':'muted'}/>
            </View>
            <Text class={`flex-1 ${typeClass.caption} `+(workspaceMode()==='direct'?'text-foreground/90':'text-muted-foreground')}
              style={{minWidth:0,userSelect:'text'}}>
              {workspaceMode()==='readonly'
                ? (active()
                  ? '只读任务在当前目录运行，不会修改仓库文件。'
                  : '只读任务在当前目录运行，不产生代码改动或候选提交。')
                : (active()
                  ? '主工作区任务直接修改当前目录，不经过候选合并。'
                  : canViewDiff()
                    ? '改动已写入当前工作区，可点击右上角查看改动。'
                    : '改动已写入当前工作区，无需候选合并。')}
            </Text>
          </View>
        </If>

        <If when={workspaceMode()==='direct'?directSafety():null}>{safety=><View testID="task-direct-safety-card"
          class={`${layoutSpace.rowPad} gap-2 `+(mobileSurface()?'':'rounded-[10px] bg-sidebar/55 border border-border/70')}
          style={mobileSurface()?mobileMinimalCardSurface({tone:'muted',radius:14}):undefined}>
          <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
            <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
              <StatusDot tone={safety().rolledBack?'muted':safety().promoted?'success':'warning'}/>
              <Text class={`flex-1 ${typeClass.caption} font-semibold text-foreground`} style={{minWidth:0}}>
                {safety().rolledBack
                  ? '直改已回滚'
                  : safety().promoted
                    ? '直改已转入候选'
                    : '主工作区直改安全网'}
              </Text>
            </View>
            <If when={safety().changedCount>0}>
              <Text class={captionClass} style={tabular}>{safety().changedCount+' 个文件'}</Text>
            </If>
          </View>
          <Text class={`${typeClass.caption} text-muted-foreground`} style={{userSelect:'text'}}>
            {safety().rolledBack
              ? `已按任务范围恢复 ${safety().changedCount} 个文件，不影响其余未提交改动。`
              : safety().promoted
                ? (canRollbackDirect()
                  ? '改动已转入候选审查。如需清理主工作区，仍可回滚直改。'
                  : '改动已转入隔离候选工作区进行验证与审查。')
                : safety().changedCount>0
                  ? (canCommitDirect()
                    ? '可直接提交改动、按任务范围回滚，或转入候选验证与审查。'
                    : '可按任务范围回滚直改，或转入候选验证与审查。')
                  : '本次任务未产生可回滚或转入候选的文件改动。'}
          </Text>
          <If when={(safety().paths?.length??0)>0}>
            <Text class={`${typeClass.micro} text-muted-foreground`} style={{...codeFont,userSelect:'text'}}>
              {safety().paths!.slice(0,4).join('、')+(safety().paths!.length>4?` 等 ${safety().paths!.length} 个路径`:'')}
            </Text>
          </If>
          <If when={canCommitDirect() || canPromoteDirect() || canRollbackDirect()}>
            <View class="flex-row flex-wrap items-center gap-2 pt-1">
              <If when={canCommitDirect()}>
                <View testID="task-detail-commit-direct">
                  <Action variant={canPromoteDirect()?'tonal':'primary'} size="sm" compact touch={compact()} label="提交改动"
                    disabled={r.busy() || r.repoBusy()}
                    busy={r.actionBusy('commit-workspace')}
                    busyLabel="提交中"
                    onPress={()=>{
                      const matched=taskDirtyPaths();
                      if(!matched.length)return;
                      hapticImpact('light');
                      r.openCommitWorkspaceDialog({
                        initialMessage:spec().title.trim() || undefined,
                        initialPaths:matched
                      });
                    }}/>
                </View>
              </If>
              <If when={canPromoteDirect()}>
                <View testID="task-detail-promote-direct">
                  <Action variant="primary" size="sm" compact touch={compact()} label="转入候选"
                    disabled={r.busy()}
                    busy={r.actionBusy('promote-direct',r.activeRepo(),r.requirement(),t().id)}
                    busyLabel="转正中"
                    onPress={()=>{hapticImpact('light');void r.promoteDirectTasks({task:t().id});}}/>
                </View>
              </If>
              <If when={canRollbackDirect()}>
                <View testID="task-detail-rollback-direct">
                  <Action variant="danger" size="sm" compact touch={compact()} label="回滚直改"
                    disabled={r.busy()}
                    busy={r.actionBusy('rollback-direct-task',r.activeRepo(),r.requirement(),t().id)}
                    busyLabel="回滚中"
                    onPress={()=>{hapticImpact('medium');void r.rollbackDirectTask(t().id);}}/>
                </View>
              </If>
            </View>
          </If>
          <If when={directConflict()}>{conflict=><DirectRollbackConflictAlert repo={r} taskId={t().id}
            conflicts={conflict().conflicts} compact={compact()} mobileSurface={p.mobileGlass} radius={14}
            testID="task-detail-direct-conflict" forceTestID="task-detail-force-rollback-direct"
            class="rounded-lg"
            heading={'检测到 '+conflict().conflicts.length+' 个文件在直改后被再次修改'}
            cancelLabel="保留本地改动"/>}</If>
          <If when={promoteError()}>{err=><DirectPromoteErrorAlert repo={r} title={err().title}
            conflicts={err().conflicts} compact={compact()} mobileSurface={p.mobileGlass} radius={14}
            testID="task-detail-direct-promote-error" class="rounded-lg" dismissLabel="关闭提示"/>}</If>
        </View>}</If>

        <If when={sleeping()}>
          <View testID="task-sleep-card"
            class={`${layoutSpace.rowPad} gap-2 `+(mobileSurface()
              ? ''
              : waitingOnUser()
                ? 'rounded-[10px] bg-warning/10'
                : 'rounded-[10px] bg-action-soft/45')}
            style={mobileSurface()
              ? (waitingOnUser()
                ? {...mobileMinimalCardSurface({tone:'muted',radius:16}),backgroundColor:color.tintWarning,borderWidth:1,borderColor:color.tintWarningBorder}
                : mobileMinimalCardSurface({tone:'default',radius:16}))
              : (waitingOnUser()
                ? {borderWidth:1,borderColor:color.tintWarningBorder}
                : {borderWidth:1,borderColor:color.tintAccentBorder})}>
            <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
              <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
                <View class="shrink-0">
                  <StatusDot tone={waitingOnUser()?'warning':'lead'} activity="waiting"/>
                </View>
                <Text class={`flex-1 ${typeClass.caption} font-semibold `+(waitingOnUser()?'text-warning':'text-lead-ink')} style={{minWidth:0}}>
                  {waitingOnUser()?'休眠中 · 等待你回应':'休眠等待中'}
                </Text>
              </View>
              <If when={unreadMentions()>0}>
                <View class="shrink-0 px-2 rounded bg-action-soft">
                  <Text class={`${typeClass.micro} font-medium text-action-soft-foreground`} style={tabular}>
                    {'未读 @提及 '+unreadMentions()}
                  </Text>
                </View>
              </If>
            </View>
            <Text testID="task-sleep-reason" class={`${typeClass.caption} text-foreground/90`} style={{userSelect:'text'}}>
              {sleepInfo()?.reason?.trim() || '任务已释放执行槽位，等待公告板协作消息或人工唤醒。'}
            </Text>
            <If when={(sleepInfo()?.waitFor.length??0)>0 || (sleepInfo()?.sincePostId??0)>0}>
              <View class="flex-row flex-wrap items-center gap-1" style={{minWidth:0}}>
                <Each of={sleepInfo()?.waitFor??[]} key={(item,idx)=>item+':'+idx}>{target=>
                  <View class={'px-2 rounded-full '+(target().toLowerCase()==='user'?'bg-warning/15':'bg-muted/80')}>
                    <Text class={`${typeClass.micro} font-medium `+(target().toLowerCase()==='user'?'text-warning':'text-foreground')} style={codeFont}>
                      {formatBoardMentionKey(target())}
                    </Text>
                  </View>
                }</Each>
                <If when={(sleepInfo()?.sincePostId??0)>0}>
                  <Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>
                    {'· 水位线 #'+sleepInfo()!.sincePostId}
                  </Text>
                </If>
              </View>
            </If>
            <View class="flex-row flex-wrap items-center gap-2 pt-1">
              <If when={canWake()}>
                <Action variant="primary" size="sm" compact touch={compact()} label="唤醒任务"
                  busy={r.actionBusy('wake-task',r.activeRepo(),r.requirement(),t().id)}
                  busyLabel="正在唤醒"
                  onPress={()=>void r.wakeTask(t().id)}/>
              </If>
              <Action variant="secondary" size="sm" compact touch={compact()} label="查看公告板"
                onPress={()=>r.openBoardInspector(sleepInfo()?.sincePostId)}/>
            </View>
          </View>
        </If>

        <If when={!sleeping() && unreadMentions()>0}>
          <View testID="task-unread-mentions-hint"
            class={`${layoutSpace.rowPad} flex-row items-center justify-between gap-2 `+(mobileSurface()?'':'rounded-[10px] bg-sidebar/55 border border-border/70')}
            style={mobileSurface()?mobileMinimalCardSurface({tone:'muted',radius:14}):undefined}>
            <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
              <StatusDot tone="lead"/>
              <Text class={`flex-1 ${typeClass.caption} text-foreground`} style={tabular}>
                {'公告板有 '+unreadMentions()+' 条未读 @提及'}
              </Text>
            </View>
            <Action variant="subtle" size="sm" compact touch={compact()} label="查看公告板"
              onPress={()=>r.openBoardInspector()}/>
          </View>
        </If>

        <If when={failure()}>{e=><View class={`${layoutSpace.rowPad} gap-1 `+(mobileSurface()?'':'rounded-[10px] bg-destructive/10')}
          style={mobileSurface()?mobileMinimalCardSurface({tone:'danger',radius:16}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
          <View class="flex-row items-center gap-2">
            <StatusDot tone="danger"/>
            <Text class={`${typeClass.caption} font-semibold text-destructive`}>执行异常</Text>
          </View>
          <If when={stages().at(-1)!==taskStage(t()) && stages().at(-1)}>{stage=><Text class={`${typeClass.caption} font-medium text-foreground`}
            style={{userSelect:'text'}}>{'最后执行阶段：'+stage()}</Text>}</If>
          <Text class={`${typeClass.caption} text-destructive`} style={{userSelect:'text'}}>{e()}</Text>
        </View>}</If>

        <If when={!showStopIcon()}>
          <TaskActions repo={r} task={t()} touch={compact()} detail/>
        </If>

        <If when={stages().length>1 || (stages().length===1 && stages()[0]!==taskStage(t()))}>
          <View testID="task-stages" class="gap-2" style={{minWidth:0}}>
            <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>执行阶段</Text>
            <Each of={stages()} key="index">{(st,idx)=><ProgressLine text={st()}
              active={isLive() && idx()===stages().length-1 && st()===t().stage}/>}</Each>
          </View>
        </If>

        <Each of={activity()} key="index">{row=><View class="gap-1" style={{minWidth:0}}>
          <Text class={`${typeClass.micro} font-medium `+(row().kind==='warning'?'text-destructive':'text-muted-foreground')}>
            {activityTitle(row().kind)}
          </Text>
          <Text class="text-foreground" style={{...typeScale.label,fontWeight:400,userSelect:'text'}}>{row().label}</Text>
        </View>}</Each>

        <If when={!!summary()} else={
          <If when={active() && !!latestReasoning()}>
            <View class="gap-1">
              <Button accessibilityLabel={(showProgress()?'收起':'展开')+'当前进展'} expanded={showProgress()} selected={showProgress()}
                onPress={()=>{batch(()=>{detailUserToggled.set(true);showProgress.set(!showProgress());});}}
                class={'flex-row items-center justify-between gap-2 p-2 rounded-lg hover:bg-muted/60 active:bg-accent/65 '+focusRingClass}
                style={{marginHorizontal:-space.sm,minHeight:compact()?(mobileTouchSize()??44):32,...pressTransition()}}>
                <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>当前进展</Text>
                <View class="shrink-0" style={{transform:[{rotate:showProgress()?'180deg':'0deg'}],transitionProperty:'transform',
                  transitionDuration:reduceMotion()?0:motion.reveal,transitionTimingFunction:easeOutCurve}}>
                  <Glyph name="chevronDown" size={12} tone="muted"/>
                </View>
              </Button>
              <Collapsible open={showProgress()} reveal={!reduceMotion() && detailUserToggled()} revealSpring={spring.fluid} content={
                <View style={{minWidth:0}}>
                  <Text class={captionClass} style={{userSelect:'text'}}>{latestReasoning()}</Text>
                </View>
              }/>
            </View>
          </If>
        }>
          <TaskDeliverySummary repo={r} onPreview={p.onOpenPreview} raw={summary} streaming={isLive()} compact={compact()} title="交付说明"/>
        </If>

        <If when={changedFiles().length>0}>
          <View class="gap-1">
            <Text class={`${typeClass.micro} font-medium text-muted-foreground`} style={tabular}>{'改动文件 ('+changedFiles().length+')'}</Text>
            <View class="gap-1" style={{marginHorizontal:-space.sm}}>
              <Each of={changedFiles()} key={f=>f.path}>{f=>{
                const targetFile=()=>f().repoPath;
                const parts=computed(()=>splitPathParts(targetFile()),{equals:(a,b)=>a===b || (!!a && !!b && a.name===b.name && a.dir===b.dir)});
                const meta=computed(()=>fileKindMeta(f().kind),{equals:(a,b)=>a===b || (!!a && !!b && a.label===b.label && a.cls===b.cls)});
                return <Button accessibilityLabel={'查看文件改动 '+targetFile()}
                  disabled={!canViewDiff()}
                  onPress={()=>{if(canViewDiff())r.openInspector({kind:'diff',task:t().id,file:targetFile()},{push:true});}}
                  class={'flex-row items-center gap-2 p-2 rounded-lg bg-transparent hover:bg-muted/65 active:bg-accent/70 '+focusRingClass}
                  activeStyle={pressScale()}
                  style={{minWidth:0,minHeight:compact()?(mobileTouchSize()??44):32,...pressTransition()}}>
                  <View class="shrink-0"><Glyph name="file" size={12} tone="muted"/></View>
                  <If when={compact()} else={
                    <>
                      <Text class={`${typeClass.caption} text-foreground`} style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{parts().name}</Text>
                      <If when={!!parts().dir}>
                        <Text class={`flex-1 ${captionClass}`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{parts().dir}</Text>
                      </If>
                      <If when={!parts().dir}><View class="flex-1"/></If>
                    </>
                  }>
                    <View class="flex-1 gap-1" style={{minWidth:0}}>
                      <Text class={`${typeClass.label} text-foreground`} style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{parts().name}</Text>
                      <If when={!!parts().dir}>
                        <Text class={`${typeClass.micro} text-muted-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{parts().dir}</Text>
                      </If>
                    </View>
                  </If>
                  <Text class={`shrink-0 ${typeClass.caption} font-medium ${meta().cls}`}>{meta().label}</Text>
                </Button>;
              }}</Each>
            </View>
          </View>
        </If>

        <If when={operationSummary().totalCount>0}>
          <View class="gap-2">
            <Button testID="task-operations-toggle" accessibilityLabel={cmdsHeaderLabel()} expanded={showCmds()} selected={showCmds()}
              onPress={()=>{hapticImpact('light');batch(()=>{detailUserToggled.set(true);showCmds.set(!showCmds());});}}
              class={'flex-row items-center justify-between gap-2 p-2 rounded-lg hover:bg-muted/60 active:bg-accent/65 '+focusRingClass}
              activeStyle={pressScale()}
              style={{marginHorizontal:-space.sm,minHeight:compact()?(mobileTouchSize()??44):32,...pressTransition()}}>
              <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0,flexShrink:1}}>
                <Text class={captionClass} style={tabular}>{'操作记录 ('+operationSummary().totalCount+')'}</Text>
                <If when={operationSummary().issueCount>0}>
                  <Text class={`${typeClass.caption} text-destructive font-medium`} style={tabular}>
                    {operationSummary().issueCount+' 项异常'}
                  </Text>
                </If>
                <If when={operationSummary().runningCount>0}>
                  <View class="flex-row items-center gap-1">
                    <StatusDot tone="primary" activity={isLive()?'running':'static'}/>
                    <Text class={`${typeClass.caption} text-primary font-medium`} style={tabular}>
                      {operationSummary().runningCount>1?operationSummary().runningCount+' 项运行中':'运行中'}
                    </Text>
                  </View>
                </If>
              </View>
              <View class="shrink-0" style={{transform:[{rotate:showCmds()?'180deg':'0deg'}],transitionProperty:'transform',
                transitionDuration:reduceMotion()?0:motion.reveal,transitionTimingFunction:easeOutCurve}}>
                <Glyph name="chevronDown" size={12} tone="muted"/>
              </View>
            </Button>
            <Collapsible open={showCmds()} reveal={!reduceMotion() && detailUserToggled()} revealSpring={spring.fluid} content={
              <View style={{minWidth:0}}>
                <View testID="task-operations-panel"
                  class={(mobileSurface()?'p-3':'rounded-[10px] bg-sidebar/55 border border-border/70 p-2')+' gap-2'}
                  style={mobileSurface()?mobileMinimalCardSurface({tone:'muted',radius:14}):undefined}>
                  <If when={!!operationSummary().breakdownText || operationSummary().hasFilterToggle}>
                    <View class="flex-row flex-wrap items-center justify-between gap-2 pb-2 border-b border-border/60" style={{minWidth:0}}>
                      <Text testID="task-operations-breakdown" class={`${typeClass.micro} text-muted-foreground`}
                        style={{...tabular,minWidth:0,flexShrink:1}}>
                        {operationSummary().breakdownText}
                      </Text>
                      <If when={operationSummary().hasFilterToggle}>
                        <View testID="task-operations-filter" class="shrink-0 flex-row items-center gap-1 p-1 rounded-lg bg-muted/75">
                          <Button testID="task-operations-filter-attention"
                            selected={cmdFilter()==='attention'}
                            hitSlop={filterButtonHitSlop()}
                            accessibilityLabel={'筛选'+operationSummary().attentionFilterLabel+'，共 '+operationSummary().attentionCount+' 项'}
                            class={'flex-row items-center gap-1 px-2 rounded-md '+focusRingClass}
                            classList={{
                              'bg-card':cmdFilter()==='attention',
                              'bg-transparent hover:bg-muted':cmdFilter()!=='attention'
                            }}
                            activeStyle={pressScale()}
                            style={{minHeight:filterButtonHeight(),...pressTransition()}}
                            onPress={()=>{hapticSelection();cmdFilterOverride.set('attention');}}>
                            <Text class={cmdFilter()==='attention'
                              ? `${typeClass.micro} font-semibold text-foreground`
                              : `${typeClass.micro} text-muted-foreground`} style={tabular}>
                              {operationSummary().attentionFilterLabel+' '+operationSummary().attentionCount}
                            </Text>
                          </Button>
                          <Button testID="task-operations-filter-all"
                            selected={cmdFilter()==='all'}
                            hitSlop={filterButtonHitSlop()}
                            accessibilityLabel={'查看全部操作记录，共 '+operationSummary().totalCount+' 项'}
                            class={'flex-row items-center gap-1 px-2 rounded-md '+focusRingClass}
                            classList={{
                              'bg-card':cmdFilter()==='all',
                              'bg-transparent hover:bg-muted':cmdFilter()!=='all'
                            }}
                            activeStyle={pressScale()}
                            style={{minHeight:filterButtonHeight(),...pressTransition()}}
                            onPress={()=>{hapticSelection();cmdFilterOverride.set('all');}}>
                            <Text class={cmdFilter()==='all'
                              ? `${typeClass.micro} font-semibold text-foreground`
                              : `${typeClass.micro} text-muted-foreground`} style={tabular}>
                              {'全部 '+operationSummary().totalCount}
                            </Text>
                          </Button>
                        </View>
                      </If>
                    </View>
                  </If>

                  <View class="gap-1" style={{minWidth:0}}>
                    <Each of={operationWindow().entries} key={(entry:OperationDisplayEntry)=>entry.key}>{entry=>{
                      const singleItem=()=>{const e=entry();return e.kind==='item'?e.item:null;};
                      const groupEntry=()=>{const e=entry();return e.kind==='group'?e:null;};
                      return <If when={singleItem()} else={
                        <If when={groupEntry()}>{group=><OperationGroupRow group={group} isLive={isLive} compact={compact()}
                          open={()=>expandedGroups().has(group().key)}
                          userToggled={cmdGroupToggled}
                          expandedDetails={expandedDetails}
                          expandedOutputs={expandedOutputs}
                          onToggleGroup={toggleGroup}
                          onToggleDetail={toggleDetail}
                          onToggleOutput={toggleOutput}/>}</If>
                      }>{item=><OperationItemRow item={item} isLive={isLive} compact={compact()}
                        expandedDetails={expandedDetails}
                        expandedOutputs={expandedOutputs}
                        onToggleDetail={toggleDetail}
                        onToggleOutput={toggleOutput}/>}</If>;
                    }}</Each>
                  </View>

                  <If when={cmdFilter()==='all' && operationWindow().truncated}>
                    <Button testID="task-operations-show-more"
                      accessibilityLabel={'展开其余 '+operationWindow().hiddenCount+' 项操作记录'}
                      class={'flex-row items-center justify-center gap-1 px-3 py-1 rounded-lg border border-border/60 bg-background/50 hover:bg-muted/70 active:bg-accent/70 '+focusRingClass}
                      activeStyle={pressScale()}
                      style={{minHeight:compact()?(mobileTouchSize()??44):30,...pressTransition()}}
                      onPress={()=>{hapticImpact('light');showAllEntries.set(true);}}>
                      <Text class={`${typeClass.caption} font-medium text-muted-foreground`} style={tabular}>
                        {operationWindow().hiddenAttentionCount>0
                          ? '展开其余 '+operationWindow().hiddenCount+' 项（含 '+operationWindow().hiddenAttentionCount+' 项需关注）'
                          : '展开其余 '+operationWindow().hiddenCount+' 项'}
                      </Text>
                    </Button>
                  </If>
                </View>
              </View>
            }/>
          </View>
        </If>
      </View>
    </AppScroll>
  </View>;
}

export function RepoInspectorTasks(p:{repo:RepoStore;docked:boolean;now:()=>number;mobileGlass?:boolean;topInset?:()=>number;bottomInset?:()=>number;onOpenPreview?:OpenPreviewFn}){
  const r=p.repo;
  const req=r.selectedRequirement;
  const compact=()=>!p.docked;
  const execution=computed(()=>req()?.executionState??req()?.state);
  const building=()=>execution()==='building' || execution()==='delivering';
  const failedWithoutCandidate=()=>execution()==='failed' && !req()?.candidate;
  const stepsExpanded=linkedSignal<boolean|undefined>(()=>{void r.requirement();return undefined;});
  const showSteps=()=>stepsExpanded()??(failedWithoutCandidate() || execution()==='integration_conflict');
  const showReplaced=linkedSignal(()=>{void r.requirement();return false;});
  const listUserToggled=linkedSignal(()=>{void r.requirement();return false;});

  const tasks=r.sessionTasks;
  const activeTasks=r.enabledSessionTasks;
  const replacedTasks=computed(()=>tasks().filter(t=>!t.enabled).sort((a,b)=>a.ordinal-b.ordinal));
  const mixedWorkspace=computed(()=>tasks().some(t=>taskWorkspace(getTaskSpec(t).workspace)!=='worktree'));
  const selectedTask=computed(()=>selectedInspectorTask(r));

  const steps=computed<BuildStep[]>(()=>{
    const current=req();
    const cand=current?.candidate;
    if(!current || (!building() && !cand && !failedWithoutCandidate() && execution()!=='integration_conflict'))return [];
    if(current.buildView)return current.buildView.steps;
    const builds=(r.snapshot()?.timeline??[]).filter(e=>e.requirement===current.id && !e.task
      && (e.attempt?.startsWith('build:') || (!!cand && e.attempt===cand))).sort((a,b)=>a.id-b.id);
    const latest=current.candidateRun?'build:'+current.candidateRun:builds.at(-1)?.attempt;
    if(!latest)return [];
    const lines=buildStepLines(builds.filter(e=>e.attempt===latest));
    if(failedWithoutCandidate() && !current.candidateRun){
      const last=lines.at(-1);
      if(last?.eventKind!=='error' || last.text!==current.error)return [];
    }
    return lines;
  });
  const summary=computed(()=>buildSummary(execution(),steps()));
  const summaryText=computed(()=>{
    const start=req()?.buildView?.startedAt || steps()[0]?.at;
    return building() && start && start>0?summary().label+' '+formatDuration(p.now()-start,true):summary().label;
  });

  const readyCount=computed(()=>activeTasks().filter(t=>isTaskComplete(t.state)).length);
  const sleepingCount=computed(()=>activeTasks().filter(t=>isTaskSleeping(t.state)).length);
  const promotableDirectTasks=computed(()=>
    !r.readOnly()
      ? activeTasks().filter(t=>canPromoteDirectTask(t,req()))
      : []
  );
  const promoteSessionError=computed(()=>r.directPromoteError());
  const mobileSurface=()=>!!p.mobileGlass || !platform.desktop;

  return <If when={selectedTask()} else={
    <AppScroll class="flex-1">
      <View class={`${layoutSpace.cardPad} ${layoutSpace.cardGap}`} style={mobileGlassScrollStyle(p)}>
        <InspectorAttentionBanner repo={r} compact={compact()} mobileGlass={p.mobileGlass}/>
        <RestartSleepingRecoveryBanner repo={r} compact={compact()} mobileGlass={p.mobileGlass}/>
        <If when={activeTasks().length>0}>
          <View class="gap-1">
            <View class="flex-row items-center justify-between gap-2 px-3 pb-1">
              <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>执行任务</Text>
              <View class="flex-row items-center gap-2">
                <If when={promotableDirectTasks().length>=2}>
                  <View testID="inspector-promote-all-direct">
                    <Action variant="tonal" size="sm" compact touch={compact()}
                      label={'全部直改转入候选 ('+promotableDirectTasks().length+')'}
                      disabled={r.busy()}
                      busy={r.actionBusy('promote-direct',r.activeRepo(),r.requirement())}
                      busyLabel="转正中"
                      onPress={()=>{hapticImpact('light');void r.promoteDirectTasks();}}/>
                  </View>
                </If>
                <Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>
                  {sleepingCount()>0?`${readyCount()}/${activeTasks().length} · ${sleepingCount()} 休眠`:`${readyCount()}/${activeTasks().length}`}
                </Text>
              </View>
            </View>
            <If when={promoteSessionError()}>{err=><DirectPromoteErrorAlert repo={r} title={err().title}
              conflicts={err().conflicts} compact={compact()} mobileSurface={p.mobileGlass}
              testID="inspector-direct-promote-error" class="mx-2 mb-1 rounded-[10px]" dismissLabel="关闭"/>}</If>
            <Each of={activeTasks()} key={t=>t.id}>
              {t=><TaskListRow repo={r} task={t} now={p.now} compact={compact()} mobileGlass={p.mobileGlass} mixedWorkspace={mixedWorkspace}/>}
            </Each>
          </View>
        </If>

        <If when={!tasks().length && !steps().length}>
          <InspectorEmptyCard repo={r} kind="tasks" compact={compact()} mobileGlass={p.mobileGlass}/>
        </If>

        <If when={steps().length>0 || replacedTasks().length>0}>
          <View class="gap-2 pt-1">
            <If when={steps().length>0}>
              <View class="gap-1">
                <Button accessibilityLabel={(showSteps()?'收起':'展开')+'候选合成记录 '+summaryText()} expanded={showSteps()} selected={showSteps()}
                  onPress={()=>{hapticImpact('light');batch(()=>{listUserToggled.set(true);stepsExpanded.set(!showSteps());});}}
                  class={`flex-row items-center justify-between gap-2 ${layoutSpace.rowPad} rounded-lg hover:bg-muted/55 active:bg-accent/65 `+focusRingClass}
                  style={{minHeight:compact()?(mobileTouchSize()??44):32,...pressTransition()}}>
                  <Text class={`flex-1 ${typeClass.caption} font-medium text-foreground`} style={{minWidth:0}}>候选合成记录</Text>
                  <Text class={`${typeClass.caption} font-medium `+toneTextClass(summary().tone)} style={tabular}>{summaryText()}</Text>
                  <View style={{transform:[{rotate:showSteps()?'180deg':'0deg'}],transitionProperty:'transform',
                    transitionDuration:reduceMotion()?0:motion.reveal,transitionTimingFunction:easeOutCurve}}>
                    <Glyph name="chevronDown" size={13} tone="muted"/>
                  </View>
                </Button>
                <Collapsible open={showSteps()} reveal={!reduceMotion() && listUserToggled()} revealSpring={spring.fluid} content={
                  <View class={`mx-1 ${layoutSpace.rowPad}`+(mobileSurface()?'':' rounded-[10px] bg-sidebar/45 border border-border/70')}
                    style={mobileSurface()?mobileMinimalCardSurface({tone:'muted',radius:14}):undefined}>
                    <Each of={steps()} key={e=>e.id}>{(row,idx)=>
                      <BuildStepRow step={row} last={idx()===steps().length-1} running={building()} now={p.now}/>
                    }</Each>
                  </View>
                }/>
              </View>
            </If>

            <If when={replacedTasks().length>0}>
              <View class="gap-1">
                <Button accessibilityLabel={(showReplaced()?'收起':'展开')+'已替换任务 ('+replacedTasks().length+')'} expanded={showReplaced()} selected={showReplaced()}
                  onPress={()=>{batch(()=>{listUserToggled.set(true);showReplaced.set(!showReplaced());});}}
                  class={`flex-row items-center justify-between gap-2 ${layoutSpace.rowPad} rounded-lg hover:bg-muted/55 active:bg-accent/65 `+focusRingClass}
                  style={{minHeight:compact()?(mobileTouchSize()??44):32,...pressTransition()}}>
                  <Text class={`${typeClass.caption} font-medium text-muted-foreground`} style={tabular}>{'已替换任务 ('+replacedTasks().length+')'}</Text>
                  <View style={{transform:[{rotate:showReplaced()?'180deg':'0deg'}],transitionProperty:'transform',
                    transitionDuration:reduceMotion()?0:motion.reveal,transitionTimingFunction:easeOutCurve}}>
                    <Glyph name="chevronDown" size={13} tone="muted"/>
                  </View>
                </Button>
                <Collapsible open={showReplaced()} reveal={!reduceMotion() && listUserToggled()} revealSpring={spring.fluid} content={
                  <View class="gap-1">
                    <Each of={replacedTasks()} key={t=>t.id}>
                      {t=><TaskListRow repo={r} task={t} now={p.now} compact={compact()} mobileGlass={p.mobileGlass} mixedWorkspace={mixedWorkspace} muted/>}
                    </Each>
                  </View>
                }/>
              </View>
            </If>
          </View>
        </If>
      </View>
    </AppScroll>
  }>
    {task=><TaskDetailView repo={r} task={task} docked={p.docked} now={p.now} mixedWorkspace={mixedWorkspace}
      mobileGlass={p.mobileGlass} topInset={p.topInset} bottomInset={p.bottomInset} onOpenPreview={p.onOpenPreview}/>}
  </If>;
}
