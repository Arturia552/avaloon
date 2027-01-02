import {batch,cleanup,Clipboard,colorScheme,computed,effect,linkedSignal,openUrl,platform,signal,Text,untracked,View,windowSize,type JSX} from 'nsh';
import {Button} from 'nsh/base';
import {FileDialog,isAvailable as desktopAvailable} from 'nsh/desktop';
import {writeFile} from 'fs/promises';
import {
  buildCanvasFileTree,
  canvasKindLabel,
  computeMultifileDiffSummary,
  formatBridgeAckMessage,
  inferCanvasFileLanguage,
  isWebSandboxKind,
  supportsMultiFileCanvas,
  supportsViewportSwitch,
  type BridgeDispatchPlan,
  type CanvasBridgeContext,
  type CanvasDetail,
  type CanvasFileDetail,
  type CanvasFileDiffStatus,
  type CanvasFileTreeNode,
  type CanvasInlineEditResponse,
  type CanvasKind,
  type CanvasMultiFileDiffEntry,
  type CanvasMultiFileDiffSummary,
  type CanvasSummary,
  type CanvasTheme,
  type CanvasViewSurface,
  type CanvasViewportMode,
  type CanvasVirtualFile,
  type SandboxCanvasProps
} from '../../shared/canvas';
import {formatAccessError} from '../../shared/request';
import {deferEffect} from '../defer';
import {sourceCodeReference} from '../store/diffReference';
import {isRequirementActive,type RepoStore} from '../store/repoStore';
import {
  Action,AppDialog,AppInput,AppMenu,AppMenuItem,AppMenuSeparator,AppScroll,AppSelect,AppTab,AppTabs,DiffView,EmptyState,Glyph,IconButton,ResizablePanel,SkeletonBlock,SplitGroup,StatusDot,TopProgressBar,
  captionClass,codeFont,color,confirmAlert,createDelayedReveal,createRetainedValue,dialogStyles,focusRingClass,hapticImpact,hapticSelection,headingClass,layoutSpace,mobileMinimalCardSurface,
  pressTransition,pushToast,radius,space,tabular,textScale,typeClass,typeScale
} from '../../shared/ui';
import {CanvasStandaloneWindow,canOpenStandaloneCanvasWindow} from './canvas/CanvasStandaloneWindow';
import {ChartCanvasView} from './canvas/ChartCanvasView';
import {CodeCanvasView,type CodeCanvasInlineEditRequest} from './canvas/CodeCanvasView';
import {MarkdownCanvasView} from './canvas/MarkdownCanvasView';
import {SandboxWebCanvasView} from './canvas/SandboxWebCanvasView';
import {SvgCanvasView} from './canvas/SvgCanvasView';

export type CanvasViewMode='preview'|'source'|'diff';
export type CanvasContainerVariant='inspector'|'stage';

export type CanvasRequestedFile={
  canvasId:string;
  path:string;
  seq:number;
};

export type RepoInspectorCanvasProps={
  repo:RepoStore;
  variant?:CanvasContainerVariant;
  compact?:boolean;
  mobileGlass?:boolean;
  topInset?:()=>number;
  bottomInset?:()=>number;
  pendingPaths?:()=>string[];
  requestedFile?:()=>CanvasRequestedFile|null;
  renderSandbox?:(props:SandboxCanvasProps)=>JSX.Element;
  onOpenStandaloneWindow?:(detail:CanvasDetail)=>void;
  onExportCanvas?:(detail:CanvasDetail)=>Promise<void>|void;
};

const CODE_EXT_ALIASES:Record<string,string>={
  typescript:'ts',
  javascript:'js',
  python:'py',
  rust:'rs',
  markdown:'md',
  bash:'sh',
  shell:'sh',
  zsh:'sh',
  powershell:'ps1',
  pwsh:'ps1',
  csharp:'cs',
  ruby:'rb',
  kotlin:'kt',
  yaml:'yml'
};

function defaultExtension(kind:CanvasKind,language?:string|null):string{
  switch(kind){
    case 'markdown':return 'md';
    case 'svg':return 'svg';
    case 'chart':return 'json';
    case 'mermaid':return 'mmd';
    case 'html':return 'html';
    case 'react':return 'tsx';
    case 'vue':return 'vue';
    case 'code':{
      const lang=(language??'').trim().toLowerCase();
      if(CODE_EXT_ALIASES[lang])return CODE_EXT_ALIASES[lang];
      if(lang && /^[a-z0-9]+$/.test(lang))return lang;
      return 'txt';
    }
  }
}

const EMPTY_PENDING_PATHS:string[]=[];

type ExportRepoMode='file'|'all';

type ExportRepoTarget={
  canvasId:string;
  version:number;
  slug:string;
  title:string;
  isMultiFile:boolean;
  fileCount:number;
  files:Array<{path:string;isEntry:boolean}>;
};

function defaultEntryPathForKind(kind:CanvasKind):string{
  if(kind==='react')return 'App.tsx';
  if(kind==='vue')return 'App.vue';
  return 'index.html';
}

function fileBasename(path:string):string{
  const idx=path.lastIndexOf('/');
  return idx>=0?path.slice(idx+1):path;
}

function isHiddenByCollapsedDir(node:CanvasFileTreeNode,collapsed:Record<string,boolean>):boolean{
  let cur=node.parentDir;
  while(cur){
    if(collapsed[cur])return true;
    const slash=cur.lastIndexOf('/');
    cur=slash>0?cur.slice(0,slash):null;
  }
  return false;
}

function diffStatusBadge(status:CanvasFileDiffStatus):{code:string;label:string;textClass:string;bgColor:string}{
  switch(status){
    case 'added':
      return {code:'A',label:'新增',textClass:'text-success',bgColor:color.tintSuccessSubtle};
    case 'modified':
      return {code:'M',label:'修改',textClass:'text-warning',bgColor:color.tintWarningSubtle};
    case 'deleted':
      return {code:'D',label:'删除',textClass:'text-destructive',bgColor:color.tintDanger};
    default:
      return {code:'=',label:'无变更',textClass:'text-muted-foreground',bgColor:color.tintNeutralSubtle};
  }
}

function sourceLanguageFor(detail:CanvasDetail):string{
  if(detail.entryFile && supportsMultiFileCanvas(detail.kind)){
    return inferCanvasFileLanguage(detail.entryFile);
  }
  switch(detail.kind){
    case 'markdown':return 'markdown';
    case 'svg':return 'xml';
    case 'chart':return 'json';
    case 'mermaid':return 'text';
    case 'html':return 'html';
    case 'react':return 'tsx';
    case 'vue':return 'html';
    case 'code':return detail.language?.trim() || 'text';
  }
}

function authorLabel(kind:CanvasSummary['createdByKind'],key:string):string{
  if(kind==='coordinator')return '协调员';
  if(kind==='native')return '原生对话';
  if(kind==='user')return '用户';
  return key || '子任务';
}

function isHttpUrl(raw:string):boolean{
  if(!/^https?:\/\//i.test(raw))return false;
  try{
    const parsed=new URL(raw);
    return (parsed.protocol==='http:' || parsed.protocol==='https:') && !!parsed.hostname;
  }catch{
    return false;
  }
}

const CODE_SKELETON_WIDTHS:readonly `${number}%`[]=['38%','76%','62%','86%','50%','72%','58%','44%'];
const DIFF_SKELETON_WIDTHS:readonly `${number}%`[]=['68%','82%','54%','76%','46%','88%','60%'];

function CanvasDetailSkeleton(p:{kind?:CanvasKind;mode:CanvasViewMode;compact:boolean;bottomInset:number}){
  const pad=()=>p.compact?space.md:space.lg;
  const isCode=()=>p.mode==='source' || p.kind==='code';
  const isChart=()=>p.mode==='preview' && p.kind==='chart';
  const isVisual=()=>p.mode==='preview' && (p.kind==='svg' || p.kind==='mermaid' || p.kind==='html' || p.kind==='react' || p.kind==='vue');

  return <View testID="canvas-detail-skeleton" class="flex-1" style={{minWidth:0,minHeight:0,paddingBottom:space.xl+p.bottomInset}}>
    <If when={!isChart()}>
      <View class="flex-row items-center justify-between gap-2 px-3 py-0.5 border-b border-border/60 bg-card/70" style={{minHeight:32}}>
        <SkeletonBlock width={88} height={14}/>
        <SkeletonBlock width={64} height={14}/>
      </View>
    </If>
    <If when={isCode()} else={
      <If when={isChart()} else={
        <If when={isVisual()} else={
          <View style={{padding:pad(),gap:space.md}}>
            <SkeletonBlock width="48%" height={22}/>
            <View class="gap-2">
              <SkeletonBlock width="100%" height={14}/>
              <SkeletonBlock width="92%" height={14}/>
              <SkeletonBlock width="74%" height={14}/>
            </View>
            <SkeletonBlock height={88} radius={radius.control}/>
            <View class="gap-2">
              <SkeletonBlock width="88%" height={14}/>
              <SkeletonBlock width="62%" height={14}/>
            </View>
          </View>
        }>
          <View style={{padding:pad(),gap:space.md}}>
            <SkeletonBlock height={p.compact?220:300} radius={radius.sheet}/>
            <View class="items-center">
              <SkeletonBlock width="32%" height={14}/>
            </View>
          </View>
        </If>
      }>
        <View style={{padding:pad(),gap:space.md}}>
          <View class="gap-1">
            <View class="flex-row items-center justify-between gap-2">
              <SkeletonBlock width="42%" height={20}/>
              <SkeletonBlock width={52} height={14}/>
            </View>
            <SkeletonBlock width="64%" height={14}/>
          </View>
          <SkeletonBlock height={p.compact?220:280} radius={radius.md}/>
          <View class="flex-row items-center gap-3">
            <SkeletonBlock width={56} height={14}/>
            <SkeletonBlock width={64} height={14}/>
            <SkeletonBlock width={48} height={14}/>
          </View>
        </View>
      </If>
    }>
      <View style={{padding:pad(),gap:space.sm}}>
        <Each of={CODE_SKELETON_WIDTHS} key="index">
          {w=><SkeletonBlock width={w()} height={14}/>}
        </Each>
      </View>
    </If>
  </View>;
}

function CanvasDiffSkeleton(p:{bottomInset:number}){
  return <View testID="canvas-compare-skeleton" class="flex-1"
    style={{padding:space.md,gap:space.sm,paddingBottom:space.xl+p.bottomInset}}>
    <SkeletonBlock width="55%" height={20}/>
    <Each of={DIFF_SKELETON_WIDTHS} key="index">
      {w=><View class="flex-row items-center gap-3">
        <SkeletonBlock width={28} height={14}/>
        <SkeletonBlock width={w()} height={14}/>
      </View>}
    </Each>
  </View>;
}

export function RepoInspectorCanvas(p:RepoInspectorCanvasProps){
  const r=p.repo;
  const includeArchived=signal(false);
  const mode=signal<CanvasViewMode>('preview');
  const viewport=signal<CanvasViewportMode>('desktop');
  const reloadKey=signal(0);
  const runtimeError=signal('');
  const standaloneOpen=linkedSignal(()=>{
    void r.activeRepo();
    void r.requirement();
    return false;
  });
  const moreMenuOpen=linkedSignal(()=>{
    void r.activeRepo();
    void r.requirement();
    return false;
  });
  const exportRepoTarget=linkedSignal<ExportRepoTarget|null>(()=>{
    void r.activeRepo();
    void r.requirement();
    return null;
  });
  const retainedExportRepoTarget=createRetainedValue(exportRepoTarget);
  const diffPanelWidth=signal(0);
  const diffCodeWidth=signal(0);
  const sourcePanelWidth=signal(0);
  const sourceTreeWidth=signal(204);
  const diffTreeWidth=signal(224);
  const selectedSourceByCanvas=linkedSignal<Record<string,string>>(()=>{
    void r.activeRepo();
    void r.requirement();
    return {};
  });
  const selectedDiffByKey=linkedSignal<Record<string,string>>(()=>{
    void r.activeRepo();
    void r.requirement();
    return {};
  });
  const exportRepoMode=signal<ExportRepoMode>('file');
  const exportRepoSelectedFile=signal('');
  const exportRepoFilePath=signal('');
  const exportRepoDirPath=signal('');
  const exportRepoError=signal('');
  const exportRepoConfirming=signal(false);
  let exportRepoFilePathDirty=false;
  let lastRequestedFileSeq=Number.NaN;
  let disposed=false;

  const isStage=()=>p.variant==='stage';
  const viewSurface=():CanvasViewSurface=>isStage()?'stage':'inspector';
  const isCompact=()=>!!p.compact || r.mobile;
  const isPhone=()=>r.mobile;
  const isMobileStage=()=>isPhone() && isStage();
  const effectiveViewport=computed<CanvasViewportMode>(()=>isPhone()?'desktop':viewport());

  const theme=computed<CanvasTheme>(()=>colorScheme()==='dark'?'dark':'light');
  const canvases=computed<CanvasSummary[]>(()=>r.canvas.canvasesForSession(includeArchived()));

  const boundCanvasId=computed(()=>{
    if(isStage())return r.stageCanvasId()??'';
    const item=r.activeInspector();
    return item?.kind==='canvas'?item.canvasId??'':'';
  });

  const selectedId=linkedSignal<string>(()=>{
    const list=canvases();
    const explicit=boundCanvasId();
    if(explicit && list.some(item=>item.id===explicit))return explicit;
    return list[0]?.id??'';
  });

  const selectedSummary=computed<CanvasSummary|null>(()=>{
    const id=selectedId();
    const list=canvases();
    return (id?list.find(item=>item.id===id):undefined)??list[0]??null;
  });

  const selectedVersion=linkedSignal<number>(()=>{
    const summary=selectedSummary();
    return summary?.currentVersion??0;
  });

  const compareBaseVersion=linkedSignal<number>(()=>{
    const cur=selectedVersion();
    return cur>1?cur-1:0;
  });

  const activeThemeArg=computed<CanvasTheme|undefined>(()=>{
    const summary=selectedSummary();
    return summary?.kind==='mermaid'?theme():undefined;
  });

  const detail=computed<CanvasDetail|undefined>(()=>{
    const summary=selectedSummary();
    if(!summary)return undefined;
    const ver=selectedVersion() || summary.currentVersion;
    return r.canvas.getDetail(summary.id,ver,activeThemeArg());
  });

  const detailLoading=computed(()=>{
    const summary=selectedSummary();
    if(!summary)return false;
    const ver=selectedVersion() || summary.currentVersion;
    return r.canvas.isDetailLoading(summary.id,ver,activeThemeArg());
  });

  const detailLoadError=computed(()=>{
    const summary=selectedSummary();
    if(!summary)return '';
    const ver=selectedVersion() || summary.currentVersion;
    return r.canvas.detailError(summary.id,ver,activeThemeArg());
  });

  const compareDetail=computed<CanvasDetail|undefined>(()=>{
    if(mode()!=='diff')return undefined;
    const summary=selectedSummary();
    const baseVer=compareBaseVersion();
    if(!summary || baseVer<=0)return undefined;
    return r.canvas.getDetail(summary.id,baseVer);
  });

  const compareLoading=computed(()=>{
    if(mode()!=='diff')return false;
    const summary=selectedSummary();
    const baseVer=compareBaseVersion();
    if(!summary || baseVer<=0)return false;
    return r.canvas.isDetailLoading(summary.id,baseVer);
  });

  const compareLoadError=computed(()=>{
    if(mode()!=='diff')return '';
    const summary=selectedSummary();
    const baseVer=compareBaseVersion();
    if(!summary || baseVer<=0)return '';
    return r.canvas.detailError(summary.id,baseVer);
  });

  const collapsedDirs=linkedSignal<Record<string,boolean>>(()=>{
    void selectedId();
    return {};
  });

  const rawPendingPaths=computed<string[]>(()=>{
    const list=p.pendingPaths?.();
    return list?.length?list:EMPTY_PENDING_PATHS;
  });

  const activePendingPaths=computed<string[]>(()=>{
    const s=selectedSummary();
    const d=detail();
    if(!s || !d || d.version!==s.currentVersion)return EMPTY_PENDING_PATHS;
    return rawPendingPaths();
  });

  const pendingPathSet=computed(()=>new Set(activePendingPaths()));

  const sourceFiles=computed<CanvasFileDetail[]>(()=>{
    const d=detail();
    if(!d || !supportsMultiFileCanvas(d.kind) || !d.files?.length)return [];
    return d.files;
  });

  const sourceTreeNodes=computed<CanvasFileTreeNode[]>(()=>{
    const d=detail();
    const files=sourceFiles();
    if(!d || !files.length)return [];
    return buildCanvasFileTree(
      files.map(f=>({path:f.path,bytes:f.bytes,isStub:!!f.isStub,language:f.language})),
      d.entryFile??null
    );
  });

  const sourceFileNodes=computed<CanvasFileTreeNode[]>(()=>
    sourceTreeNodes().filter(node=>!node.isDir)
  );

  const hasSourceFileList=computed(()=>
    sourceFiles().length>1 || sourceTreeNodes().length>1
  );

  const activeSourceFile=computed<CanvasFileDetail|null>(()=>{
    const d=detail();
    const files=sourceFiles();
    if(!d || !files.length)return null;
    const wanted=selectedSourceByCanvas()[d.id];
    if(wanted){
      const exact=files.find(f=>f.path===wanted);
      if(exact)return exact;
    }
    if(d.entryFile){
      const entry=files.find(f=>f.path===d.entryFile);
      if(entry)return entry;
    }
    return files[0]??null;
  });

  const showDesktopSourceTree=computed(()=>
    hasSourceFileList()
    && platform.desktop
    && !r.mobile
    && !isCompact()
    && (sourcePanelWidth()>=540*textScale() || (isStage() && sourcePanelWidth()===0))
  );

  const hasMultiFileDiff=computed(()=>{
    const cur=detail(),base=compareDetail();
    if(!cur || !base)return false;
    return supportsMultiFileCanvas(cur.kind) && ((cur.files?.length??0)>0 || (base.files?.length??0)>0);
  });

  const diffTargetFilesMap=computed(()=>{
    const cur=detail(),base=compareDetail();
    const map=new Map<string,string>();
    if(!cur)return map;
    if(cur.files?.length){
      for(const f of cur.files)map.set(f.path,f.content);
    }else if(supportsMultiFileCanvas(cur.kind)){
      const entry=cur.entryFile || base?.entryFile || defaultEntryPathForKind(cur.kind);
      map.set(entry,cur.content);
    }
    return map;
  });

  const diffBaseFilesMap=computed(()=>{
    const cur=detail(),base=compareDetail();
    const map=new Map<string,string>();
    if(!base)return map;
    if(base.files?.length){
      for(const f of base.files)map.set(f.path,f.content);
    }else if(cur && supportsMultiFileCanvas(cur.kind)){
      const entry=base.entryFile || cur.entryFile || defaultEntryPathForKind(cur.kind);
      map.set(entry,base.content);
    }
    return map;
  });

  const multiFileDiffSummary=computed<CanvasMultiFileDiffSummary|null>(()=>{
    if(mode()!=='diff' || !hasMultiFileDiff())return null;
    const cur=detail(),base=compareDetail();
    if(!cur || !base)return null;
    const fallbackEntry=cur.entryFile || base.entryFile || defaultEntryPathForKind(cur.kind);
    const toVirtual=(d:CanvasDetail):CanvasVirtualFile[]=>
      d.files?.length
        ? d.files.map(f=>({path:f.path,content:f.content,isStub:!!f.isStub}))
        : [{path:fallbackEntry,content:d.content,isStub:false}];
    return computeMultifileDiffSummary(
      toVirtual(base),
      toVirtual(cur),
      cur.entryFile??base.entryFile??null
    );
  });

  const diffScopeKey=computed(()=>{
    const cur=detail(),base=compareDetail();
    return cur && base?`${cur.id}:${base.version}->${cur.version}`:'';
  });

  const activeDiffEntry=computed<CanvasMultiFileDiffEntry|null>(()=>{
    const summary=multiFileDiffSummary();
    if(!summary?.entries.length)return null;
    const wanted=selectedDiffByKey()[diffScopeKey()];
    if(wanted){
      const exact=summary.entries.find(entry=>entry.path===wanted);
      if(exact)return exact;
    }
    return summary.entries[0]??null;
  });

  const showDesktopDiffFileList=computed(()=>
    !!multiFileDiffSummary()?.entries.length
    && platform.desktop
    && !r.mobile
    && !isCompact()
    && (diffPanelWidth()>=560*textScale() || (isStage() && diffPanelWidth()===0))
  );

  const effectiveDiffCodeWidth=computed(()=>
    showDesktopDiffFileList() && diffCodeWidth()>0 ? diffCodeWidth() : diffPanelWidth()
  );

  const listInitialLoading=computed(()=>!selectedSummary() && r.canvas.listLoading());
  const detailInitialLoading=computed(()=>!!selectedSummary() && !detail() && detailLoading());
  const compareInitialLoading=computed(()=>mode()==='diff' && !!selectedSummary() && compareBaseVersion()>0 && !compareDetail() && compareLoading());
  const showListSkeleton=createDelayedReveal(listInitialLoading);
  const showDetailSkeleton=createDelayedReveal(detailInitialLoading);
  const showCompareSkeleton=createDelayedReveal(compareInitialLoading);
  const refreshingInPlace=computed(()=>
    (r.canvas.listLoading() && canvases().length>0)
    || (detailLoading() && !!detail())
    || (compareLoading() && !!compareDetail())
  );
  const showRefreshingBar=createDelayedReveal(refreshingInPlace);
  const diffLayout=computed<'unified'|'split'>(()=>!isCompact() && platform.desktop && effectiveDiffCodeWidth()>=840*textScale()?'split':'unified');
  const mobileSurface=()=>!!p.mobileGlass || !platform.desktop;

  effect(()=>{
    const req=p.requestedFile?.();
    if(!req || !req.path || req.seq===lastRequestedFileSeq)return;
    lastRequestedFileSeq=req.seq;
    const targetId=req.canvasId || untracked(selectedId);
    const list=untracked(canvases);
    const targetSummary=targetId?list.find(item=>item.id===targetId):undefined;
    batch(()=>{
      if(targetId){
        selectedSourceByCanvas.set({...untracked(selectedSourceByCanvas),[targetId]:req.path});
        if(targetId!==untracked(selectedId)){
          selectedId.set(targetId);
          if(targetSummary)selectedVersion.set(targetSummary.currentVersion);
        }
      }
      mode.set('source');
    });
    if(targetId){
      if(isStage()){
        if(untracked(r.stageCanvasId)!==targetId)r.setStageCanvasId(targetId);
      }else if(untracked(r.activeInspector)?.kind==='canvas' && untracked(r.activeInspector)?.canvasId!==targetId){
        r.openInspector({kind:'canvas',canvasId:targetId},{replace:true});
      }
    }
  });

  effect(()=>{
    const root=r.activeRepo(),rid=r.requirement();
    const archived=includeArchived();
    if(!root || !rid || r.disconnected())return;
    return deferEffect(()=>void r.canvas.list(archived));
  });

  effect(()=>{
    const summary=selectedSummary();
    const ver=selectedVersion();
    const t=activeThemeArg();
    if(!summary || !ver)return;
    return deferEffect(()=>{
      runtimeError.set('');
      void r.canvas.loadDetail(summary.id,{version:ver,theme:t});
    });
  });

  effect(()=>{
    if(mode()!=='diff')return;
    const summary=selectedSummary();
    const baseVer=compareBaseVersion();
    if(!summary || baseVer<=0)return;
    return deferEffect(()=>void r.canvas.loadDetail(summary.id,{version:baseVer}));
  });

  let activeInlineCanvasId='';
  let lastInlineContext=untracked(()=>`${selectedSummary()?.id??''}\0${selectedVersion()}\0${mode()}\0${activeSourceFile()?.path??''}`);
  let lastInlineCanvasId=untracked(()=>selectedSummary()?.id??'');
  effect(()=>{
    const curId=selectedSummary()?.id??'';
    const nextContext=`${curId}\0${selectedVersion()}\0${mode()}\0${activeSourceFile()?.path??''}`;
    if(nextContext===lastInlineContext)return;
    const prevId=lastInlineCanvasId;
    lastInlineContext=nextContext;
    lastInlineCanvasId=curId;
    cancelInlineEdit(prevId);
  });

  cleanup(()=>{
    disposed=true;
    cancelInlineEdit(lastInlineCanvasId);
  });

  const canvasSelectItems=computed(()=>canvases().map(item=>({
    value:item.id,
    title:`${item.pinned?'[置顶] ':''}${item.title} (${canvasKindLabel(item.kind)}${item.fileCount && item.fileCount>1?` · ${item.fileCount} 文件`:''} · v${item.currentVersion}${item.archived?' · 已归档':''})`
  })));

  const sourceFileSelectItems=computed(()=>{
    const pending=pendingPathSet();
    return sourceFileNodes().map(node=>({
      value:node.path,
      title:`${node.path}${node.isEntry?' · 入口':''}${node.isStub || pending.has(node.path)?' · 占位':''}`
    }));
  });

  const diffFileSelectItems=computed(()=>{
    const summary=multiFileDiffSummary();
    if(!summary)return [];
    return summary.entries.map(entry=>{
      const badge=diffStatusBadge(entry.status);
      const stats:string[]=[];
      if(entry.addedLines>0)stats.push(`+${entry.addedLines}`);
      if(entry.removedLines>0)stats.push(`-${entry.removedLines}`);
      return {
        value:entry.path,
        title:`[${badge.label}] ${entry.path}${stats.length?' ('+stats.join(' ')+')':''}`
      };
    });
  });

  const sourcePendingCount=computed(()=>{
    const pending=pendingPathSet();
    let count=0;
    for(const node of sourceFileNodes()){
      if(node.isStub || pending.has(node.path))count++;
    }
    return count;
  });

  const versionList=computed(()=>{
    const d=detail();
    if(d?.versions?.length)return d.versions;
    const s=selectedSummary();
    if(!s)return [];
    const out:Array<{version:number;changeNote?:string|null;authorKind:CanvasSummary['createdByKind'];authorKey:string}>=[];
    for(let v=s.currentVersion;v>=1;v--){
      out.push({version:v,authorKind:s.createdByKind,authorKey:s.createdByKey});
    }
    return out;
  });

  const versionSelectItems=computed(()=>versionList().map(v=>({
    value:String(v.version),
    title:`v${v.version}${v.changeNote?' · '+v.changeNote:''} (${authorLabel(v.authorKind,v.authorKey)})`
  })));

  const compareSelectItems=computed(()=>{
    const cur=selectedVersion();
    return versionList()
      .filter(v=>v.version!==cur)
      .map(v=>({value:String(v.version),title:`对比 v${v.version}`}));
  });

  const canEditCurrent=computed(()=>{
    const d=detail();
    const s=selectedSummary();
    if(!d || !s)return false;
    return !r.mobile && !r.readOnly() && !r.disconnected() && !s.archived && d.version===s.currentVersion;
  });

  const canExportFile=()=>!!p.onExportCanvas || (desktopAvailable && !r.mobile);
  const exportRepoBusy=()=>r.canvas.exporting() || exportRepoConfirming();
  const activeExportRepoPath=()=>exportRepoMode()==='all'?exportRepoDirPath():exportRepoFilePath();

  function selectSourceFile(path:string){
    const d=detail();
    if(!d || !path)return;
    hapticSelection();
    selectedSourceByCanvas.set({...untracked(selectedSourceByCanvas),[d.id]:path});
  }

  function toggleSourceDir(dirPath:string){
    hapticSelection();
    const prev=untracked(collapsedDirs);
    collapsedDirs.set({...prev,[dirPath]:!prev[dirPath]});
  }

  function selectDiffFile(path:string){
    const key=diffScopeKey();
    if(!key || !path)return;
    hapticSelection();
    selectedDiffByKey.set({...untracked(selectedDiffByKey),[key]:path});
  }

  async function copyContent(){
    const d=detail();
    if(!d)return;
    const focused=mode()==='source'?activeSourceFile():null;
    const text=focused?focused.content:d.content;
    try{
      await Clipboard.writeText(text);
      pushToast(focused?`已复制 ${focused.path}`:'已复制画布内容','success');
    }catch{
      pushToast('复制失败','danger');
    }
  }

  async function exportContent(){
    const d=detail();
    if(!d || !canExportFile())return;
    if(p.onExportCanvas){
      await p.onExportCanvas(d);
      return;
    }
    const focused=mode()==='source'?activeSourceFile():null;
    const ext=defaultExtension(d.kind,d.language);
    const filename=focused?fileBasename(focused.path):`${d.slug}-v${d.version}.${ext}`;
    const extDot=filename.lastIndexOf('.');
    const filterExt=extDot>0?filename.slice(extDot+1).toLowerCase():ext;
    const repoRoot=r.activeRepo().trim();
    const defaultDir=!r.isRemotePeer && /^(?:[A-Za-z]:[\\/]|\/|\\\\)/.test(repoRoot)?repoRoot:undefined;
    try{
      const targetPath=await FileDialog.saveFile({
        title:'导出画布文件',
        buttonLabel:'导出',
        fileName:filename,
        ...(defaultDir?{directory:defaultDir}:{}),
        filters:[{name:`${canvasKindLabel(d.kind)} (*.${filterExt})`,extensions:[filterExt]}]
      });
      if(disposed || !targetPath)return;
      await writeFile(targetPath,focused?focused.content:d.content);
      if(!disposed)pushToast(`已导出到 ${targetPath}`,'success');
    }catch(e){
      if(!disposed)pushToast(formatAccessError(e,'导出文件失败'),'danger');
    }
  }

  function openExportRepoDialog(){
    const d=detail();
    if(!d || r.readOnly() || r.disconnected())return;
    const hasFiles=supportsMultiFileCanvas(d.kind) && !!d.files?.length;
    const isMultiFile=hasFiles && d.files!.length>1;
    const orderedFiles=hasFiles
      ? buildCanvasFileTree(
        d.files!.map(f=>({path:f.path,bytes:f.bytes,isStub:!!f.isStub,language:f.language})),
        d.entryFile??null
      ).filter(n=>!n.isDir).map(n=>({path:n.path,isEntry:n.isEntry}))
      : [];
    const focusedVirtual=hasFiles
      ? (mode()==='source'
        ? activeSourceFile()?.path
        : mode()==='diff'
          ? (activeDiffEntry() && activeDiffEntry()!.status!=='deleted'?activeDiffEntry()!.path:undefined)
          : undefined) || d.entryFile || orderedFiles[0]?.path || d.files![0].path
      : null;
    const ext=defaultExtension(d.kind,d.language);
    const defaultSinglePath=focusedVirtual || (d.slug.toLowerCase().endsWith('.'+ext)?d.slug:`${d.slug}.${ext}`);
    const defaultDir=d.slug.trim() || 'canvas';
    const initialMode:ExportRepoMode=isMultiFile && mode()!=='source'?'all':'file';
    exportRepoFilePathDirty=false;
    batch(()=>{
      exportRepoTarget.set({
        canvasId:d.id,
        version:d.version,
        slug:d.slug,
        title:d.title,
        isMultiFile,
        fileCount:orderedFiles.length || (d.files?.length??1),
        files:orderedFiles
      });
      exportRepoMode.set(initialMode);
      exportRepoSelectedFile.set(focusedVirtual??'');
      exportRepoFilePath.set(defaultSinglePath);
      exportRepoDirPath.set(defaultDir);
      exportRepoError.set('');
    });
  }

  function closeExportRepoDialog(){
    if(exportRepoBusy())return;
    batch(()=>{
      exportRepoTarget.set(null);
      exportRepoError.set('');
    });
  }

  async function submitExportToRepo(){
    const target=exportRepoTarget();
    const isAll=!!target?.isMultiFile && exportRepoMode()==='all';
    const relativePath=(isAll?exportRepoDirPath():exportRepoFilePath()).trim();
    const selectedVirtualFile=!isAll && target?.isMultiFile?exportRepoSelectedFile().trim() || undefined:undefined;
    if(!target || !relativePath || exportRepoBusy() || r.readOnly() || r.disconnected())return;
    exportRepoError.set('');
    const req={
      canvasId:target.canvasId,
      version:target.version,
      relativePath,
      ...(isAll?{exportAll:true}:(selectedVirtualFile?{filePath:selectedVirtualFile}:{}))
    };
    let overwritten=false;
    let res=await r.canvas.exportToRepo({...req,overwrite:false});
    if(disposed)return;
    if(res.status==='exists'){
      exportRepoConfirming.set(true);
      let answer:Awaited<ReturnType<typeof confirmAlert>>|undefined;
      try{
        answer=await confirmAlert({
          title:'覆盖已有文件？',
          description:isAll
            ? `目标目录 ${relativePath} 存在冲突（${res.message}），是否使用画布「${target.title}」(v${target.version}) 的全部 ${target.fileCount} 个文件覆盖写入？`
            : `仓库中已存在 ${relativePath}，是否使用画布「${target.title}」(v${target.version})${selectedVirtualFile?` 中的 ${selectedVirtualFile}`:''} 覆盖该文件？`,
          closeOnEscape:true,
          closeOnBackdropPress:true,
          actions:[
            {id:'cancel',label:'取消',role:'cancel'},
            {id:'overwrite',label:'覆盖写入',role:'destructive'}
          ]
        });
      }finally{
        if(!disposed)exportRepoConfirming.set(false);
      }
      if(disposed || answer?.action!=='overwrite')return;
      overwritten=true;
      res=await r.canvas.exportToRepo({...req,overwrite:true});
      if(disposed)return;
    }
    if(res.status==='exported'){
      batch(()=>{
        exportRepoTarget.set(null);
        exportRepoError.set('');
      });
      if(isAll){
        const count=res.response.fileCount??target.fileCount;
        pushToast(`${overwritten?'已覆盖写入':'已写入'} ${count} 个文件到 ${res.response.relativePath}`,'success');
      }else{
        pushToast(`${overwritten?'已覆盖写入':'已写入仓库文件'} ${res.response.relativePath}`,'success');
      }
    }else if(res.status==='error'){
      exportRepoError.set(res.message);
    }
  }

  async function deleteCurrentCanvas(){
    const s=selectedSummary();
    if(!s || r.readOnly() || r.disconnected() || r.canvas.acting())return;
    const answer=await confirmAlert({
      title:`删除画布「${s.title}」？`,
      description:`将永久删除画布 ${s.slug} 及其全部 ${s.currentVersion} 个版本，此操作不可撤销。`,
      closeOnEscape:true,
      closeOnBackdropPress:true,
      actions:[
        {id:'cancel',label:'取消',role:'cancel'},
        {id:'delete',label:'删除画布',role:'destructive'}
      ]
    });
    if(disposed || answer?.action!=='delete')return;
    const deletedId=s.id;
    const deletedTitle=s.title;
    const listBefore=canvases();
    const idxBefore=listBefore.findIndex(item=>item.id===deletedId);
    const remaining=listBefore.filter(item=>item.id!==deletedId);
    const nextTarget=remaining[Math.min(Math.max(0,idxBefore),remaining.length-1)]??null;
    await r.canvas.runAction(deletedId,'delete');
    if(disposed || untracked(r.canvas.lastError) || canvases().some(item=>item.id===deletedId))return;
    batch(()=>{
      cancelInlineEdit(deletedId);
      runtimeError.set('');
      if(standaloneOpen())standaloneOpen.set(false);
      if(nextTarget){
        selectedId.set(nextTarget.id);
        selectedVersion.set(nextTarget.currentVersion);
      }else{
        selectedId.set('');
        selectedVersion.set(0);
      }
    });
    if(isStage()){
      if(nextTarget && !nextTarget.archived){
        r.setStageCanvasId(nextTarget.id);
      }
    }else{
      const curInsp=r.activeInspector();
      if(curInsp?.kind==='canvas' && curInsp.canvasId===deletedId){
        r.openInspector(nextTarget?{kind:'canvas',canvasId:nextTarget.id}:{kind:'canvas'},{replace:true});
      }
    }
    pushToast(`已删除画布「${deletedTitle}」`,'success');
  }

  function openStandalonePreview(){
    const cur=detail();
    if(!cur || !canOpenStandalone())return;
    if(p.onOpenStandaloneWindow)p.onOpenStandaloneWindow(cur);
    else standaloneOpen.set(true);
  }

  async function saveEditedContent(nextContent:string,changeNote?:string,filePath?:string|null):Promise<boolean>{
    const d=detail();
    if(!d)return false;
    const note=changeNote?.trim() || '手动编辑保存';
    const isMulti=supportsMultiFileCanvas(d.kind) && !!d.files?.length;
    const targetPath=isMulti?(filePath?.trim() || activeSourceFile()?.path || d.entryFile || d.files![0].path):undefined;
    const existingFile=targetPath?d.files!.find(f=>f.path===targetPath):undefined;
    const saved=await r.canvas.save({
      slug:d.slug,
      title:d.title,
      kind:d.kind,
      ...(d.language?{language:d.language}:{}),
      ...(targetPath
        ? {
          filePath:targetPath,
          ...(existingFile?{expectedFileVersion:existingFile.fileVersion}:{})
        }
        : {expectedVersion:d.currentVersion}),
      content:nextContent,
      changeNote:note
    });
    if(!saved)return false;
    batch(()=>{
      if(targetPath){
        selectedSourceByCanvas.set({...untracked(selectedSourceByCanvas),[saved.id]:targetPath});
      }
      selectedVersion.set(saved.version);
      runtimeError.set('');
    });
    pushToast(targetPath?`已保存 ${targetPath} 为 v${saved.version}`:`已保存为 v${saved.version}`,'success');
    return true;
  }

  async function requestInlineEdit(req:CodeCanvasInlineEditRequest):Promise<CanvasInlineEditResponse|null>{
    const d=detail();
    if(!d || !canEditCurrent())return null;
    const targetPath=req.filePath?.trim() || (supportsMultiFileCanvas(d.kind) && d.files?.length?activeSourceFile()?.path:undefined) || undefined;
    activeInlineCanvasId=d.id;
    try{
      const res=await r.canvas.inlineEdit({
        canvasId:d.id,
        version:d.version,
        ...(targetPath?{filePath:targetPath}:{}),
        startLine:req.startLine,
        endLine:req.endLine,
        instruction:req.instruction,
        content:req.content
      });
      if(!res){
        const err=untracked(r.canvas.lastError);
        if(err)throw new Error(err);
      }
      return res;
    }finally{
      if(activeInlineCanvasId===d.id && !untracked(r.canvas.inlineEditing)){
        activeInlineCanvasId='';
      }
    }
  }

  function cancelInlineEdit(canvasId?:string){
    if(!untracked(r.canvas.inlineEditing))return;
    const targetId=activeInlineCanvasId || canvasId || untracked(detail)?.id || untracked(selectedSummary)?.id;
    activeInlineCanvasId='';
    void r.canvas.cancelInlineEdit(targetId || undefined);
  }

  async function togglePin(){
    const s=selectedSummary();
    if(!s)return;
    const updated=await r.canvas.runAction(s.id,s.pinned?'unpin':'pin');
    if(updated)pushToast(updated.pinned?'已置顶画布':'已取消置顶','success');
  }

  async function toggleArchive(){
    const s=selectedSummary();
    if(!s)return;
    const updated=await r.canvas.runAction(s.id,s.archived?'restore_archive':'archive');
    if(updated)pushToast(updated.archived?'已归档画布':'已恢复画布','success');
  }

  async function restoreViewingVersion(){
    const d=detail();
    if(!d || d.version===d.currentVersion)return;
    const updated=await r.canvas.runAction(d.id,'restore_version',d.version);
    if(updated){
      selectedVersion.set(updated.currentVersion);
      pushToast(`已恢复 v${d.version} 为新版本 v${updated.currentVersion}`,'success');
    }
  }

  function quoteCanvasToChat(){
    const d=detail();
    if(!d || r.readOnly())return;
    const line=`[画布 ${d.slug} v${d.version}：${d.title} (${canvasKindLabel(d.kind)})] `;
    if(!r.appendDraftText(r.draftKey(),line))void r.fillDraft(line);
    hapticImpact('light');
    if(p.compact && !isStage())r.closeInspector();
    r.focusComposer();
  }

  function quoteCodeSelection(startLine:number,endLine:number,excerpt:string,filePath?:string|null){
    const d=detail();
    if(!d || r.readOnly())return;
    const targetVirtual=filePath?.trim() || (supportsMultiFileCanvas(d.kind) && d.files?.length?activeSourceFile()?.path:undefined);
    const ext=defaultExtension(d.kind,d.language);
    const ref=sourceCodeReference({
      path:targetVirtual?`canvas/${d.slug}/${targetVirtual}`:`canvas/${d.slug}-v${d.version}.${ext}`,
      startLine,
      endLine,
      text:excerpt
    });
    const res=r.addCodeRef(ref);
    if(res.status==='limit_reached')return;
    if(p.compact && !isStage())r.closeInspector();
    r.focusComposer();
  }

  function repairErrorInChat(errText?:string){
    const d=detail();
    const msg=(errText??runtimeError()).trim();
    if(!d || !msg || r.readOnly())return;
    const prompt=`[画布 ${d.slug} v${d.version}] 渲染报错：${msg}\n请修复后更新画布。`;
    if(!r.appendDraftText(r.draftKey(),prompt))void r.fillDraft(prompt);
    hapticImpact('light');
    if(p.compact && !isStage())r.closeInspector();
    r.focusComposer();
  }

  const latestReplyExcerpt=computed<string|undefined>(()=>{
    const list=r.messages();
    for(let i=list.length-1;i>=0;i--){
      const m=list[i];
      if(m.role!=='user' && m.content.trim()){
        return m.content.trim().slice(0,240);
      }
    }
    return undefined;
  });

  function buildBridgeContext(d:CanvasDetail,surface:CanvasViewSurface):CanvasBridgeContext{
    const req=r.selectedRequirement();
    const sessionBusy=Boolean(
      r.discussing()
      || r.interrupting()
      || req?.nativeLive
      || r.actionBusy('discuss')
      || isRequirementActive(req?.state)
      || isRequirementActive(req?.executionState)
    );
    const excerpt=latestReplyExcerpt();
    return {
      canvasId:d.id,
      slug:d.slug,
      title:d.title,
      kind:d.kind,
      version:d.version,
      theme:theme(),
      viewMode:surface,
      sessionBusy,
      sessionState:req?.executionState??req?.state??'',
      readOnly:r.readOnly(),
      ...(excerpt?{lastReplyExcerpt:excerpt}:{})
    };
  }

  function evaluateBridgeMessageFor(d:CanvasDetail,raw:string):BridgeDispatchPlan{
    return r.evaluateCanvasBridgeMessage({
      raw,
      canvasId:d.id,
      slug:d.slug,
      kind:d.kind,
      version:d.version,
      allowPromptDispatch:true,
      allowFillDraft:true,
      allowStatePersist:true
    });
  }

  async function handleBridgeDispatch(
    d:CanvasDetail,
    plan:BridgeDispatchPlan,
    reply:(ackJson:string)=>void
  ){
    switch(plan.action){
      case 'sendPrompt':{
        if(!plan.requestId || !plan.text)return;
        const req=r.selectedRequirement();
        const live=Boolean(req?.nativeLive || req?.state==='planning' || r.interrupting());
        const mode=plan.mode??(live?'queue':undefined);
        const ok=await r.sendDiscussion(plan.text,[],null,mode);
        if(ok){
          const queued=live && mode!=='interrupt';
          pushToast(queued?'画布交互已加入发送队列':'已发送画布交互到对话','success');
          reply(formatBridgeAckMessage(plan.requestId,{ok:true,status:queued?'queued':'sent'}));
        }else{
          const reason=untracked(r.composerError) || untracked(r.status) || '发送消息失败';
          pushToast(reason,'warning');
          reply(formatBridgeAckMessage(plan.requestId,{ok:false,status:'rejected',reason}));
        }
        return;
      }
      case 'fillDraft':{
        if(!plan.text || r.readOnly())return;
        await r.fillDraft(plan.text);
        if(p.compact && !isStage())r.closeInspector();
        r.focusComposer();
        return;
      }
      case 'toast':{
        if(!plan.text)return;
        pushToast(plan.text,plan.tone??'default');
        return;
      }
      case 'copyText':{
        if(!plan.requestId || !plan.text)return;
        try{
          await Clipboard.writeText(plan.text);
          pushToast('已复制内容到剪贴板','success');
          reply(formatBridgeAckMessage(plan.requestId,{ok:true,status:'copied'}));
        }catch{
          reply(formatBridgeAckMessage(plan.requestId,{ok:false,status:'rejected',reason:'剪贴板写入失败'}));
        }
        return;
      }
      case 'persistState':{
        if(!plan.requestId)return;
        const nextState=(plan.state??null) as Record<string,unknown>|null;
        const ack=await r.canvas.setUiState(
          d.id,
          nextState,
          plan.replace!==undefined && plan.replace!==null?{replace:plan.replace}:undefined
        );
        reply(formatBridgeAckMessage(plan.requestId,ack));
        return;
      }
    }
  }

  function handleSandboxRuntimeError(msg:string,line?:number,col?:number){
    const loc=line!==undefined?` (L${line}${col!==undefined?`:${col}`:''})`:'';
    runtimeError.set(msg+loc);
  }

  function handleSandboxLinkClick(href:string){
    const target=href.trim();
    if(!target)return;
    if(!isHttpUrl(target)){
      pushToast('已拦截非 HTTP/HTTPS 沙箱链接','warning');
      return;
    }
    void openUrl(target)
      .then(res=>{if(res && res.opened===false)pushToast('无法打开外部链接','warning');})
      .catch(()=>pushToast('打开外部链接失败','danger'));
  }

  function renderSandboxSlot(d:CanvasDetail){
    if(!isWebSandboxKind(d.kind) || !p.renderSandbox)return null;
    return p.renderSandbox({
      kind:d.kind,
      canvasId:d.id,
      slug:d.slug,
      title:d.title,
      version:d.version,
      content:d.content,
      entryFile:d.entryFile??null,
      files:d.files??null,
      pendingPaths:activePendingPaths(),
      renderedSvg:d.renderedSvg??null,
      uiState:r.canvas.getUiState(d.id),
      theme:theme(),
      viewport:effectiveViewport(),
      viewSurface:viewSurface(),
      bridgeContext:buildBridgeContext(d,viewSurface()),
      stageEngine:r.canvasStageEngine(),
      reloadKey:reloadKey(),
      onRuntimeError:handleSandboxRuntimeError,
      onLinkClick:handleSandboxLinkClick,
      onMermaidSvg:svg=>{
        void r.canvas.cacheMermaidSvg(d.id,d.version,theme(),svg);
      },
      onSwitchToSource:()=>mode.set('source')
    });
  }

  function renderNativeStandaloneBody(d:CanvasDetail):JSX.Element{
    if(d.kind==='markdown'){
      return <MarkdownCanvasView content={d.content}/>;
    }
    if(d.kind==='code'){
      return <CodeCanvasView
        content={d.content}
        kind={d.kind}
        language={d.language}
        label={'画布代码 '+d.title}
        editable={canEditCurrent()}
        canInlineEdit={canEditCurrent()}
        saving={r.canvas.saving()}
        canQuote={!r.readOnly()}
        onSave={saveEditedContent}
        onRequestInlineEdit={requestInlineEdit}
        onCancelInlineEdit={()=>cancelInlineEdit(d.id)}
        onQuoteSelection={quoteCodeSelection}/>;
    }
    if(d.kind==='svg'){
      return <SvgCanvasView
        content={d.content}
        title={d.title}
        onSwitchToSource={()=>{standaloneOpen.set(false);mode.set('source');}}
        onReportError={msg=>{runtimeError.set(msg);}}
        onRepairError={msg=>{standaloneOpen.set(false);repairErrorInChat(msg);}}/>;
    }
    return <ChartCanvasView
      content={d.content}
      onSwitchToSource={()=>{standaloneOpen.set(false);mode.set('source');}}
      onReportError={msg=>{standaloneOpen.set(false);repairErrorInChat(msg);}}/>;
  }

  const canOpenStandalone=()=>!!p.onOpenStandaloneWindow || canOpenStandaloneCanvasWindow();
  const standaloneDetail=computed<CanvasDetail|null>(()=>
    canOpenStandaloneCanvasWindow() && !p.onOpenStandaloneWindow ? (detail()??null) : null
  );

  const topPad=()=>p.mobileGlass?(p.topInset?.()??0)+space.sm:(p.topInset?p.topInset():0);
  const bottomPad=()=>p.bottomInset?p.bottomInset():0;

  function handleCanvasChange(e:{value?:unknown}){
    const id=String(e.value??'');
    if(!id)return;
    hapticSelection();
    selectedId.set(id);
    const next=canvases().find(item=>item.id===id);
    if(next)selectedVersion.set(next.currentVersion);
    runtimeError.set('');
    if(isStage()){
      r.setStageCanvasId(id);
    }else if(r.activeInspector()?.kind==='canvas' && r.activeInspector()?.canvasId!==id){
      r.openInspector({kind:'canvas',canvasId:id},{replace:true});
    }
  }

  function handleVersionChange(e:{value?:unknown}){
    const ver=Number(e.value);
    if(Number.isFinite(ver) && ver>=1){
      hapticSelection();
      selectedVersion.set(Math.trunc(ver));
      runtimeError.set('');
    }
  }

  function refreshActiveCanvas(){
    void r.canvas.list(includeArchived());
    const s=selectedSummary();
    if(s){
      void r.canvas.loadDetail(s.id,{version:selectedVersion() || s.currentVersion,theme:activeThemeArg(),force:true});
      if(mode()==='diff' && compareBaseVersion()>0 && !compareDetail()){
        void r.canvas.loadDetail(s.id,{version:compareBaseVersion(),force:true});
      }
      if(isWebSandboxKind(s.kind)){
        runtimeError.set('');
        reloadKey.set(reloadKey()+1);
      }
    }
  }

  const compactCanvasTrigger=()=><View class="flex-1 flex-row items-center gap-1 overflow-hidden"
    style={{minWidth:0}}>
    <If when={!isMobileStage() && selectedSummary()?.pinned}>
      <View class="shrink-0 px-1 rounded bg-accent/80">
        <Text class={`${typeClass.micro} font-medium text-foreground`}>顶</Text>
      </View>
    </If>
    <Text class={`flex-1 ${typeClass.caption} font-medium text-foreground`}
      style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
      {selectedSummary()?.title??'选择画布'}
    </Text>
    <If when={isMobileStage()?null:selectedSummary()}>
      {s=><Text class={`shrink-0 ${typeClass.micro} text-muted-foreground`}>{canvasKindLabel(s().kind)}</Text>}
    </If>
    <View class="shrink-0">
      <Glyph name="chevronDown" size={13} tone="muted"/>
    </View>
  </View>;

  const compactVersionTrigger=()=><View class="flex-row items-center gap-1"
    style={{minWidth:0}}>
    <Text class={`${typeClass.caption} font-medium text-foreground`}
      style={{...tabular,numberOfLines:1}}>
      {`v${selectedVersion()}`}
    </Text>
    <View class="shrink-0">
      <Glyph name="chevronDown" size={13} tone="muted"/>
    </View>
  </View>;

  function renderSourceCodeView(loaded:()=>CanvasDetail){
    return <CodeCanvasView
      content={activeSourceFile()?.content ?? loaded().content}
      kind={loaded().kind}
      language={activeSourceFile()?.language || sourceLanguageFor(loaded())}
      filePath={activeSourceFile()?.path}
      isStub={activeSourceFile()?.isStub}
      label={'画布源码 '+(activeSourceFile()?`${loaded().title} / ${activeSourceFile()!.path}`:loaded().title)}
      editable={canEditCurrent()}
      canInlineEdit={canEditCurrent()}
      saving={r.canvas.saving()}
      canQuote={!r.readOnly()}
      bottomInset={bottomPad()}
      onSave={saveEditedContent}
      onRequestInlineEdit={requestInlineEdit}
      onCancelInlineEdit={()=>cancelInlineEdit(loaded().id)}
      onQuoteSelection={quoteCodeSelection}/>;
  }

  function renderViewControls(summary:()=>CanvasSummary){
    if(isMobileStage()){
      return <AppSelect variant="toolbar" accessibilityLabel="画布视图模式"
        items={[{value:'preview',title:'预览'},{value:'source',title:'源码'},{value:'diff',title:'对比'}]}
        value={mode()}
        class="shrink-0"
        onChange={e=>{
          const next=e.value;
          if(next==='preview' || next==='source' || next==='diff'){
            hapticSelection();
            mode.set(next);
          }
        }}/>;
    }
    return <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0,maxWidth:'100%'}}>
      <AppTabs variant="segmented" compact accessibilityLabel="画布视图模式">
        <AppTab label="预览" selected={mode()==='preview'} onPress={()=>{if(mode()==='preview')return;hapticSelection();mode.set('preview');}}/>
        <AppTab label="源码" selected={mode()==='source'} onPress={()=>{if(mode()==='source')return;hapticSelection();mode.set('source');}}/>
        <AppTab label="对比" selected={mode()==='diff'} onPress={()=>{if(mode()==='diff')return;hapticSelection();mode.set('diff');}}/>
      </AppTabs>

      <If when={!isPhone() && mode()==='preview' && supportsViewportSwitch(summary().kind)}>
        <AppTabs variant="segmented" compact accessibilityLabel="沙箱预览视口">
          <AppTab label="桌面" selected={viewport()==='desktop'} onPress={()=>{if(viewport()==='desktop')return;hapticSelection();viewport.set('desktop');}}/>
          <AppTab label="手机" selected={viewport()==='mobile'} onPress={()=>{if(viewport()==='mobile')return;hapticSelection();viewport.set('mobile');}}/>
        </AppTabs>
      </If>
    </View>;
  }

  function renderMoreMenu(){
    return <AppMenu open={moreMenuOpen()} onOpenChange={e=>moreMenuOpen.set(e.open)}
      placement="bottom" align="end" minWidth={200}
      trigger={<IconButton size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} icon="more" label="更多画布操作"
        hasPopup expanded={moreMenuOpen()} selected={includeArchived()}/>}>
      <>
        <If when={selectedSummary()}>
          {s=><>
            <If when={isMobileStage()}>
              <AppMenuItem size="sm" icon="refresh" label="刷新画布"
                disabled={r.canvas.listLoading() || detailLoading()}
                onSelect={()=>{moreMenuOpen.set(false);refreshActiveCanvas();}}/>
              <If when={!r.readOnly()}>
                <AppMenuItem size="sm" icon="quote" label="引用到对话" disabled={!detail()}
                  onSelect={()=>{moreMenuOpen.set(false);quoteCanvasToChat();}}/>
                <If when={!!detail() && detail()!.version!==s().currentVersion}>
                  <AppMenuItem size="sm" icon="reuse" label={`恢复 v${selectedVersion()}`}
                    disabled={r.canvas.acting()}
                    onSelect={()=>{moreMenuOpen.set(false);void restoreViewingVersion();}}/>
                </If>
              </If>
            </If>
            <AppMenuItem size="sm" icon="copy" label="复制内容" disabled={!detail()}
              onSelect={()=>{moreMenuOpen.set(false);void copyContent();}}/>
            <If when={canExportFile()}>
              <AppMenuItem size="sm" icon="down" label="导出文件" disabled={!detail()}
                onSelect={()=>{moreMenuOpen.set(false);void exportContent();}}/>
            </If>
            <If when={!r.readOnly()}>
              <AppMenuItem size="sm" icon="folderPlus" label="写入仓库文件"
                disabled={!detail() || r.disconnected() || r.canvas.exporting()}
                onSelect={()=>{moreMenuOpen.set(false);openExportRepoDialog();}}/>
            </If>
            <If when={canOpenStandalone()}>
              <AppMenuItem size="sm" icon="expand" label="独立窗口预览" disabled={!detail()}
                onSelect={()=>{moreMenuOpen.set(false);openStandalonePreview();}}/>
            </If>
            <AppMenuSeparator/>
            <If when={!r.readOnly()}>
              <AppMenuItem size="sm" icon="focus"
                label={s().pinned?'取消置顶':'置顶画布'}
                disabled={r.canvas.acting() || r.disconnected()}
                onSelect={()=>{moreMenuOpen.set(false);void togglePin();}}/>
              <AppMenuItem size="sm" icon={s().archived?'reuse':'files'}
                label={s().archived?'恢复归档':'归档画布'}
                disabled={r.canvas.acting() || r.disconnected()}
                onSelect={()=>{moreMenuOpen.set(false);void toggleArchive();}}/>
            </If>
          </>}
        </If>

        <AppMenuItem size="sm" icon="files"
          label={includeArchived()?'隐藏已归档画布':'显示已归档画布'}
          disabled={r.canvas.listLoading()}
          onSelect={()=>{moreMenuOpen.set(false);includeArchived.set(!includeArchived());}}/>

        <If when={!!selectedSummary() && !r.readOnly()}>
          <AppMenuSeparator/>
          <AppMenuItem size="sm" icon="trash" label="删除画布" danger
            disabled={r.canvas.acting() || r.disconnected()}
            onSelect={()=>{moreMenuOpen.set(false);void deleteCurrentCanvas();}}/>
        </If>
      </>
    </AppMenu>;
  }

  function renderCanvasActions(summary:()=>CanvasSummary){
    if(isMobileStage())return renderMoreMenu();
    return <View class="flex-row flex-wrap items-center gap-1" style={{minWidth:0,maxWidth:'100%'}}>
      <If when={!isStage() && !summary().archived}>
        <Action size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} variant="tonal" leadingIcon="expand" label="主区直面交互"
          onPress={()=>{hapticSelection();r.enterCanvasStage(summary().id);}}/>
      </If>
      <If when={!!detail() && detail()!.version!==summary().currentVersion && !r.readOnly()}>
        <Action size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} variant="tonal" leadingIcon="reuse" label={`恢复 v${detail()!.version}`}
          busy={r.canvas.acting()} onPress={()=>void restoreViewingVersion()}/>
      </If>
      <If when={!r.readOnly()}>
        <If when={isStage()} else={
          <Action size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} variant="secondary" leadingIcon="quote" label="引用到对话"
            disabled={!detail()}
            onPress={quoteCanvasToChat}/>
        }>
          <IconButton size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} icon="quote" label="引用到对话"
            disabled={!detail()}
            onPress={quoteCanvasToChat}/>
        </If>
      </If>
      {renderMoreMenu()}
    </View>;
  }

  return <View testID={isStage()?'canvas-stage-view':'repo-inspector-canvas'} class="flex-1" style={{minWidth:0,minHeight:0,paddingTop:topPad()}}>
    <If when={isStage()} else={
      <View
        class={p.mobileGlass
          ? 'px-3 pb-2 gap-2 border-b border-border/50'
          : 'border-b border-border/70 bg-card/85 px-3 py-2 gap-2'}
        style={{minWidth:0}}>
        <If when={isCompact()} else={
          <View class="flex-row items-center gap-2" style={{minWidth:0}}>
            <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
              <If when={canvasSelectItems().length>0} else={<View class="flex-1"/>}>
                <AppSelect variant="toolbar" accessibilityLabel="选择画布产物"
                  items={canvasSelectItems()}
                  value={selectedSummary()?.id??''}
                  minWidth={160} maxWidth={320}
                  class="flex-1"
                  style={{minWidth:0}}
                  onChange={handleCanvasChange}/>
              </If>

              <If when={versionSelectItems().length>0}>
                <AppSelect variant="toolbar" accessibilityLabel="选择画布版本"
                  items={versionSelectItems()}
                  value={String(selectedVersion())}
                  minWidth={104} maxWidth={240}
                  class="shrink-0"
                  style={{maxWidth:136}}
                  onChange={handleVersionChange}/>
              </If>
            </View>

            <View class="shrink-0 flex-row items-center gap-1">
              <IconButton size="sm" compact icon="refresh" label="刷新画布"
                disabled={r.canvas.listLoading() || detailLoading()}
                onPress={refreshActiveCanvas}/>
              <If when={!selectedSummary()}>
                {renderMoreMenu()}
              </If>
            </View>
          </View>
        }>
          <View class="flex-row items-center gap-2" style={{minWidth:0}}>
            <If when={canvasSelectItems().length>0} else={<View class="flex-1"/>}>
              <AppSelect variant="toolbar" accessibilityLabel="选择画布产物"
                items={canvasSelectItems()}
                value={selectedSummary()?.id??''}
                minWidth={200} maxWidth={320}
                class="flex-1"
                style={{minWidth:0}}
                trigger={compactCanvasTrigger()}
                onChange={handleCanvasChange}/>
            </If>

            <If when={versionSelectItems().length>0}>
              <AppSelect variant="toolbar" accessibilityLabel="选择画布版本"
                items={versionSelectItems()}
                value={String(selectedVersion())}
                minWidth={140} maxWidth={260}
                class="shrink-0"
                style={{minWidth:0}}
                trigger={compactVersionTrigger()}
                onChange={handleVersionChange}/>
            </If>

            <View class="shrink-0 flex-row items-center gap-1">
              <IconButton size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} icon="refresh" label="刷新画布"
                disabled={r.canvas.listLoading() || detailLoading()}
                onPress={refreshActiveCanvas}/>
              <If when={!selectedSummary()}>
                {renderMoreMenu()}
              </If>
            </View>
          </View>
        </If>

        <If when={selectedSummary()}>
          {summary=><View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
            {renderViewControls(summary)}
            {renderCanvasActions(summary)}
          </View>}
        </If>
      </View>
    }>
      <View testID="canvas-stage-toolbar"
        class={isMobileStage()
          ? 'border-b border-border/60 bg-background flex-row items-center pl-3 pr-1 gap-1'
          : isCompact()
            ? 'border-b border-border/60 bg-background/95 px-3 py-1 gap-2'
            : 'border-b border-border/60 bg-background/95 px-3 py-1 flex-row flex-wrap items-center justify-between gap-2'}
        style={{minWidth:0}}>
        <View class={isMobileStage()?'flex-1 flex-row items-center gap-1':'flex-row items-center gap-2'}
          style={{minWidth:0,flexGrow:1,flexShrink:1}}>
          <If when={canvasSelectItems().length>0} else={
            <Text class={captionClass}>画布</Text>
          }>
            <AppSelect variant="toolbar" accessibilityLabel="选择画布产物"
              items={canvasSelectItems()}
              value={selectedSummary()?.id??''}
              minWidth={160} maxWidth={320}
              class={isCompact()?'flex-1':undefined}
              style={isCompact()
                ? {minWidth:0}
                : {minWidth:0,maxWidth:280}}
              trigger={isCompact()?compactCanvasTrigger():undefined}
              onChange={handleCanvasChange}/>
          </If>

          <If when={versionSelectItems().length>0}>
            <AppSelect variant="toolbar" accessibilityLabel="选择画布版本"
              items={versionSelectItems()}
              value={String(selectedVersion())}
              minWidth={isCompact()?120:96} maxWidth={240}
              class="shrink-0"
              style={isMobileStage()
                ? {minWidth:0,maxWidth:Math.round(80*textScale())}
                : isCompact()
                  ? {minWidth:0}
                  : {maxWidth:124}}
              trigger={isCompact()?compactVersionTrigger():undefined}
              onChange={handleVersionChange}/>
          </If>

          <If when={isCompact() && (!isMobileStage() || !selectedSummary())}>
            <View class="shrink-0 flex-row items-center gap-1">
              <IconButton size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} icon="refresh" label="刷新画布"
                disabled={r.canvas.listLoading() || detailLoading()}
                onPress={refreshActiveCanvas}/>
              <If when={!selectedSummary()}>
                {renderMoreMenu()}
              </If>
            </View>
          </If>
        </View>

        <If when={selectedSummary()} else={
          <If when={!isCompact()}>
            <View class="shrink-0 flex-row items-center gap-1">
              <IconButton size="sm" compact icon="refresh" label="刷新画布"
                disabled={r.canvas.listLoading() || detailLoading()}
                onPress={refreshActiveCanvas}/>
              {renderMoreMenu()}
            </View>
          </If>
        }>
          {summary=><View class={isMobileStage()?'flex-row items-center gap-1':'flex-row flex-wrap items-center justify-between gap-2'}
            style={{minWidth:0,maxWidth:'100%',flexShrink:isCompact() && !isMobileStage()?1:0}}>
            {renderViewControls(summary)}
            <View class="flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
              <If when={!isCompact()}>
                <IconButton size="sm" compact icon="refresh" label="刷新画布"
                  disabled={r.canvas.listLoading() || detailLoading()}
                  onPress={refreshActiveCanvas}/>
              </If>
              {renderCanvasActions(summary)}
            </View>
          </View>}
        </If>
      </View>
    </If>

    <If when={!!runtimeError()}>
      <View testID="canvas-runtime-error-banner" accessibilityLiveRegion="polite"
        class={mobileSurface()
          ? `mx-3 my-2 ${layoutSpace.rowPad} flex-row flex-wrap items-center justify-between gap-2`
          : 'px-3 py-2 border-b bg-destructive/10 flex-row flex-wrap items-center justify-between gap-2'}
        style={mobileSurface()
          ? mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16})
          : {borderBottomColor:color.tintDangerBorder}}>
        <Text class={`flex-1 ${typeClass.caption} text-destructive`} style={{minWidth:0}}>
          {'渲染报错：'+runtimeError()}
        </Text>
        <View class="shrink-0 flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
          <If when={!r.readOnly()}>
            <Action size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} variant="tonal" leadingIcon="quote" label="带错返修"
              onPress={()=>repairErrorInChat()}/>
          </If>
          <IconButton size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} icon="close" label="关闭错误提示" onPress={()=>runtimeError.set('')}/>
        </View>
      </View>
    </If>

    <View class={'flex-1'+(p.mobileGlass?' overflow-hidden':'')}
      style={{
        minWidth:0,
        minHeight:0,
        ...(p.mobileGlass
          ? {...mobileMinimalCardSurface({tone:'muted',radius:16}),borderBottomLeftRadius:0,borderBottomRightRadius:0,borderBottomWidth:0}
          : {})
      }}>
    <If when={selectedSummary()} else={
      <If when={listInitialLoading()} else={
        <EmptyState
          testID="canvas-empty-state"
          class="flex-1"
          style={{paddingBottom:space.xl+bottomPad()}}
          icon="panelRight"
          title="暂无画布产物"
          description="对话中生成的文档、代码和图表将在这里展示。"/>
      }>
        <If when={showListSkeleton()} else={<View class="flex-1"/>}>
          <CanvasDetailSkeleton mode="preview" compact={isCompact()} bottomInset={bottomPad()}/>
        </If>
      </If>
    }>
      {summary=><View class="flex-1 relative" style={{minWidth:0,minHeight:0}}>
        <TopProgressBar active={showRefreshingBar()} zIndex={10} accessibilityLabel="正在刷新画布"/>
        <If when={detail()} else={
          <If when={!detailLoading() && !!detailLoadError()} else={
            <If when={showDetailSkeleton()} else={<View class="flex-1"/>}>
              <CanvasDetailSkeleton kind={summary().kind} mode={mode()} compact={isCompact()} bottomInset={bottomPad()}/>
            </If>
          }>
            <EmptyState
              testID="canvas-detail-error"
              class="flex-1"
              style={{paddingBottom:space.xl+bottomPad()}}
              icon="panelRight"
              title="无法加载画布内容"
              description={detailLoadError()}
              actionLabel="重试"
              actionVariant="secondary"
              onAction={()=>void r.canvas.loadDetail(summary().id,{version:selectedVersion() || summary().currentVersion,theme:activeThemeArg(),force:true})}/>
          </If>
        }>
          {loaded=><View class="flex-1" style={{minWidth:0,minHeight:0}}>
            <If when={!detailLoading() && !!detailLoadError()}>
              <View testID="canvas-refresh-error-banner" accessibilityLiveRegion="polite"
                class={mobileSurface()
                  ? `mx-3 mt-2 ${layoutSpace.rowPad} flex-row flex-wrap items-center justify-between gap-2`
                  : 'px-3 py-2 border-b bg-destructive/10 flex-row flex-wrap items-center justify-between gap-2'}
                style={mobileSurface()
                  ? mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16})
                  : {borderBottomColor:color.tintDangerBorder}}>
                <Text class={`flex-1 ${typeClass.caption} text-destructive`} style={{minWidth:0}}>
                  {'刷新失败：'+detailLoadError()}
                </Text>
                <Action size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} variant="secondary" label="重试"
                  onPress={()=>void r.canvas.loadDetail(summary().id,{version:selectedVersion() || summary().currentVersion,theme:activeThemeArg(),force:true})}/>
              </View>
            </If>
            <If when={mode()==='preview'}>
              <If when={loaded().kind==='markdown'}>
                <MarkdownCanvasView content={loaded().content} compact={isCompact()} bottomInset={bottomPad()}/>
              </If>
              <If when={loaded().kind==='code'}>
                <CodeCanvasView
                  content={loaded().content}
                  kind={loaded().kind}
                  language={loaded().language}
                  label={'画布代码 '+loaded().title}
                  editable={canEditCurrent()}
                  canInlineEdit={canEditCurrent()}
                  saving={r.canvas.saving()}
                  canQuote={!r.readOnly()}
                  bottomInset={bottomPad()}
                  onSave={saveEditedContent}
                  onRequestInlineEdit={requestInlineEdit}
                  onCancelInlineEdit={()=>cancelInlineEdit(loaded().id)}
                  onQuoteSelection={quoteCodeSelection}/>
              </If>
              <If when={loaded().kind==='svg'}>
                <SvgCanvasView
                  content={loaded().content}
                  title={loaded().title}
                  bottomInset={bottomPad()}
                  onSwitchToSource={()=>mode.set('source')}
                  onReportError={msg=>{runtimeError.set(msg);}}
                  onRepairError={msg=>repairErrorInChat(msg)}/>
              </If>
              <If when={loaded().kind==='chart'}>
                <ChartCanvasView
                  content={loaded().content}
                  compact={isCompact()}
                  bottomInset={bottomPad()}
                  onSwitchToSource={()=>mode.set('source')}
                  onReportError={msg=>repairErrorInChat(msg)}/>
              </If>
              <If when={isWebSandboxKind(loaded().kind)}>
                <If when={standaloneOpen() && !!standaloneDetail()} else={
                  <If when={!!p.renderSandbox} else={
                    <SandboxWebCanvasView
                      kind={loaded().kind as SandboxCanvasProps['kind']}
                      canvasId={loaded().id}
                      slug={loaded().slug}
                      title={loaded().title}
                      version={loaded().version}
                      content={loaded().content}
                      entryFile={loaded().entryFile??null}
                      files={loaded().files??null}
                      pendingPaths={activePendingPaths()}
                      renderedSvg={loaded().renderedSvg??null}
                      uiState={r.canvas.getUiState(loaded().id)}
                      viewSurface={viewSurface()}
                      bridgeContext={buildBridgeContext(loaded(),viewSurface())}
                      theme={theme()}
                      viewport={effectiveViewport()}
                      mobileStage={isPhone() && isStage()}
                      reloadKey={reloadKey()}
                      bottomInset={bottomPad()}
                      hideToolbar={supportsViewportSwitch(loaded().kind)}
                      onViewportChange={v=>viewport.set(v)}
                      onReload={()=>{runtimeError.set('');}}
                      onRuntimeError={handleSandboxRuntimeError}
                      onLinkClick={handleSandboxLinkClick}
                      onMermaidSvg={svg=>{
                        const cur=loaded();
                        void r.canvas.cacheMermaidSvg(cur.id,cur.version,theme(),svg);
                      }}
                      onEvaluateBridgeMessage={raw=>evaluateBridgeMessageFor(loaded(),raw)}
                      onBridgeDispatch={(plan,reply)=>handleBridgeDispatch(loaded(),plan,reply)}
                      onSwitchToSource={()=>mode.set('source')}/>
                  }>
                    <View class="flex-1" style={{minWidth:0,minHeight:0}}>
                      {()=>renderSandboxSlot(loaded())}
                    </View>
                  </If>
                }>
                  <View testID="canvas-standalone-paused" class="flex-1 items-center justify-center p-6 bg-background"
                    style={{minHeight:180,paddingBottom:space.xl+bottomPad()}}>
                    <View class={`w-full bg-card border border-border rounded-[10px] ${layoutSpace.cardPad} ${layoutSpace.cardGap} items-center`} style={{maxWidth:380}}>
                      <Glyph name="expand" size={22} tone="muted" animate={false}/>
                      <Text role="header" accessibilityLevel={2} class={`${headingClass} text-center`}>已在独立窗口中预览</Text>
                      <Text class={`${captionClass} text-center`}>
                        当前画布已在独立窗口中打开，关闭窗口后将恢复此处展示。
                      </Text>
                      <View class="flex-row flex-wrap items-center justify-center gap-2">
                        <Action size="sm" variant="primary" leadingIcon="close" label="关闭独立窗口并恢复"
                          onPress={()=>{hapticSelection();standaloneOpen.set(false);}}/>
                        <Action size="sm" variant="secondary" leadingIcon="fileCode" label="查看源码"
                          onPress={()=>{hapticSelection();mode.set('source');}}/>
                      </View>
                    </View>
                  </View>
                </If>
              </If>
            </If>

            <If when={mode()==='source'}>
              <View class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column'}}
                onLayout={e=>{
                  const w=e.bounds.size.width;
                  if(w>0 && Math.abs(w-untracked(sourcePanelWidth))>0.5)sourcePanelWidth.set(w);
                }}>
                <If when={showDesktopSourceTree()} else={
                  <View class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
                    <If when={hasSourceFileList()}>
                      <View testID="canvas-source-file-picker"
                        class="flex-row items-center gap-2 px-3 py-1 border-b border-border/60 bg-card/70"
                        style={{minHeight:34,minWidth:0}}>
                        <AppSelect variant="toolbar"
                          accessibilityLabel="选择源码虚拟文件"
                          searchable={sourceFileSelectItems().length>6}
                          searchPlaceholder="筛选虚拟文件"
                          searchAccessibilityLabel="筛选源码虚拟文件"
                          items={sourceFileSelectItems()}
                          value={activeSourceFile()?.path??''}
                          minWidth={200} maxWidth={340}
                          class="flex-1"
                          style={{minWidth:0}}
                          trigger={<View class="flex-1 flex-row items-center gap-2 overflow-hidden" style={{minWidth:0}}>
                            <View class="shrink-0">
                              <Glyph name="fileCode" size={13} tone="muted" animate={false}/>
                            </View>
                            <Text class={`flex-1 ${typeClass.caption} font-medium text-foreground`}
                              style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
                              {activeSourceFile()?.path??'选择文件'}
                            </Text>
                            <Text class={`shrink-0 ${typeClass.micro} text-muted-foreground`} style={tabular}>
                              {`${sourceFiles().length} 文件`}
                            </Text>
                            <View class="shrink-0">
                              <Glyph name="chevronDown" size={13} tone="muted" animate={false}/>
                            </View>
                          </View>}
                          onChange={e=>{
                            const next=String(e.value??'');
                            if(next)selectSourceFile(next);
                          }}/>
                      </View>
                    </If>
                    {renderSourceCodeView(loaded)}
                  </View>
                }>
                  <SplitGroup axis="horizontal" class="flex-1" subtleHandle
                    handleAccessibilityLabel="调整源码文件列表宽度"
                    onReset={()=>sourceTreeWidth.set(204)}>
                    <ResizablePanel size={sourceTreeWidth()} minSize={164} maxSize={300}
                      onResize={e=>sourceTreeWidth.set(e.size)}>
                      <View testID="canvas-source-file-tree" class="flex-1 bg-sidebar/50 border-r border-border/60" style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
                        <View class="flex-row items-center justify-between gap-2 px-3 py-0.5 border-b border-border/60" style={{minHeight:32,minWidth:0}}>
                          <Text class={`${typeClass.micro} font-semibold text-muted-foreground`} style={tabular}>
                            {`文件 (${sourceFiles().length})`}
                          </Text>
                          <If when={sourcePendingCount()>0}>
                            <Text class={`shrink-0 ${typeClass.micro} text-warning`} style={tabular}>
                              {`${sourcePendingCount()} 占位`}
                            </Text>
                          </If>
                        </View>
                        <AppScroll class="flex-1" style={{minHeight:0}}
                          contentStyle={{padding:space.xs,paddingBottom:space.md+bottomPad(),gap:2}}>
                          <Each of={sourceTreeNodes()} key={node=>(node.isDir?'d:':'f:')+node.path}>
                            {node=>{
                              const hidden=()=>isHiddenByCollapsedDir(node(),collapsedDirs());
                              const dirCollapsed=()=>!!collapsedDirs()[node().path];
                              const active=()=>!node().isDir && activeSourceFile()?.path===node().path;
                              const isPending=()=>!node().isDir && (node().isStub || pendingPathSet().has(node().path));
                              return <If when={!hidden()}>
                                <If when={node().isDir} else={
                                  <Button
                                    testID={`canvas-source-file-${node().path}`}
                                    accessibilityLabel={`查看源码文件 ${node().path}${node().isEntry?'（入口文件）':''}${isPending()?'（待写入）':''}`}
                                    selected={active()}
                                    onPress={()=>selectSourceFile(node().path)}
                                    class={'flex-row items-center gap-1.5 pr-2 py-1 rounded-md hover:bg-muted active:bg-accent selected:bg-accent '+focusRingClass}
                                    style={{paddingLeft:space.sm+node().depth*space.md,minHeight:28,minWidth:0,...pressTransition()}}>
                                    <View class="shrink-0">
                                      <Glyph name="fileCode" size={13} tone={active()?'action-soft':'muted'} animate={false}/>
                                    </View>
                                    <Text class={active()?'flex-1 text-action-soft-foreground':'flex-1 text-foreground'}
                                      style={{...codeFont,...typeScale.caption,fontWeight:active()?600:400,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
                                      {node().name}
                                    </Text>
                                    <If when={node().isEntry}>
                                      <View class="shrink-0 px-1 rounded bg-action-soft">
                                        <Text class={`${typeClass.micro} font-medium text-action-soft-foreground`}>入口</Text>
                                      </View>
                                    </If>
                                    <If when={isPending()}>
                                      <StatusDot tone="warning" activity="waiting"/>
                                    </If>
                                  </Button>
                                }>
                                  <Button
                                    testID={`canvas-source-dir-${node().path}`}
                                    accessibilityLabel={`${dirCollapsed()?'展开':'折叠'}目录 ${node().path}，包含 ${node().fileCount} 个文件`}
                                    expanded={!dirCollapsed()}
                                    onPress={()=>toggleSourceDir(node().path)}
                                    class={'flex-row items-center gap-1 pr-2 py-1 rounded-md hover:bg-muted/70 active:bg-accent '+focusRingClass}
                                    style={{paddingLeft:space.sm+node().depth*space.md,minHeight:26,minWidth:0,...pressTransition()}}>
                                    <View class="shrink-0">
                                      <Glyph name={dirCollapsed()?'chevronRight':'chevronDown'} size={11} tone="muted" animate={false}/>
                                    </View>
                                    <View class="shrink-0">
                                      <Glyph name="folder" size={13} tone="muted" animate={false}/>
                                    </View>
                                    <Text class={`flex-1 ${typeClass.caption} font-medium text-muted-foreground`}
                                      style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                                      {node().name}
                                    </Text>
                                    <Text class={`shrink-0 ${typeClass.micro} text-muted-foreground`} style={tabular}>
                                      {String(node().fileCount)}
                                    </Text>
                                  </Button>
                                </If>
                              </If>;
                            }}
                          </Each>
                        </AppScroll>
                      </View>
                    </ResizablePanel>
                    <ResizablePanel class="flex-1" style={{minWidth:0,minHeight:0}}>
                      {renderSourceCodeView(loaded)}
                    </ResizablePanel>
                  </SplitGroup>
                </If>
              </View>
            </If>

            <If when={mode()==='diff'}>
              <View class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column'}}
                onLayout={e=>{
                  const w=e.bounds.size.width;
                  if(w>0 && Math.abs(w-untracked(diffPanelWidth))>0.5)diffPanelWidth.set(w);
                }}>
                <If when={compareSelectItems().length>0} else={
                  <EmptyState
                    testID="canvas-diff-empty"
                    class="flex-1"
                    style={{paddingBottom:space.xl+bottomPad()}}
                    icon="fileDiff"
                    title="暂无历史版本可对比"
                    description="画布保存多个版本后，可在此对比任意版本差异。"/>
                }>
                  <View class="flex-row flex-wrap items-center justify-between gap-2 px-3 py-0.5 border-b border-border/60 bg-card/70" style={{minHeight:32,minWidth:0}}>
                    <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                      <AppSelect variant="toolbar" accessibilityLabel="选择对比基准版本"
                        items={compareSelectItems()}
                        value={String(compareBaseVersion())}
                        minWidth={112} maxWidth={180}
                        class="shrink-0"
                        onChange={e=>{
                          const ver=Number(e.value);
                          if(Number.isFinite(ver) && ver>=1){
                            hapticSelection();
                            compareBaseVersion.set(Math.trunc(ver));
                          }
                        }}/>
                      <Text class={`shrink-0 ${captionClass}`} style={tabular}>{`-> v${loaded().version}`}</Text>
                    </View>
                    <If when={multiFileDiffSummary()} else={
                      <Text class={captionClass} style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{loaded().slug}</Text>
                    }>
                      {diffSum=><View testID="canvas-multifile-diff-summary" class="flex-row items-center gap-2 shrink-0">
                        <Text class={captionClass} style={tabular}>
                          {diffSum().changed?`${diffSum().changedFiles}/${diffSum().entries.length} 文件变更`:'无文件变更'}
                        </Text>
                        <If when={diffSum().totalAddedLines>0}>
                          <Text class={`${typeClass.caption} text-success font-medium`} style={tabular}>{`+${diffSum().totalAddedLines}`}</Text>
                        </If>
                        <If when={diffSum().totalRemovedLines>0}>
                          <Text class={`${typeClass.caption} text-destructive font-medium`} style={tabular}>{`-${diffSum().totalRemovedLines}`}</Text>
                        </If>
                      </View>}
                    </If>
                  </View>

                  <If when={compareDetail()} else={
                    <If when={!compareLoading() && !!compareLoadError()} else={
                      <If when={showCompareSkeleton()} else={<View class="flex-1"/>}>
                        <CanvasDiffSkeleton bottomInset={bottomPad()}/>
                      </If>
                    }>
                      <EmptyState
                        testID="canvas-compare-error"
                        class="flex-1"
                        style={{paddingBottom:space.xl+bottomPad()}}
                        icon="fileDiff"
                        title="无法加载对比版本"
                        description={compareLoadError()}
                        actionLabel="重试"
                        actionVariant="secondary"
                        onAction={()=>void r.canvas.loadDetail(summary().id,{version:compareBaseVersion(),force:true})}/>
                    </If>
                  }>
                    {base=><If when={multiFileDiffSummary()} else={
                      <DiffView
                        class="flex-1"
                        oldValue={base().content}
                        newValue={loaded().content}
                        language={sourceLanguageFor(loaded())}
                        layout={diffLayout()}
                        inline="wordAlt"
                        lineHeight={r.mobile?24:22}
                        contentInset={{bottom:bottomPad()}}/>
                    }>
                      {diffSum=><If when={activeDiffEntry()} else={
                        <DiffView
                          class="flex-1"
                          oldValue={base().content}
                          newValue={loaded().content}
                          language={sourceLanguageFor(loaded())}
                          layout={diffLayout()}
                          inline="wordAlt"
                          lineHeight={r.mobile?24:22}
                          contentInset={{bottom:bottomPad()}}/>
                      }>
                        {entry=><If when={showDesktopDiffFileList()} else={
                          <View class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
                            <View testID="canvas-diff-file-picker"
                              class="flex-row items-center gap-2 px-3 py-1 border-b border-border/60 bg-card/70"
                              style={{minHeight:34,minWidth:0}}>
                              <AppSelect variant="toolbar"
                                accessibilityLabel="选择对比虚拟文件"
                                searchable={diffFileSelectItems().length>6}
                                searchPlaceholder="筛选对比文件"
                                searchAccessibilityLabel="筛选对比虚拟文件"
                                items={diffFileSelectItems()}
                                value={entry().path}
                                minWidth={220} maxWidth={360}
                                class="flex-1"
                                style={{minWidth:0}}
                                trigger={<View class="flex-1 flex-row items-center gap-2 overflow-hidden" style={{minWidth:0}}>
                                  <View class="shrink-0 px-1 rounded" style={{backgroundColor:diffStatusBadge(entry().status).bgColor}}>
                                    <Text class={`${typeClass.micro} font-semibold ${diffStatusBadge(entry().status).textClass}`}>
                                      {diffStatusBadge(entry().status).code}
                                    </Text>
                                  </View>
                                  <Text class={`flex-1 ${typeClass.caption} font-medium text-foreground`}
                                    style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
                                    {entry().path}
                                  </Text>
                                  <If when={entry().addedLines>0 || entry().removedLines>0}>
                                    <View class="shrink-0 flex-row items-center gap-1">
                                      <If when={entry().addedLines>0}>
                                        <Text class={`${typeClass.micro} text-success font-medium`} style={tabular}>{`+${entry().addedLines}`}</Text>
                                      </If>
                                      <If when={entry().removedLines>0}>
                                        <Text class={`${typeClass.micro} text-destructive font-medium`} style={tabular}>{`-${entry().removedLines}`}</Text>
                                      </If>
                                    </View>
                                  </If>
                                  <View class="shrink-0">
                                    <Glyph name="chevronDown" size={13} tone="muted" animate={false}/>
                                  </View>
                                </View>}
                                onChange={e=>{
                                  const next=String(e.value??'');
                                  if(next)selectDiffFile(next);
                                }}/>
                            </View>
                            <DiffView
                              class="flex-1"
                              oldValue={diffBaseFilesMap().get(entry().path)??''}
                              newValue={diffTargetFilesMap().get(entry().path)??''}
                              language={entry().language || inferCanvasFileLanguage(entry().path)}
                              layout={diffLayout()}
                              inline="wordAlt"
                              lineHeight={r.mobile?24:22}
                              contentInset={{bottom:bottomPad()}}/>
                          </View>
                        }>
                          <SplitGroup axis="horizontal" class="flex-1" subtleHandle
                            handleAccessibilityLabel="调整对比文件列表宽度"
                            onReset={()=>diffTreeWidth.set(224)}>
                            <ResizablePanel size={diffTreeWidth()} minSize={180} maxSize={340}
                              onResize={e=>diffTreeWidth.set(e.size)}>
                              <View testID="canvas-diff-file-list" class="flex-1 bg-sidebar/50 border-r border-border/60" style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
                                <AppScroll class="flex-1" style={{minHeight:0}}
                                  contentStyle={{padding:space.xs,paddingBottom:space.md+bottomPad(),gap:2}}>
                                  <Each of={diffSum().entries} key={item=>item.path}>
                                    {item=>{
                                      const active=()=>entry().path===item().path;
                                      const badge=()=>diffStatusBadge(item().status);
                                      return <Button
                                        testID={`canvas-diff-file-${item().path}`}
                                        accessibilityLabel={`对比文件 ${item().path}，${badge().label}${item().addedLines>0?`，新增 ${item().addedLines} 行`:''}${item().removedLines>0?`，删除 ${item().removedLines} 行`:''}`}
                                        selected={active()}
                                        onPress={()=>selectDiffFile(item().path)}
                                        class={'flex-row items-center gap-1.5 px-2 py-1 rounded-md hover:bg-muted active:bg-accent selected:bg-accent '+focusRingClass}
                                        style={{minHeight:28,minWidth:0,...pressTransition()}}>
                                        <View class="shrink-0 px-1 rounded items-center justify-center" style={{minWidth:18,backgroundColor:badge().bgColor}}>
                                          <Text class={`${typeClass.micro} font-semibold ${badge().textClass}`}>{badge().code}</Text>
                                        </View>
                                        <Text class={active()?'flex-1 text-action-soft-foreground':'flex-1 text-foreground'}
                                          style={{...codeFont,...typeScale.caption,fontWeight:active()?600:400,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
                                          {item().path}
                                        </Text>
                                        <If when={item().addedLines>0 || item().removedLines>0}>
                                          <View class="shrink-0 flex-row items-center gap-1">
                                            <If when={item().addedLines>0}>
                                              <Text class={`${typeClass.micro} text-success font-medium`} style={tabular}>{`+${item().addedLines}`}</Text>
                                            </If>
                                            <If when={item().removedLines>0}>
                                              <Text class={`${typeClass.micro} text-destructive font-medium`} style={tabular}>{`-${item().removedLines}`}</Text>
                                            </If>
                                          </View>
                                        </If>
                                      </Button>;
                                    }}
                                  </Each>
                                </AppScroll>
                              </View>
                            </ResizablePanel>
                            <ResizablePanel class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column'}}
                              onLayout={e=>{
                                const w=e.bounds.size.width;
                                if(w>0 && Math.abs(w-untracked(diffCodeWidth))>0.5)diffCodeWidth.set(w);
                              }}>
                              <View class="flex-row items-center justify-between gap-2 px-3 py-0.5 border-b border-border/60 bg-card/60" style={{minHeight:28,minWidth:0}}>
                                <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
                                  <View class="shrink-0 px-1.5 rounded" style={{backgroundColor:diffStatusBadge(entry().status).bgColor}}>
                                    <Text class={`${typeClass.micro} font-medium ${diffStatusBadge(entry().status).textClass}`}>
                                      {diffStatusBadge(entry().status).label}
                                    </Text>
                                  </View>
                                  <Text class="text-foreground font-medium"
                                    style={{...codeFont,...typeScale.caption,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
                                    {entry().path}
                                  </Text>
                                </View>
                                <View class="shrink-0 flex-row items-center gap-2">
                                  <If when={entry().addedLines>0}>
                                    <Text class={`${typeClass.micro} text-success font-medium`} style={tabular}>{`+${entry().addedLines}`}</Text>
                                  </If>
                                  <If when={entry().removedLines>0}>
                                    <Text class={`${typeClass.micro} text-destructive font-medium`} style={tabular}>{`-${entry().removedLines}`}</Text>
                                  </If>
                                  <Text class="text-muted-foreground" style={{...codeFont,...typeScale.micro}}>
                                    {entry().language}
                                  </Text>
                                </View>
                              </View>
                              <DiffView
                                class="flex-1"
                                oldValue={diffBaseFilesMap().get(entry().path)??''}
                                newValue={diffTargetFilesMap().get(entry().path)??''}
                                language={entry().language || inferCanvasFileLanguage(entry().path)}
                                layout={diffLayout()}
                                inline="wordAlt"
                                lineHeight={r.mobile?24:22}
                                contentInset={{bottom:bottomPad()}}/>
                            </ResizablePanel>
                          </SplitGroup>
                        </If>}
                      </If>}
                    </If>}
                  </If>
                </If>
              </View>
            </If>
          </View>}
        </If>
      </View>}
    </If>
    </View>

    <AppDialog open={!!exportRepoTarget()} testID="canvas-export-repo-dialog" accessibilityLabel="写入仓库文件"
      padding={isCompact()?space.lg:space.xxl}
      closeOnEscape={!exportRepoBusy()} closeOnBackdropPress={!exportRepoBusy()}
      onOpenChange={e=>{if(!e.open)closeExportRepoDialog();}}
      onClose={retainedExportRepoTarget.clear}
      cardStyle={{width:Math.min(460,Math.max(280,windowSize().width-space.gutter)),...dialogStyles.form}}>
      <If when={retainedExportRepoTarget.value()}>
        {target=>{
          const isAll=()=>target().isMultiFile && exportRepoMode()==='all';
          return <>
            <View class="flex-row items-center justify-between gap-2">
              <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>
                {target().isMultiFile?'写入仓库':'写入仓库文件'}
              </Text>
              <IconButton size="md" touch={r.mobile} icon="close" label="关闭写入仓库弹窗"
                disabled={exportRepoBusy()} onPress={closeExportRepoDialog}/>
            </View>
            <Text class={captionClass} style={dialogStyles.description}>
              {isAll()
                ? `将画布「${target().title}」(v${target().version}) 的全部 ${target().fileCount} 个虚拟文件按原有目录结构写入指定仓库目录，缺失的目录将自动创建。`
                : target().isMultiFile
                  ? `将画布「${target().title}」(v${target().version}) 中的 ${exportRepoSelectedFile() || target().files[0]?.path || ''} 写入当前仓库目录，缺失的父目录将自动创建。`
                  : `将画布「${target().title}」(v${target().version}) 写入当前仓库目录，缺失的父目录将自动创建。`}
            </Text>
            <If when={target().isMultiFile}>
              <AppTabs variant="segmented" equal accessibilityLabel="选择写入仓库范围">
                <AppTab label="当前文件" selected={exportRepoMode()==='file'}
                  disabled={exportRepoBusy()} class="disabled:opacity-50"
                  onPress={()=>{
                    if(exportRepoBusy() || exportRepoMode()==='file')return;
                    hapticSelection();
                    exportRepoMode.set('file');
                    if(exportRepoError())exportRepoError.set('');
                  }}/>
                <AppTab label={`整套目录 (${target().fileCount})`} tabular selected={exportRepoMode()==='all'}
                  disabled={exportRepoBusy()} class="disabled:opacity-50"
                  onPress={()=>{
                    if(exportRepoBusy() || exportRepoMode()==='all')return;
                    hapticSelection();
                    exportRepoMode.set('all');
                    if(exportRepoError())exportRepoError.set('');
                  }}/>
              </AppTabs>
            </If>
            <If when={target().isMultiFile && !isAll()}>
              <View class="gap-2">
                <Text class="text-foreground" style={dialogStyles.label}>画布虚拟文件</Text>
                <AppSelect accessibilityLabel="选择要导出的画布虚拟文件"
                  disabled={exportRepoBusy()}
                  searchable={target().files.length>6}
                  searchPlaceholder="筛选虚拟文件"
                  searchAccessibilityLabel="筛选要导出的画布虚拟文件"
                  items={target().files.map(f=>({
                    value:f.path,
                    title:f.isEntry?`${f.path} (入口)`:f.path
                  }))}
                  value={exportRepoSelectedFile()}
                  onChange={e=>{
                    const next=String(e.value??'');
                    if(!next)return;
                    exportRepoSelectedFile.set(next);
                    if(!exportRepoFilePathDirty)exportRepoFilePath.set(next);
                    if(exportRepoError())exportRepoError.set('');
                  }}/>
              </View>
            </If>
            <View class="gap-2">
              <Text class="text-foreground" style={dialogStyles.label}>
                {isAll()?'仓库内目标目录':'仓库内相对路径'}
              </Text>
              <AppInput autoFocus autoCorrect={false} spellCheck={false}
                accessibilityLabel={isAll()?'仓库内目标目录':'仓库内相对路径'}
                placeholder={isAll()?`例如 prototypes/${target().slug || 'canvas'}`:'例如 docs/design.md'}
                submitBehavior="submit"
                disabled={exportRepoBusy()}
                onSubmit={()=>void submitExportToRepo()}
                value={activeExportRepoPath()}
                onChange={e=>{
                  if(isAll()){
                    exportRepoDirPath.set(e.value);
                  }else{
                    exportRepoFilePathDirty=true;
                    exportRepoFilePath.set(e.value);
                  }
                  if(exportRepoError())exportRepoError.set('');
                }}/>
            </View>
            <If when={exportRepoError()}>
              {err=><Text accessibilityLiveRegion="polite" class="text-destructive" style={{...typeScale.label,fontWeight:400}}>{err()}</Text>}
            </If>
            <View style={dialogStyles.actions}>
              <Action variant="ghost" touch={r.mobile} label="取消" disabled={exportRepoBusy()} onPress={closeExportRepoDialog}/>
              <Action variant="primary" touch={r.mobile} label={isAll()?'写入目录':'写入文件'}
                disabled={exportRepoBusy() || !activeExportRepoPath().trim()}
                busy={r.canvas.exporting()} busyLabel="正在写入"
                onPress={()=>void submitExportToRepo()}/>
            </View>
          </>;
        }}
      </If>
    </AppDialog>

    <If when={standaloneDetail()}>
      {d=><CanvasStandaloneWindow
        open={standaloneOpen()}
        windowId="canvas-standalone-preview"
        canvasId={d().id}
        slug={d().slug}
        title={d().title}
        kind={d().kind}
        version={d().version}
        content={d().content}
        entryFile={d().entryFile??null}
        files={d().files??null}
        pendingPaths={activePendingPaths()}
        renderedSvg={d().renderedSvg??null}
        uiState={r.canvas.getUiState(d().id)}
        bridgeContext={buildBridgeContext(d(),'standalone')}
        theme={theme()}
        onClose={()=>{
          cancelInlineEdit(d().id);
          standaloneOpen.set(false);
        }}
        onRuntimeError={handleSandboxRuntimeError}
        onLinkClick={handleSandboxLinkClick}
        onMermaidSvg={svg=>{
          const cur=d();
          void r.canvas.cacheMermaidSvg(cur.id,cur.version,theme(),svg);
        }}
        onEvaluateBridgeMessage={raw=>evaluateBridgeMessageFor(d(),raw)}
        onBridgeDispatch={(plan,reply)=>handleBridgeDispatch(d(),plan,reply)}
        onQuoteToChat={r.readOnly()?undefined:()=>{standaloneOpen.set(false);quoteCanvasToChat();}}
        renderBody={isWebSandboxKind(d().kind)?undefined:()=><View class="flex-1" style={{minWidth:0,minHeight:0}}>
          {()=>renderNativeStandaloneBody(d())}
        </View>}/>}
    </If>
  </View>;
}
