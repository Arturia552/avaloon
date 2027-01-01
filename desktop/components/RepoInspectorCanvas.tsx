import {batch,cleanup,Clipboard,colorScheme,computed,effect,linkedSignal,openUrl,platform,signal,Text,untracked,View,windowSize,type JSX} from 'nsh';
import {FileDialog,isAvailable as desktopAvailable} from 'nsh/desktop';
import {writeFile} from 'fs/promises';
import {
  canvasKindLabel,
  formatBridgeAckMessage,
  isWebSandboxKind,
  supportsViewportSwitch,
  type BridgeDispatchPlan,
  type CanvasBridgeContext,
  type CanvasDetail,
  type CanvasInlineEditResponse,
  type CanvasKind,
  type CanvasSummary,
  type CanvasTheme,
  type CanvasViewSurface,
  type CanvasViewportMode,
  type SandboxCanvasProps
} from '../../shared/canvas';
import {formatAccessError} from '../../shared/request';
import {deferEffect} from '../defer';
import {sourceCodeReference} from '../store/diffReference';
import {isRequirementActive,type RepoStore} from '../store/repoStore';
import {
  Action,AppDialog,AppInput,AppMenu,AppMenuItem,AppMenuSeparator,AppSelect,AppTab,AppTabs,DiffView,EmptyState,Glyph,IconButton,SkeletonBlock,TopProgressBar,
  captionClass,codeFont,color,confirmAlert,createDelayedReveal,createRetainedValue,dialogStyles,hapticImpact,hapticSelection,headingClass,layoutSpace,mobileMinimalCardSurface,mobileTouchSize,
  pushToast,radius,space,tabular,textScale,typeClass,typeScale
} from '../../shared/ui';
import {CanvasStandaloneWindow,canOpenStandaloneCanvasWindow} from './canvas/CanvasStandaloneWindow';
import {ChartCanvasView} from './canvas/ChartCanvasView';
import {CodeCanvasView,type CodeCanvasInlineEditRequest} from './canvas/CodeCanvasView';
import {MarkdownCanvasView} from './canvas/MarkdownCanvasView';
import {SandboxWebCanvasView} from './canvas/SandboxWebCanvasView';
import {SvgCanvasView} from './canvas/SvgCanvasView';

export type CanvasViewMode='preview'|'source'|'diff';
export type CanvasContainerVariant='inspector'|'stage';

export type RepoInspectorCanvasProps={
  repo:RepoStore;
  variant?:CanvasContainerVariant;
  compact?:boolean;
  mobileGlass?:boolean;
  topInset?:()=>number;
  bottomInset?:()=>number;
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

type ExportRepoTarget={
  canvasId:string;
  version:number;
  title:string;
};

function sourceLanguageFor(detail:CanvasDetail):string{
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
      <View class="flex-row items-center justify-between gap-2 px-3 py-0.5 border-b border-border/60 bg-card/70" style={{minHeight:mobileTouchSize()??32}}>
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
  const exportRepoPath=signal('');
  const exportRepoError=signal('');
  const exportRepoConfirming=signal(false);
  let disposed=false;

  const isStage=()=>p.variant==='stage';
  const viewSurface=():CanvasViewSurface=>isStage()?'stage':'inspector';
  const isCompact=()=>!!p.compact || r.mobile;
  const isPhone=()=>r.mobile;
  const isMobileStage=()=>isPhone() && isStage();
  const effectiveViewport=computed<CanvasViewportMode>(()=>isPhone()?'desktop':viewport());
  const touch=mobileTouchSize();
  const controlHeight=touch?34:28;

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
  const diffLayout=computed<'unified'|'split'>(()=>!isCompact() && platform.desktop && diffPanelWidth()>=840*textScale()?'split':'unified');
  const mobileSurface=()=>!!p.mobileGlass || !platform.desktop;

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
  let lastInlineContext=untracked(()=>`${selectedSummary()?.id??''}\0${selectedVersion()}\0${mode()}`);
  let lastInlineCanvasId=untracked(()=>selectedSummary()?.id??'');
  effect(()=>{
    const curId=selectedSummary()?.id??'';
    const nextContext=`${curId}\0${selectedVersion()}\0${mode()}`;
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
    title:`${item.pinned?'[置顶] ':''}${item.title} (${canvasKindLabel(item.kind)} · v${item.currentVersion}${item.archived?' · 已归档':''})`
  })));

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

  async function copyContent(){
    const d=detail();
    if(!d)return;
    try{
      await Clipboard.writeText(d.content);
      pushToast('已复制画布内容','success');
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
    const ext=defaultExtension(d.kind,d.language);
    const filename=`${d.slug}-v${d.version}.${ext}`;
    const repoRoot=r.activeRepo().trim();
    const defaultDir=!r.isRemotePeer && /^(?:[A-Za-z]:[\\/]|\/|\\\\)/.test(repoRoot)?repoRoot:undefined;
    try{
      const targetPath=await FileDialog.saveFile({
        title:'导出画布文件',
        buttonLabel:'导出',
        fileName:filename,
        ...(defaultDir?{directory:defaultDir}:{}),
        filters:[{name:`${canvasKindLabel(d.kind)} (*.${ext})`,extensions:[ext]}]
      });
      if(disposed || !targetPath)return;
      await writeFile(targetPath,d.content);
      if(!disposed)pushToast(`已导出到 ${targetPath}`,'success');
    }catch(e){
      if(!disposed)pushToast(formatAccessError(e,'导出文件失败'),'danger');
    }
  }

  function openExportRepoDialog(){
    const d=detail();
    if(!d || r.readOnly() || r.disconnected())return;
    const ext=defaultExtension(d.kind,d.language);
    const defaultName=d.slug.toLowerCase().endsWith('.'+ext)?d.slug:`${d.slug}.${ext}`;
    batch(()=>{
      exportRepoTarget.set({
        canvasId:d.id,
        version:d.version,
        title:d.title
      });
      exportRepoPath.set(defaultName);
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
    const relativePath=exportRepoPath().trim();
    if(!target || !relativePath || exportRepoBusy() || r.readOnly() || r.disconnected())return;
    exportRepoError.set('');
    const req={canvasId:target.canvasId,version:target.version,relativePath};
    let overwritten=false;
    let res=await r.canvas.exportToRepo({...req,overwrite:false});
    if(disposed)return;
    if(res.status==='exists'){
      exportRepoConfirming.set(true);
      let answer:Awaited<ReturnType<typeof confirmAlert>>|undefined;
      try{
        answer=await confirmAlert({
          title:'覆盖已有文件？',
          description:`仓库中已存在 ${relativePath}，是否使用画布「${target.title}」(v${target.version}) 的内容覆盖该文件？`,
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
      pushToast(`${overwritten?'已覆盖写入':'已写入仓库文件'} ${res.response.relativePath}`,'success');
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

  async function saveEditedContent(nextContent:string,changeNote?:string):Promise<boolean>{
    const d=detail();
    if(!d)return false;
    const note=changeNote?.trim() || '手动编辑保存';
    const saved=await r.canvas.save({
      slug:d.slug,
      title:d.title,
      kind:d.kind,
      ...(d.language?{language:d.language}:{}),
      content:nextContent,
      changeNote:note,
      expectedVersion:d.currentVersion
    });
    if(!saved)return false;
    batch(()=>{
      selectedVersion.set(saved.version);
      runtimeError.set('');
    });
    pushToast(`已保存为 v${saved.version}`,'success');
    return true;
  }

  async function requestInlineEdit(req:CodeCanvasInlineEditRequest):Promise<CanvasInlineEditResponse|null>{
    const d=detail();
    if(!d || !canEditCurrent())return null;
    activeInlineCanvasId=d.id;
    try{
      const res=await r.canvas.inlineEdit({
        canvasId:d.id,
        version:d.version,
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

  function quoteCodeSelection(startLine:number,endLine:number,excerpt:string){
    const d=detail();
    if(!d || r.readOnly())return;
    const ext=defaultExtension(d.kind,d.language);
    const ref=sourceCodeReference({
      path:`canvas/${d.slug}-v${d.version}.${ext}`,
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

  const selectClass=(extra?:string)=>(extra?extra+' ':'')+'overflow-hidden hover:bg-muted'
    +(p.mobileGlass?'':' border-transparent bg-secondary/75');
  const selectSurfaceStyle=()=>p.mobileGlass
    ? {...mobileMinimalCardSurface({tone:'muted',radius:14}),paddingVertical:0}
    : {borderWidth:0};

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
    style={{minWidth:0,height:controlHeight}}>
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
    style={{minWidth:0,height:controlHeight}}>
    <Text class={`${typeClass.caption} font-medium text-foreground`}
      style={{...tabular,numberOfLines:1}}>
      {`v${selectedVersion()}`}
    </Text>
    <View class="shrink-0">
      <Glyph name="chevronDown" size={13} tone="muted"/>
    </View>
  </View>;

  function renderViewControls(summary:()=>CanvasSummary){
    if(isMobileStage()){
      return <AppSelect compact accessibilityLabel="画布视图模式"
        items={[{value:'preview',title:'预览'},{value:'source',title:'源码'},{value:'diff',title:'对比'}]}
        value={mode()}
        class={selectClass('shrink-0')}
        style={{paddingVertical:0,...selectSurfaceStyle()}}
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
        <AppTab label="预览" selected={mode()==='preview'} onPress={()=>{hapticSelection();mode.set('preview');}}/>
        <AppTab label="源码" selected={mode()==='source'} onPress={()=>{hapticSelection();mode.set('source');}}/>
        <AppTab label="对比" selected={mode()==='diff'} onPress={()=>{hapticSelection();mode.set('diff');}}/>
      </AppTabs>

      <If when={!isPhone() && mode()==='preview' && supportsViewportSwitch(summary().kind)}>
        <AppTabs variant="segmented" compact accessibilityLabel="沙箱预览视口">
          <AppTab label="桌面" selected={viewport()==='desktop'} onPress={()=>{hapticSelection();viewport.set('desktop');}}/>
          <AppTab label="手机" selected={viewport()==='mobile'} onPress={()=>{hapticSelection();viewport.set('mobile');}}/>
        </AppTabs>
      </If>
    </View>;
  }

  function renderMoreMenu(){
    return <AppMenu open={moreMenuOpen()} onOpenChange={e=>moreMenuOpen.set(e.open)}
      placement="bottom" align="end" minWidth={200}
      trigger={<IconButton size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} icon="more" label="更多画布操作"
        expanded={moreMenuOpen()} selected={includeArchived()}/>}>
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
              <AppMenuItem size="sm" icon={s().pinned?'check':'focus'}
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

        <AppMenuItem size="sm" icon={includeArchived()?'check':'files'}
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
                <AppSelect compact accessibilityLabel="选择画布产物"
                  items={canvasSelectItems()}
                  value={selectedSummary()?.id??''}
                  minWidth={160} maxWidth={320}
                  class={selectClass('flex-1')}
                  style={{minWidth:0,...selectSurfaceStyle()}}
                  onChange={handleCanvasChange}/>
              </If>

              <If when={versionSelectItems().length>0}>
                <AppSelect compact accessibilityLabel="选择画布版本"
                  items={versionSelectItems()}
                  value={String(selectedVersion())}
                  minWidth={104} maxWidth={240}
                  class={selectClass('shrink-0')}
                  style={{maxWidth:136,...selectSurfaceStyle()}}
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
              <AppSelect compact accessibilityLabel="选择画布产物"
                items={canvasSelectItems()}
                value={selectedSummary()?.id??''}
                minWidth={200} maxWidth={320}
                class={selectClass('flex-1')}
                style={{minWidth:0,paddingVertical:0,...selectSurfaceStyle()}}
                trigger={compactCanvasTrigger()}
                onChange={handleCanvasChange}/>
            </If>

            <If when={versionSelectItems().length>0}>
              <AppSelect compact accessibilityLabel="选择画布版本"
                items={versionSelectItems()}
                value={String(selectedVersion())}
                minWidth={140} maxWidth={260}
                class={selectClass('shrink-0')}
                style={{minWidth:0,paddingVertical:0,...selectSurfaceStyle()}}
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
            <AppSelect compact accessibilityLabel="选择画布产物"
              items={canvasSelectItems()}
              value={selectedSummary()?.id??''}
              minWidth={160} maxWidth={320}
              class={selectClass(isCompact()?'flex-1':'')}
              style={isCompact()
                ? {minWidth:0,paddingVertical:0,...selectSurfaceStyle()}
                : {minWidth:0,maxWidth:280,...selectSurfaceStyle()}}
              trigger={isCompact()?compactCanvasTrigger():undefined}
              onChange={handleCanvasChange}/>
          </If>

          <If when={versionSelectItems().length>0}>
            <AppSelect compact accessibilityLabel="选择画布版本"
              items={versionSelectItems()}
              value={String(selectedVersion())}
              minWidth={isCompact()?120:96} maxWidth={240}
              class={selectClass('shrink-0')}
              style={isMobileStage()
                ? {minWidth:touch,maxWidth:Math.round(80*textScale()),paddingVertical:0,...selectSurfaceStyle()}
                : isCompact()
                  ? {minWidth:0,paddingVertical:0,...selectSurfaceStyle()}
                  : {maxWidth:124,...selectSurfaceStyle()}}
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
          ? mobileMinimalCardSurface({tone:'danger',radius:16})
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
                  ? mobileMinimalCardSurface({tone:'danger',radius:16})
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
              <CodeCanvasView
                content={loaded().content}
                kind={loaded().kind}
                language={sourceLanguageFor(loaded())}
                label={'画布源码 '+loaded().title}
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

            <If when={mode()==='diff'}>
              <View class="flex-1" style={{minWidth:0,minHeight:0}}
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
                  <View class="flex-row flex-wrap items-center justify-between gap-2 px-3 py-0.5 border-b border-border/60 bg-card/70" style={{minHeight:mobileTouchSize()??32,minWidth:0}}>
                    <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                      <AppSelect compact accessibilityLabel="选择对比基准版本"
                        items={compareSelectItems()}
                        value={String(compareBaseVersion())}
                        minWidth={112} maxWidth={180}
                        class={selectClass('shrink-0')}
                        style={selectSurfaceStyle()}
                        onChange={e=>{
                          const ver=Number(e.value);
                          if(Number.isFinite(ver) && ver>=1){
                            hapticSelection();
                            compareBaseVersion.set(Math.trunc(ver));
                          }
                        }}/>
                      <Text class={`shrink-0 ${captionClass}`} style={tabular}>{`-> v${loaded().version}`}</Text>
                    </View>
                    <Text class={captionClass} style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{loaded().slug}</Text>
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
                    {base=><DiffView
                      class="flex-1"
                      oldValue={base().content}
                      newValue={loaded().content}
                      language={sourceLanguageFor(loaded())}
                      layout={diffLayout()}
                      inline="wordAlt"
                      lineHeight={r.mobile?24:22}
                      contentInset={{bottom:bottomPad()}}/>}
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
      cardStyle={{width:Math.min(440,Math.max(280,windowSize().width-space.gutter)),...dialogStyles.form}}>
      <If when={retainedExportRepoTarget.value()}>
        {target=><>
          <View class="flex-row items-center justify-between gap-2">
            <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>写入仓库文件</Text>
            <IconButton size="md" touch={r.mobile} icon="close" label="关闭写入仓库文件"
              disabled={exportRepoBusy()} onPress={closeExportRepoDialog}/>
          </View>
          <Text class={captionClass} style={dialogStyles.description}>
            {`将画布「${target().title}」(v${target().version}) 写入当前仓库目录，缺失的父目录将自动创建。`}
          </Text>
          <View class="gap-2">
            <Text class="text-foreground" style={dialogStyles.label}>仓库内相对路径</Text>
            <AppInput autoFocus autoCorrect={false} spellCheck={false} accessibilityLabel="仓库内相对路径"
              placeholder="例如 docs/design.md"
              submitBehavior="submit"
              disabled={exportRepoBusy()}
              onSubmit={()=>void submitExportToRepo()}
              value={exportRepoPath()}
              onChange={e=>{
                exportRepoPath.set(e.value);
                if(exportRepoError())exportRepoError.set('');
              }}/>
          </View>
          <If when={exportRepoError()}>
            {err=><Text accessibilityLiveRegion="polite" class="text-destructive" style={{...typeScale.label,fontWeight:400}}>{err()}</Text>}
          </If>
          <View style={dialogStyles.actions}>
            <Action variant="ghost" touch={r.mobile} label="取消" disabled={exportRepoBusy()} onPress={closeExportRepoDialog}/>
            <Action variant="primary" touch={r.mobile} label="写入文件"
              disabled={exportRepoBusy() || !exportRepoPath().trim()}
              busy={r.canvas.exporting()} busyLabel="正在写入"
              onPress={()=>void submitExportToRepo()}/>
          </View>
        </>}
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
