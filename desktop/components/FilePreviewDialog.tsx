import {cleanup,Clipboard,computed,effect,linkedSignal,platform,resource,signal,Text,untracked,View} from 'nsh';
import type {EditorRange,EditorRef,EditorSelection} from 'nsh/base';
import type {GitFileReadResponse,GitFileTarget} from '../../shared/git';
import {formatAccessError} from '../../shared/request';
import {sourceCodeReference,type SourceSelection} from '../store/diffReference';
import type {FilePreviewTarget,RepoStore} from '../store/repoStore';
import {
  Action,AppCodeEditor,AppDialog,AppSheet,IconButton,SkeletonBlock,StatusDot,
  captionClass,chatLayout,codeFont,color,createDelayedReveal,createRetainedValue,dialogStyles,
  hapticImpact,layoutSpace,mobileMinimalCardSurface,pushToast,space,tabular,typeClass
} from '../../shared/ui';
import {splitPathParts} from './inspectorShared';

const PREVIEW_SKELETON_WIDTHS:readonly `${number}%`[]=[
  '42%','76%','62%','86%','50%','72%','38%','80%','56%','68%'
];

function orderedRange(selection?:EditorSelection):EditorRange|null{
  if(!selection)return null;
  const {anchor,head}=selection;
  const order=anchor.line-head.line || anchor.column-head.column;
  if(!order)return null;
  return order<0?{start:anchor,end:head}:{start:head,end:anchor};
}

function lineLabel({startLine,endLine}:Pick<SourceSelection,'startLine'|'endLine'>){
  return startLine===endLine?'L'+startLine:'L'+startLine+'-L'+endLine;
}

function validSourceLine(line:number|undefined):number|undefined{
  return typeof line==='number' && Number.isFinite(line) && line>=1?Math.trunc(line):undefined;
}

function FilePreviewContent(p:{
  repo:RepoStore;
  retainedTarget:()=>FilePreviewTarget;
  liveTarget:()=>FilePreviewTarget|null;
  inSheet:()=>boolean;
  onClose:()=>void;
}){
  const r=p.repo;
  const reloadSeq=signal(0);
  const effectiveRequirement=(cur:FilePreviewTarget)=>cur.workspaceOnly?'':(r.requirement()||'');
  const activeKey=computed(()=>{
    const cur=p.liveTarget();
    return cur?`${cur.root}\0${cur.path}\0${effectiveRequirement(cur)}`:'';
  });

  const source=resource(
    ()=>{
      const cur=p.liveTarget();
      if(!cur)return false as const;
      const rid=effectiveRequirement(cur);
      return {
        key:`${cur.root}\0${cur.path}\0${rid}`,
        root:cur.root,
        path:cur.path,
        requirement:rid,
        seq:reloadSeq()
      };
    },
    async(req,{signal:abort}):Promise<{key:string;data:GitFileReadResponse}>=>{
      const data=await r.git.file({
        root:req.root,
        path:req.path,
        requirement:req.requirement
      },{signal:abort});
      return {key:req.key,data};
    }
  );

  const loaded=computed<GitFileReadResponse|undefined>(()=>{
    const res=source();
    if(!res)return undefined;
    const key=activeKey();
    if(!key)return res.data;
    return res.key===key?res.data:undefined;
  });
  const showLoadingSkeleton=createDelayedReveal(()=>source.loading() && loaded()===undefined && !source.error());
  const isTouch=()=>r.mobile || !platform.desktop;

  const range=linkedSignal<EditorRange|null>(()=>{
    void p.liveTarget();
    return null;
  });

  let disposed=false;
  let latestEditor:EditorRef|null=null;
  let revealedTarget:FilePreviewTarget|null=null;
  cleanup(()=>{
    disposed=true;
    latestEditor=null;
    revealedTarget=null;
  });

  function revealTargetLine(editor:EditorRef|null,cur:FilePreviewTarget|null){
    if(disposed || !editor || !cur || cur===revealedTarget)return;
    const line=validSourceLine(cur.line);
    revealedTarget=cur;
    if(line!==undefined)editor.revealLineAtTop(Math.max(0,line-1));
  }

  effect(()=>{
    const cur=p.liveTarget();
    if(!cur || loaded()===undefined)return;
    revealTargetLine(latestEditor,cur);
  });

  const content=()=>loaded()?.content??'';
  const targetSource=():GitFileTarget=>loaded()?.target??'workspace';
  const displayTarget=()=>p.retainedTarget();
  const pathParts=computed(()=>splitPathParts(displayTarget().path));
  const initialLine=()=>validSourceLine(displayTarget().line);

  const selectedLines=computed(()=>{
    const cur=range();
    return cur && {startLine:cur.start.line+1,endLine:cur.end.line+(cur.end.column===0?0:1)};
  });
  const starts=computed(()=>{
    const text=content(),offsets=[0];
    for(let i=text.indexOf('\n');i>=0;i=text.indexOf('\n',i+1))offsets.push(i+1);
    return offsets;
  });
  function excerpt({start,end}:EditorRange){
    const offsets=starts();
    if(end.line>=offsets.length)return '';
    return content().slice(offsets[start.line]+start.column,offsets[end.line]+end.column);
  }
  const hasSelectionText=computed(()=>{
    const cur=range();
    return !!cur && excerpt(cur).length>0;
  });
  const canQuote=computed(()=>!r.readOnly() && !!selectedLines() && hasSelectionText());

  function quoteToChat(){
    const curTarget=p.liveTarget();
    const cur=range();
    const lines=selectedLines();
    if(!curTarget || !cur || !lines || r.readOnly())return;
    const text=excerpt(cur);
    if(!text.length)return;
    const ref=sourceCodeReference({path:curTarget.path,...lines,text});
    const res=r.addCodeRef(ref);
    if(res.status==='limit_reached')return;
    hapticImpact('light');
    p.onClose();
    if(p.inSheet() && r.activeInspector())r.closeInspector();
    r.focusComposer();
  }

  async function copyPath(){
    const path=displayTarget().path;
    if(!path)return;
    hapticImpact('light');
    try{
      await Clipboard.writeText(path);
      pushToast('已复制文件路径','default');
    }catch{
      pushToast('复制文件路径失败','warning');
    }
  }

  return <View testID="file-preview-content" class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
    <View
      class={p.inSheet()
        ? `flex-row items-center justify-between ${layoutSpace.inlineGap} px-4 py-2 border-b border-border/70 bg-card`
        : 'py-3 border-b border-border/60'}
      style={p.inSheet()?{minHeight:chatLayout.toolbar,flexShrink:0}:dialogStyles.header}>
      <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0}}>
        <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
          <Text role="header" accessibilityLevel={2} class="text-foreground"
            style={{
              ...dialogStyles.title,
              minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'
            }}>
            {pathParts().name || displayTarget().path}
          </Text>
          <If when={loaded()!==undefined}>
            <View class="shrink-0 px-2 py-0.5 rounded-md bg-muted/80">
              <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>
                {targetSource()==='candidate'?'候选':'工作区'}
              </Text>
            </View>
          </If>
          <If when={initialLine()!==undefined}>
            <View class="shrink-0 px-2 py-0.5 rounded-md bg-secondary/80">
              <Text class={`${typeClass.micro} font-medium text-muted-foreground`} style={{...codeFont,...tabular}}>
                {'L'+initialLine()}
              </Text>
            </View>
          </If>
        </View>
        <Text class={captionClass}
          style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
          {displayTarget().path}
        </Text>
      </View>

      <View class={`shrink-0 flex-row items-center ${layoutSpace.tightGap}`}>
        <If when={!p.inSheet() && canQuote()}>
          <Action size="sm" variant="tonal" compact leadingIcon="quote"
            label={'引用到对话 '+lineLabel(selectedLines()!)}
            onPress={quoteToChat}/>
        </If>
        <IconButton size={isTouch()?'md':'sm'} touch={isTouch()} icon="copy"
          label="复制路径" hint="复制文件相对路径"
          onPress={()=>void copyPath()}/>
        <IconButton size={isTouch()?'md':'sm'} touch={isTouch()} icon="close"
          label="关闭文件预览" onPress={p.onClose}/>
      </View>
    </View>

    <If when={p.inSheet() && canQuote()}>
      <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap} px-4 py-2 border-b border-border/60 bg-sidebar/60`} style={{flexShrink:0}}>
        <Text class={captionClass} style={{...codeFont,...tabular,minWidth:0,flexShrink:1}}>{'已选 '+lineLabel(selectedLines()!)}</Text>
        <Action size={isTouch()?'md':'sm'} variant="tonal" compact={!isTouch()} touch={isTouch()} leadingIcon="quote"
          label={'引用到对话 '+lineLabel(selectedLines()!)}
          onPress={quoteToChat}/>
      </View>
    </If>

    <View class={p.inSheet()?'flex-1 px-4 py-3':'flex-1 px-5 py-3'} style={{minWidth:0,minHeight:0}}>
      <If when={showLoadingSkeleton()}>
        <View testID="file-preview-loading" accessibilityLabel="正在读取文件" accessibilityLiveRegion="polite"
          class={`flex-1 ${platform.desktop?`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop}`:layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`}
          style={{minWidth:0,minHeight:0,...(platform.desktop?{}:mobileMinimalCardSurface({radius:16}))}}>
          <Each of={PREVIEW_SKELETON_WIDTHS} key={(_,idx)=>idx}>{w=><View class={`flex-row items-center ${layoutSpace.cardGap}`}>
            <SkeletonBlock width={28} height={13}/>
            <SkeletonBlock width={w()} height={13}/>
          </View>}</Each>
        </View>
      </If>

      <If when={!!source.error() && loaded()===undefined}>
        <View testID="file-preview-error"
          class={`${platform.desktop?`rounded-[10px] bg-destructive/10 ${layoutSpace.cardPadDesktop}`:layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`}
          style={platform.desktop
            ? {borderWidth:1,borderColor:color.tintDangerBorder}
            : mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16})}>
          <View class={`flex-row items-start ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
            <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone="danger"/></View>
            <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>
              {formatAccessError(source.error(),'读取文件失败')}
            </Text>
          </View>
          <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`}>
            <Action size={isTouch()?'md':'sm'} variant="secondary" touch={isTouch()}
              busy={source.loading()} busyLabel="正在读取" label="重试" onPress={()=>reloadSeq.update(n=>n+1)}/>
            <Action size={isTouch()?'md':'sm'} variant="ghost" touch={isTouch()} leadingIcon="copy" label="复制路径" onPress={()=>void copyPath()}/>
          </View>
        </View>
      </If>

      <If when={loaded()!==undefined}>
        <AppCodeEditor class="flex-1" style={{minWidth:0,minHeight:0}}
          accessibilityLabel={'文件预览 '+displayTarget().path}
          value={content()}
          language={displayTarget().path}
          readOnly
          lineNumbers
          softWrap={false}
          ref={editor=>{
            latestEditor=editor;
            if(editor && untracked(loaded)!==undefined){
              revealTargetLine(editor,untracked(p.liveTarget));
            }
          }}
          onSelectionChange={e=>range.set(orderedRange(e.selections.at(-1)))}/>
      </If>
    </View>
  </View>;
}

/** Full-platform read-only single-file preview modal backed by `POST /git/file`. */
export function FilePreviewDialog(p:{
  repo:RepoStore;
  width:()=>number;
  compact:()=>boolean;
}){
  const r=p.repo;
  const retained=createRetainedValue(r.filePreview);
  const isOpen=()=>Boolean(r.filePreview());
  const useSheet=()=>r.mobile || p.compact();
  const cardWidth=()=>Math.min(920,Math.max(360,p.width()-space.gutter));

  const renderContent=()=><If when={retained.value()}>
    {target=><FilePreviewContent
      repo={r}
      retainedTarget={target}
      liveTarget={r.filePreview}
      inSheet={useSheet}
      onClose={r.closeFilePreview}/>}
  </If>;

  return <If when={useSheet()} else={
    <AppDialog open={isOpen()} testID="file-preview-dialog" accessibilityLabel="文件预览"
      padding={space.xl}
      onOpenChange={e=>{if(!e.open)r.closeFilePreview();}}
      onClose={retained.clear}
      cardStyle={{
        width:cardWidth(),
        maxWidth:'100%',
        height:'84%',
        maxHeight:780,
        overflow:'hidden',
        flexDirection:'column'
      }}>
      {renderContent()}
    </AppDialog>
  }>
    <AppSheet side="right" fullScreen surface="canvas" open={isOpen()} accessibilityLabel="文件预览"
      onOpenChange={e=>{if(!e.open)r.closeFilePreview();}}
      onClose={retained.clear}>
      {renderContent()}
    </AppSheet>
  </If>;
}
