import {Animated,batch,cleanup,computed,createAnimatedValue,effect,linkedSignal,List,platform,reduceMotion,resource,safeArea,signal,Text,untracked,View,windowSize,type CompositeAnimation,type JSX} from 'nsh';
import {Button,DiffView,type DiffFile,type DiffHunk,type DiffLayout,type DiffLineRange,type DiffSide,type DiffStats,type DiffViewRef} from 'nsh/base';
import {
  APP_SHEET_DETENTS,Action,AppPopover,AppScroll,AppSelect,AppSheet,AppSheetHeader,AppSwitch,AppTab,AppTabs,CompactIconButton,EmptyState,Glyph,IconButton,SkeletonBlock,Spinner,StatusDot,TopProgressBar,
  captionClass,chatType,codeFont,color,createDelayedReveal,createRetainedValue,elevatedShadow,focusRingClass,hapticImpact,layoutSpace,mobileGlassIslandSurface,mobileMinimalCardSurface,mobileTouchSize,motion,
  ResizablePanel,SplitGroup,pressScale,pressTransition,radius,space,spring,supportsDesktopBackdropBlur,tabular,textScale,typeClass,typeScale
} from '../../shared/ui';
import {formatAccessError} from '../../shared/request';
import {
  createDiffViewIndex,extractFileDiff,lineSpan,parsePatchStats,selectedLineCodeReference
} from '../store/diffReference';
import {getTaskSpec,type DiffFileStat,type RepoInspectorItem,type RepoStore} from '../store/repoStore';
import {InspectorEmptyCard,diffableTasksFor,diffTaskId,splitPathParts,taskActivity,taskDiffUnavailableReason,taskTone} from './inspectorShared';

function DiffStatColumns(p:{added:number;removed:number;binary?:boolean;compact?:boolean}){
  const colMinWidth=()=>Math.round((p.compact?28:32)*textScale());
  return <If when={!!p.binary && p.added===0 && p.removed===0} else={
    <View class="shrink-0 flex-row items-center gap-2">
      <Text class={`${typeClass.caption} text-success font-medium`}
        style={{...tabular,minWidth:colMinWidth(),textAlign:'right'}}>
        {p.added>0?'+'+p.added:''}
      </Text>
      <Text class={`${typeClass.caption} text-destructive font-medium`}
        style={{...tabular,minWidth:colMinWidth(),textAlign:'right'}}>
        {p.removed>0?'-'+p.removed:''}
      </Text>
    </View>
  }>
    <Text class={captionClass} style={{minWidth:colMinWidth()*2+space.sm,textAlign:'right'}}>二进制</Text>
  </If>;
}

type DiffFileEntry={file:DiffFileStat;name:string;dir:string};
type DiffFileListRow=
  | {kind:'all';key:string}
  | {kind:'file';key:string;entry:DiffFileEntry};

function DiffFileList(p:{
  files:()=>DiffFileStat[];
  selectedFile:()=>string;
  openingFile:()=>string;
  touch:boolean;
  fill?:boolean;
  maxHeight?:()=>number;
  onSelectAll:()=>void;
  onSelectFile:(path:string)=>void;
}){
  const itemMinHeight=()=>p.touch?(mobileTouchSize()??44):undefined;
  const itemClass=()=>p.touch
    ? (`flex-row items-center gap-3 ${layoutSpace.rowPad} rounded-xl hover:bg-muted active:bg-accent selected:bg-accent `+focusRingClass)
    : ('flex-row items-center gap-2 px-2 py-1 rounded-md hover:bg-muted active:bg-accent selected:bg-accent '+focusRingClass);
  const entries=computed(():DiffFileEntry[]=>p.files().map(file=>{
    const {name,dir}=splitPathParts(file.path);
    return {file,name,dir};
  }));

  function renderAllButton(){
    return <Button accessibilityLabel="查看全部改动文件" selected={!p.selectedFile()} onPress={p.onSelectAll}
      class={itemClass()} activeStyle={pressScale()}
      style={{minWidth:0,minHeight:itemMinHeight(),...pressTransition()}}>
      <Text class="flex-1 text-foreground"
        style={{...(p.touch?typeScale.label:typeScale.caption),fontWeight:!p.selectedFile()?600:500,minWidth:0}}>
        全部文件
      </Text>
      <View class="shrink-0 flex-row items-center gap-2">
        <Text class={captionClass} style={tabular}>{String(p.files().length)}</Text>
        <View class="shrink-0 items-center" style={{width:14}}>
          <If when={!p.selectedFile()}>
            <Glyph name="check" size={13} tone="default"/>
          </If>
        </View>
      </View>
    </Button>;
  }

  function renderFileButton(entry:()=>DiffFileEntry){
    const active=computed(()=>p.selectedFile()===entry().file.path);
    const opening=computed(()=>p.openingFile()===entry().file.path);
    return <Button accessibilityLabel={'查看文件 '+entry().file.path} selected={active()}
      busy={opening()} disabled={opening()} onPress={()=>p.onSelectFile(entry().file.path)}
      class={itemClass()} activeStyle={pressScale()}
      style={{minWidth:0,minHeight:itemMinHeight(),...pressTransition()}}>
      <View class="flex-1 gap-1" style={{minWidth:0}}>
        <Text class="text-foreground"
          style={{...codeFont,...(p.touch?typeScale.label:typeScale.caption),fontWeight:active()?600:400,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
          {entry().name}
        </Text>
        <View class="flex-row items-center gap-2">
          <Text class={`flex-1 ${captionClass}`} style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis-middle'}}>
            {entry().dir}
          </Text>
          <DiffStatColumns added={entry().file.added} removed={entry().file.removed} binary={entry().file.binary} compact={p.touch}/>
        </View>
      </View>
      <View class="shrink-0 items-center" style={{width:14}}>
        <If when={opening()} else={<If when={active()}><Glyph name="check" size={13} tone="default"/></If>}>
          <Spinner size={13}/>
        </If>
      </View>
    </Button>;
  }

  const rows=computed(():DiffFileListRow[]=>[
    {kind:'all',key:'__all__'},
    ...entries().map(entry=>({kind:'file' as const,key:'file:'+entry.file.path,entry}))
  ]);
  const rowEstimate=computed(()=>Math.round(Math.max(itemMinHeight()??44,54*textScale()))+space.xs);
  const renderRow=(row:()=>DiffFileListRow)=>{
    const fileEntry=()=>row().kind==='file'?(row() as Extract<DiffFileListRow,{kind:'file'}>).entry:undefined;
    return <View class="pb-1">
      <If when={fileEntry()} else={renderAllButton()}>
        {entry=>renderFileButton(entry)}
      </If>
    </View>;
  };
  if(p.fill){
    return <List
      each={rows()}
      keyExtractor={row=>row.key}
      estimatedItemSize={rowEstimate()}
      scrollbar={platform.desktop}
      class="flex-1"
      style={{minHeight:0}}
      contentStyle={{paddingTop:space.sm,paddingHorizontal:space.sm,paddingBottom:space.xs}}>
      {row=>renderRow(row)}
    </List>;
  }
  const rowCount=computed(()=>rows().length);
  const contentHeight=linkedSignal(()=>{
    void rowCount();
    return 0;
  });
  const listHeight=computed(()=>{
    const limit=p.maxHeight?p.maxHeight():Math.max(120,Math.round(windowSize().height*0.58));
    const estimated=rowEstimate()*rowCount()+space.sm+space.xs;
    const measured=contentHeight();
    return Math.min(measured>0?measured:estimated,limit);
  });
  return <List
    each={rows()}
    keyExtractor={row=>row.key}
    estimatedItemSize={rowEstimate()}
    scrollbar={platform.desktop}
    style={{height:listHeight(),flexShrink:1,minHeight:0}}
    contentStyle={{paddingTop:space.sm,paddingHorizontal:space.sm,paddingBottom:space.xs}}
    onContentSizeChange={e=>{
      const h=e.size.height;
      if(h>0 && Math.abs(h-untracked(contentHeight))>0.5)contentHeight.set(h);
    }}>
    {row=>renderRow(row)}
  </List>;
}

export const DIFF_SELECTION_BAR_INSET=68;

export function diffContentBottomInset(mobileGlass:boolean,bottomInset:number,hasSelection:boolean):number{
  return (mobileGlass?Math.max(0,bottomInset):0)+(hasSelection?DIFF_SELECTION_BAR_INSET:0);
}

export function diffSelectLineOnPress(mobileRepo:boolean,isDesktop=platform.desktop):boolean{
  return mobileRepo || !isDesktop;
}

function validSourceLine(line:number|undefined):number|undefined{
  return typeof line==='number' && Number.isFinite(line) && line>=1?Math.trunc(line):undefined;
}

function revealDiffTarget(
  current:DiffViewRef,
  path:string,
  line:number|undefined,
  side:DiffSide|undefined,
  scrollFallback:boolean
){
  const targetLine=validSourceLine(line);
  if(targetLine===undefined){
    current.scrollToFile(path);
    return;
  }
  if(scrollFallback)current.scrollToFile(path);
  current.revealLine(side??'new',Math.max(0,targetLine-1),{path,vertical:'center',animated:!reduceMotion()});
}

/** Candidate/worktree diff viewer supporting per-file filtering, line-range selection, and code quote insertion. */
export function RepoInspectorDiff(p:{repo:RepoStore;compact:boolean;expanded?:boolean;mobileGlass?:boolean;topInset?:()=>number;bottomInset?:()=>number}){
  const r=p.repo;
  const ignoreWhitespace=signal(false);
  const wideLayout=signal<DiffLayout>('unified');
  const refreshTick=signal(0);
  let latestView:DiffViewRef|undefined;
  const view=signal<DiffViewRef|undefined>(undefined);
  let fileCache=new Map<string,string>();
  let pathPartsCache=new Map<string,{name:string;dir:string}>();
  function cachedPathParts(path:string){
    let parts=pathPartsCache.get(path);
    if(!parts){
      parts=splitPathParts(path);
      pathPartsCache.set(path,parts);
    }
    return parts;
  }
  let fileRequestSeq=0;
  let handledTarget:RepoInspectorItem|null=null;
  let fetchedTarget:RepoInspectorItem|null=null;
  let disposed=false;

  const diffableTasks=computed(()=>diffableTasksFor(r));
  const effectiveTaskId=computed(()=>diffTaskId(r,diffableTasks));
  const activeTask=computed(()=>{
    const tid=effectiveTaskId();
    return tid?r.sessionTasksById().get(tid):undefined;
  });
  const unavailableReason=computed(()=>{
    const item=r.activeInspector();
    if(item?.kind!=='diff' || item.task===undefined || activeTask())return '';
    return taskDiffUnavailableReason(r.sessionTasksById().get(item.task)) || '此任务的改动已不可用。';
  });
  const isRunning=computed(()=>activeTask()?.state==='running');
  const showSourceSwitcher=computed(()=>!unavailableReason() && diffableTasks().length>(r.selectedRequirement()?.candidate?0:1));
  const sourceItems=computed(()=>{
    const items:{value:string;title:string}[]=[];
    if(r.selectedRequirement()?.candidate)items.push({value:'__candidate__',title:'候选改动'});
    diffableTasks().forEach((t,idx)=>{
      const title=getTaskSpec(t).title || ('任务 '+(idx+1));
      items.push({value:t.id,title:(idx+1)+'. '+title});
    });
    return items;
  });
  const activeSourceValue=computed(()=>effectiveTaskId()??'__candidate__');
  const activeSourceLabel=computed(()=>sourceItems().find(i=>i.value===activeSourceValue())?.title??'候选改动');

  const sourceKey=computed(()=>{
    const item=r.activeInspector(),req=r.selectedRequirement();
    if(item?.kind!=='diff' || !req || unavailableReason())return false as const;
    const task=activeTask();
    if(!task && !req.candidate)return false as const;
    return JSON.stringify([r.activeRepo(),req.id,task?.id,task?.current_attempt,task?.artifact,task?.dir,task?null:req.candidate]);
  });
  const patchKey=computed(()=>{
    const source=sourceKey();
    if(!source)return false as const;
    const task=activeTask(),tid=task?.id;
    const liveChanges=tid && task?.state==='running'
      ? (task.view!==undefined
        ? task.view.liveChangeSeq
        : (r.snapshot()?.timeline??[]).filter(e=>e.task===tid && (e.event.kind==='files' || (e.event.kind==='command' && e.event.exit!=null))).length)
      : 0;
    return JSON.stringify([source,r.disconnected(),task?.stage,liveChanges,refreshTick()]);
  });
  const request=resource(patchKey,async key=>{
    const source=sourceKey();
    if(!source || key!==patchKey())return;
    return {source,data:await r.diff(effectiveTaskId())};
  });
  // A resource retains the previous value during refresh and after errors.
  const patch=computed(()=>{
    const result=request();
    return result && result.source===sourceKey() && !request.error()?result.data:undefined;
  });

  const rawDiff=computed(()=>patch()?.diff||'');
  const hasServerIndex=computed(()=>Array.isArray(patch()?.files));
  const file=linkedSignal(()=>{void patch();return '';});
  const filePatch=linkedSignal<string|null>(()=>{void patch();return null;});
  const fileError=linkedSignal(()=>{void patch();return '';});
  const selection=linkedSignal<DiffLineRange|null>(()=>{void patch();return null;});
  const fullFiles=linkedSignal<DiffFile[]|null>(()=>{void patch();return null;});
  const viewStats=linkedSignal<DiffStats|null>(()=>{void patch();return null;});
  const openingFile=linkedSignal(()=>{void patch();return '';});
  const fileStats=computed<DiffFileStat[]>(()=>{
    const res=patch();
    if(!res)return [];
    if(res.files)return res.files;
    const list=fullFiles();
    if(!list)return [];
    if(!list.length)return parsePatchStats(res.diff);
    return list.map(f=>({path:f.path,added:f.added,removed:f.deleted,binary:f.binary}));
  });
  const renames=computed(()=>{
    const paths=new Set(fileStats().map(f=>f.path));
    const renamed=new Map<string,string>();
    for(const f of fullFiles()??[]){
      if(f.status==='renamed' && f.oldPath && !paths.has(f.oldPath))renamed.set(f.oldPath,f.path);
    }
    return renamed;
  });
  const currentPath=(path:string)=>renames().get(path)??path;
  const totals=computed(()=>{
    const res=patch();
    const stats=!res?.files && !res?.truncated && fullFiles()?.length?viewStats():null;
    let added=res?.totalAdded??stats?.added,removed=res?.totalRemoved??stats?.deleted;
    if(added==null || removed==null){
      let plus=0,minus=0;
      for(const f of fileStats()){plus+=f.added;minus+=f.removed;}
      added??=plus;
      removed??=minus;
    }
    return {added,removed};
  });
  const totalAdded=()=>totals().added;
  const totalRemoved=()=>totals().removed;
  const truncated=computed(()=>!!patch()?.truncated);
  const visible=computed(()=>file()?(filePatch()??''):rawDiff());
  const hasDiffContent=computed(()=>!!visible() || fileStats().length>0 || !!file());
  const focusedFileStat=computed(()=>file()?fileStats().find(f=>f.path===file()):undefined);
  const activeAdded=computed(()=>focusedFileStat()?.added??totalAdded());
  const activeRemoved=computed(()=>focusedFileStat()?.removed??totalRemoved());
  const scope=computed(()=>{
    const current=view(),text=visible(),path=file();
    if(!current || !text)return null;
    ignoreWhitespace();
    return createDiffViewIndex(current,text,path);
  });

  const fileListWidth=signal(248);
  const codeWidth=signal(0);
  const showFiles=()=>!!p.expanded && fileStats().length>0;
  const canSplitLayout=computed(()=>!!p.expanded && !p.compact && !r.mobile && platform.desktop && codeWidth()>=840*textScale());
  const diffLayout=computed<DiffLayout>(()=>canSplitLayout()?wideLayout():'unified');
  function sourceForRange(read:()=>DiffLineRange|null){
    const request=computed(()=>{
      const doc=scope(),range=read();
      return doc && range?{doc,range:{side:range.side,start:range.start,end:range.end}}:null;
    });
    const result=resource(request,async(q,{signal})=>{
      if(!q)return null;
      const {doc,range}=q;
      const list=await doc.files();
      if(signal.aborted || doc!==scope())return null;
      const source=await doc.source(range,list);
      return {q,source,list};
    });
    return computed(()=>{
      const value=result();
      return value && value.q===request()?value:null;
    });
  }

  const selectedSource=sourceForRange(selection);
  const selectionInfo=computed(()=>{
    const value=selectedSource();
    if(!value)return null;
    const {q:{doc,range},list,source}=value;
    const count=range.end-range.start+1;
    const contiguous=source && source.endLine-source.startLine+1===count;
    const ref=contiguous?null:doc.index(list).lineCodeReference(range);
    const path=source?.path??ref?.path;
    const fullLabel=ref?.label??(source?lineSpan(source.path,source.startLine,source.endLine):'');
    const suffix=path?' · '+splitPathParts(path).name+fullLabel.slice(path.length):'';
    return {summary:'已选 '+count+' 行'+suffix,fullLabel,source,ref,contiguous,side:range.side};
  });

  const referencing=signal<number|null>(null);

  function ReferenceDrag(props:{hunk?:DiffHunk;children:JSX.Element}){
    if(r.mobile || p.compact)return props.children;
    const id=signal<string>();
    effect(()=>{
      const hunk=props.hunk;
      const range=hunk?null:selection();
      const key=r.draftKey(),patchText=visible();
      let active=true;
      const nextId=(!patchText || (!hunk && !range) || referencing()!==null || r.readOnly())
        ? undefined
        : r.registerCodeRefDrag(()=>{
            if(key===r.draftKey() && patchText===visible() && (hunk || range===selection()))void reference(hunk);
          });
      queueMicrotask(()=>{if(active && !disposed)id.set(nextId);});
      return ()=>{active=false;};
    });
    return <View dragValue={id()} class="data-dragging:opacity-50"
      dragPreview={<View class="rounded-md bg-popover border border-border px-2 py-1">
        <Text class={`${typeClass.label} text-popover-foreground`}>{props.hunk?'引用此修改块':'引用所选行'}</Text>
      </View>}>
      {props.children}
    </View>;
  }

  function closeFilePicker(){
    r.setDiffFilePickerOpen(false);
  }

  async function reference(hunk?:DiffHunk){
    const doc=scope();
    if(disposed || !doc || referencing()!==null)return;
    referencing.set(hunk?.index??-1);
    const range=selection(),key=r.draftKey();
    try{
      const list=await doc.files();
      if(disposed || doc!==scope() || key!==r.draftKey() || (!hunk && range!==selection()))return;
      const info=selectionInfo();
      let ref=hunk?doc.index(list).hunkCodeReference(hunk):info?.ref;
      if(!hunk && range && info?.contiguous && info.source){
        const text=await doc.current.selectedText().catch(()=>null);
        if(disposed || doc!==scope() || key!==r.draftKey() || range!==selection())return;
        ref=text===null?doc.index(list).lineCodeReference(range):selectedLineCodeReference(info.source,range.side,text);
      }
      if(!ref)return;
      const res=r.addCodeRef(ref);
      if(res.status==='limit_reached')return;
      hapticImpact('light');
      view()?.setSelectedLines(null);
      selection.set(null);
      if(p.compact){
        r.closeInspector();
      }
    }catch(e){if(!disposed)r.setStatus(formatAccessError(e));}
    finally{if(!disposed)referencing.set(null);}
  }

  function showAllFiles(){
    fileRequestSeq++;
    batch(()=>{
      openingFile.set('');
      fileError.set('');
      selection.set(null);
      filePatch.set(null);
      file.set('');
      closeFilePicker();
    });
  }

  let lastPatch=untracked(patch);

  effect(()=>{
    const doc=scope();
    return ()=>doc?.dispose();
  });

  effect(()=>{
    if((p.expanded || fileStats().length===0) && r.diffFilePickerOpen()){
      let active=true;
      queueMicrotask(()=>{
        if(active && !disposed && (untracked(()=>p.expanded) || untracked(fileStats).length===0) && untracked(r.diffFilePickerOpen)){
          closeFilePicker();
        }
      });
      return ()=>{active=false;};
    }
  });

  cleanup(()=>{
    disposed=true;
    if(untracked(r.diffFilePickerOpen))queueMicrotask(()=>r.setDiffFilePickerOpen(false));
  });

  effect(()=>{
    const res=patch();
    if(res!==lastPatch){
      lastPatch=res;
      fileCache=new Map();
      pathPartsCache=new Map();
      handledTarget=null;
      fetchedTarget=null;
      fileRequestSeq++;
      if(untracked(r.diffFilePickerOpen)){
        queueMicrotask(()=>{
          if(!disposed && untracked(patch)===res && untracked(r.diffFilePickerOpen))closeFilePicker();
        });
      }
    }
    const item=r.activeInspector();
    const target=item?.kind==='diff'?item.file:undefined;
    const targetLine=item?.kind==='diff'?validSourceLine(item.line):undefined;
    const targetSide=item?.kind==='diff'?item.side:undefined;
    const activeFile=file();
    const doc=scope();
    if(!res || request.loading())return;
    let stale=false;
    if(!doc){
      if(!item || !target || handledTarget===item || fetchedTarget===item)return;
      const path=currentPath(target);
      if(activeFile){
        if(activeFile===path){
          if(filePatch()!==null)handledTarget=item;
          return;
        }
        if(fileStats().some(f=>f.path===path)){
          queueMicrotask(()=>{
            if(stale || disposed || untracked(patch)!==res || fetchedTarget===item)return;
            fetchedTarget=item;
            void selectFile(path);
          });
        }else{
          handledTarget=item;
        }
        return ()=>{stale=true;};
      }
      if(!res.diff && res.truncated && res.files?.some(f=>f.path===path)){
        queueMicrotask(()=>{
          if(stale || disposed || untracked(patch)!==res || untracked(file) || fetchedTarget===item)return;
          fetchedTarget=item;
          void selectFile(path);
        });
      }
      return ()=>{stale=true;};
    }
    queueMicrotask(async()=>{
      if(stale)return;
      const list=await doc.files();
      if(stale || disposed || doc!==scope())return;
      if(!activeFile)fullFiles.set(list);
      if(!item || !target || handledTarget===item)return;
      const path=currentPath(target);
      if(activeFile){
        if(activeFile===path){
          const resolved=list.find(f=>f.path===path)?.path ?? list[0]?.path ?? path;
          handledTarget=item;
          revealDiffTarget(doc.current,resolved,targetLine,targetSide,false);
        }else if(fetchedTarget!==item && fileStats().some(f=>f.path===path)){
          fetchedTarget=item;
          void selectFile(path);
        }else if(fetchedTarget!==item){
          handledTarget=item;
        }
        return;
      }
      const inList=list.some(f=>f.path===path);
      const isTruncatedTail=res.truncated && targetLine!==undefined && list.length>0 && list.at(-1)?.path===path && fileStats().some(f=>f.path===path);
      if(inList && (!isTruncatedTail || fetchedTarget===item)){
        handledTarget=item;
        revealDiffTarget(doc.current,path,targetLine,targetSide,true);
      }else if(res.truncated && fetchedTarget!==item && fileStats().some(f=>f.path===path)){
        fetchedTarget=item;
        void selectFile(path);
      }else if(!inList){
        handledTarget=item;
      }
    });
    return ()=>{stale=true;};
  });

  async function selectFile(path:string){
    if(disposed || !patch())return;
    closeFilePicker();
    if(!path){showAllFiles();return;}
    path=currentPath(path);
    if(file()===path && filePatch()!==null){selection.set(null);return;}
    const seq=++fileRequestSeq;
    const show=(text:string)=>{
      fileCache.set(path,text);
      batch(()=>{
        openingFile.set('');
        fileError.set('');
        selection.set(null);
        filePatch.set(text);
        file.set(path);
      });
    };
    const cached=fileCache.get(path);
    if(cached!==undefined)return show(cached);
    const local=()=>file()?extractFileDiff(rawDiff(),path):scope()?.fileDiff(path)??'';
    const renamed=fullFiles()?.some(f=>f.path===path && f.status==='renamed');
    if(!hasServerIndex() || (renamed && !truncated())){
      const section=local();
      if(section || !hasServerIndex())return show(section);
    }
    const currentKey=patchKey();
    const currentPatch=patch();
    const taskId=effectiveTaskId();
    batch(()=>{
      openingFile.set(path);
      fileError.set('');
    });
    try{
      const res=await r.diff(taskId,{file:path});
      if(disposed || seq!==fileRequestSeq || patchKey()!==currentKey || patch()!==currentPatch)return;
      show(res.diff||'');
    }catch(e){
      if(disposed || seq!==fileRequestSeq || patchKey()!==currentKey || patch()!==currentPatch)return;
      const fallback=local();
      if(fallback)return show(fallback);
      const msg=formatAccessError(e);
      batch(()=>{
        fileError.set(msg);
        r.setStatus(msg);
      });
    }finally{
      if(!disposed && seq===fileRequestSeq)openingFile.set('');
    }
  }

  const hasSelection=computed(()=>!!selection());
  const diffBottomInset=computed(()=>diffContentBottomInset(!!p.mobileGlass,p.bottomInset?.()??0,hasSelection()));
  const barOpacity=createAnimatedValue(1);
  const barLift=createAnimatedValue(0);
  const barScale=createAnimatedValue(1);
  let barAnimDirty=false;
  effect(()=>{
    if(!hasSelection())return;
    if(reduceMotion()){
      if(barAnimDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || disposed)return;
          barAnimDirty=false;
          barOpacity.set(1);barLift.set(0);barScale.set(1);
        });
        return ()=>{active=false;};
      }
      return;
    }
    let active=true;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      barAnimDirty=true;
      barOpacity.set(0);barLift.set(10);barScale.set(0.95);
      anim=Animated.parallel([
        Animated.timing(barOpacity,{toValue:1,duration:motion.fast,easing:'easeOut'}),
        Animated.spring(barLift,{toValue:0,...spring.snappy}),
        Animated.spring(barScale,{toValue:1,...spring.snappy})
      ]);
      void anim.start();
    });
    return ()=>{active=false;anim?.stop();};
  });

  const touch=mobileTouchSize();
  const controlHeight=touch?34:28;
  const controlHitSlop=touch
    ? {top:Math.max(4,Math.ceil((touch-controlHeight)/2)),bottom:Math.max(4,Math.ceil((touch-controlHeight)/2)),left:0,right:0}
    : undefined;

  const pickerOpen=computed(()=>r.diffFilePickerOpen() && fileStats().length>0);
  const retainedPicker=createRetainedValue(()=>!p.expanded && p.compact && pickerOpen()
    ? {source:sourceKey(),files:fileStats(),added:totalAdded(),removed:totalRemoved()}
    : null);
  const pickerData=computed(()=>{
    const data=retainedPicker.value();
    return data?.source===sourceKey()?data:null;
  });
  const pickerFiles=computed(()=>pickerData()?.files??[]);
  const pickerAdded=()=>pickerData()?.added??0;
  const pickerRemoved=()=>pickerData()?.removed??0;
  const selectedFileParts=computed(()=>file()?cachedPathParts(file()):null);
  const fileTriggerLabel=()=>selectedFileParts()
    ? selectedFileParts()!.name
    : fileStats().length+' 个文件';
  const fileTriggerA11y=()=>selectedFileParts()
    ? `切换改动文件，当前 ${selectedFileParts()!.name}`
    : `切换改动文件，共 ${fileStats().length} 个文件`;

  const sourceTrigger=()=><View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1,height:p.expanded?undefined:controlHeight}}>
    <View class="shrink-0">
      <StatusDot tone={activeTask()?taskTone(activeTask()!.state):'success'} activity={taskActivity(activeTask())} intensity="strong"/>
    </View>
    <Text class={`${typeClass.caption} font-medium text-foreground`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
      {activeSourceLabel()}
    </Text>
    <View class="shrink-0"><Glyph name="chevronDown" size={13} tone="muted"/></View>
  </View>;

  const onSourceChange=(e:{value?:unknown})=>{
    const val=String(e.value??'');
    if(disposed || unavailableReason() || val===activeSourceValue() || !sourceItems().some(item=>item.value===val))return;
    r.openInspector(val==='__candidate__' ? {kind:'diff'} : {kind:'diff',task:val},{replace:true});
  };

  const onWhitespaceChange=(e:{checked:boolean})=>{
    view()?.setSelectedLines(null);
    batch(()=>{
      selection.set(null);
      viewStats.set(null);
      ignoreWhitespace.set(e.checked);
    });
  };

  const fileTriggerContent=()=><>
    <View class="shrink-0"><Glyph name="file" size={12} tone="muted"/></View>
    <Text class={`${typeClass.caption} font-medium text-foreground`}
      style={{...(file()?codeFont:tabular),minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
      {fileTriggerLabel()}
    </Text>
    <If when={activeAdded()>0 || activeRemoved()>0}>
      <View class="shrink-0 flex-row items-center gap-1">
        <If when={activeAdded()>0}>
          <Text class={`${typeClass.caption} text-success font-medium`} style={tabular}>{'+'+activeAdded()}</Text>
        </If>
        <If when={activeRemoved()>0}>
          <Text class={`${typeClass.caption} text-destructive font-medium`} style={tabular}>{'-'+activeRemoved()}</Text>
        </If>
      </View>
    </If>
    <View class="shrink-0">
      <Glyph name={r.diffFilePickerOpen()?'chevronUp':'chevronDown'} size={11} tone="muted"/>
    </View>
  </>;

  const hasScopeRow=computed(()=>showSourceSwitcher() || fileStats().length>0 || !!file());
  const mobileSurface=()=>!!p.mobileGlass || !platform.desktop;
  const showInitialSkeleton=createDelayedReveal(()=>request.loading() && !hasDiffContent() && !request.error());
  const showRefreshBar=createDelayedReveal(()=>(request.loading() && hasDiffContent() && !isRunning()) || (!!openingFile() && !p.expanded));

  return <View class={'flex-1 relative px-3 gap-2'+(p.mobileGlass?'':' pt-2 pb-3')}
    style={{
      minHeight:0,
      ...(p.mobileGlass?{paddingTop:(p.topInset?.()??0)+space.sm}:{})
    }}>
    <TopProgressBar active={!!sourceKey() && showRefreshBar()}
      top={p.mobileGlass?(p.topInset?.()??0):0}
      zIndex={p.mobileGlass?22:20}
      accessibilityLabel={openingFile()?'正在读取 '+openingFile():'正在读取改动'}/>

    <If when={showSourceSwitcher() || hasDiffContent() || isRunning()}>
      <If when={!!p.expanded} else={
        <View class="gap-2" style={{minWidth:0}}>
          <If when={hasScopeRow()}>
            <View class="flex-row items-center gap-2" style={{minWidth:0}}>
              <If when={showSourceSwitcher()}>
                <AppSelect compact accessibilityLabel="切换改动来源" items={sourceItems()} value={activeSourceValue()} minWidth={248} maxWidth={340}
                  class={'overflow-hidden hover:bg-muted'+(p.mobileGlass?'':' border-transparent bg-secondary/75')}
                  style={{
                    minWidth:0,flexShrink:1,paddingVertical:0,
                    maxWidth:fileStats().length>0 || !!file() ? (file()?'38%':'48%') : '100%',
                    ...(p.mobileGlass
                      ? mobileMinimalCardSurface({tone:'muted',radius:14})
                      : {borderWidth:0})
                  }}
                  onChange={onSourceChange}
                  trigger={sourceTrigger()}/>
              </If>
              <If when={fileStats().length>0 || !!file()}>
                <If when={p.compact} else={
                  <AppPopover
                    open={r.diffFilePickerOpen() && fileStats().length>0}
                    onOpenChange={e=>r.setDiffFilePickerOpen(e.open && fileStats().length>0)}
                    placement="bottom" align="start" offset={space.sm} margin={space.md} padding={0}
                    width={Math.min(340,Math.max(240,windowSize().width-safeArea().left-safeArea().right-space.xxl))}
                    style={{minWidth:0,flexShrink:1}}
                    trigger={
                      <Button testID="diff-file-picker-trigger"
                        accessibilityLabel={fileTriggerA11y()}
                        accessibilityHint="打开文件列表"
                        selected={r.diffFilePickerOpen()}
                        expanded={r.diffFilePickerOpen()}
                        hasPopup
                        hitSlop={controlHitSlop}
                        class={'flex-row items-center gap-2 hover:bg-muted active:bg-accent selected:bg-accent overflow-hidden '
                          +(p.mobileGlass?'px-3 ':'px-2 rounded-lg bg-secondary/75 ')+focusRingClass}
                        activeStyle={pressScale()}
                        style={{
                          minWidth:0,flexShrink:1,height:controlHeight,minHeight:controlHeight,
                          ...(p.mobileGlass?mobileMinimalCardSurface({tone:'muted',radius:14}):{}),
                          ...pressTransition()
                        }}>
                        {fileTriggerContent()}
                      </Button>
                    }>
                    <View testID="diff-file-picker" class="flex-col">
                      <View class={`flex-row items-center justify-between gap-2 ${layoutSpace.rowPad} bg-sidebar/45`}>
                        <Text class="text-foreground" style={{...chatType.role,...tabular}}>{fileStats().length+' 个改动文件'}</Text>
                        <View class="shrink-0 flex-row items-center gap-2">
                          <If when={totalAdded()>0}>
                            <Text class={`${typeClass.caption} text-success font-medium`} style={tabular}>{'+'+totalAdded()}</Text>
                          </If>
                          <If when={totalRemoved()>0}>
                            <Text class={`${typeClass.caption} text-destructive font-medium`} style={tabular}>{'-'+totalRemoved()}</Text>
                          </If>
                        </View>
                      </View>
                      <DiffFileList files={fileStats} selectedFile={file} openingFile={openingFile} touch={false}
                        maxHeight={()=>Math.min(380,Math.round(windowSize().height*0.56))}
                        onSelectAll={showAllFiles} onSelectFile={path=>void selectFile(path)}/>
                    </View>
                  </AppPopover>
                }>
                  <Button testID="diff-file-picker-trigger"
                    accessibilityLabel={fileTriggerA11y()}
                    accessibilityHint="打开文件列表"
                    selected={r.diffFilePickerOpen()}
                    expanded={r.diffFilePickerOpen()}
                    hasPopup
                    hitSlop={controlHitSlop}
                    onPress={()=>r.setDiffFilePickerOpen(!r.diffFilePickerOpen())}
                    class={'flex-row items-center gap-2 hover:bg-muted active:bg-accent selected:bg-accent overflow-hidden '
                      +(p.mobileGlass?'px-3 ':'px-2 rounded-lg bg-secondary/75 ')+focusRingClass}
                    activeStyle={pressScale()}
                    style={{
                      minWidth:0,flexShrink:1,height:controlHeight,minHeight:controlHeight,
                      ...(p.mobileGlass?mobileMinimalCardSurface({tone:'muted',radius:14}):{}),
                      ...pressTransition()
                    }}>
                    {fileTriggerContent()}
                  </Button>
                </If>
              </If>
              <If when={!!file()}>
                <View class="shrink-0">
                  <IconButton size="sm" compact={!r.mobile} touch={r.mobile} icon="files" label="全部文件" onPress={showAllFiles}/>
                </View>
              </If>
            </View>
          </If>
          <If when={!!visible() || (isRunning() && hasDiffContent())}>
            <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
              <If when={!!visible()} else={<View/>}>
                <View class="shrink-0">
                  <AppSwitch compact accessibilityLabel="忽略空白差异" checked={ignoreWhitespace()} disabled={referencing()!==null}
                    onChange={onWhitespaceChange}>
                    <Text class={captionClass}>忽略空白差异</Text>
                  </AppSwitch>
                </View>
              </If>
              <View class="shrink-0 flex-row items-center gap-1">
                <If when={isRunning() && hasDiffContent()}>
                  <IconButton size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} icon="refresh" label="刷新改动"
                    busy={request.loading()} onPress={()=>refreshTick.set(refreshTick()+1)}/>
                </If>
                <If when={!!visible()}>
                  <View class="shrink-0 flex-row items-center gap-1">
                    <CompactIconButton wide={!r.mobile && !p.compact} icon="chevronUp" label="上一处改动" onPress={()=>void view()?.previousHunk()}/>
                    <CompactIconButton wide={!r.mobile && !p.compact} icon="chevronDown" label="下一处改动" onPress={()=>void view()?.nextHunk()}/>
                  </View>
                </If>
              </View>
            </View>
          </If>
        </View>
      }>
        <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
          <View class="flex-row items-center gap-2" style={{minWidth:0,flexGrow:1,flexShrink:1,flexBasis:240}}>
            <If when={showSourceSwitcher()}>
              <AppSelect compact accessibilityLabel="切换改动来源" items={sourceItems()} value={activeSourceValue()} minWidth={248} maxWidth={340}
                class="overflow-hidden border-transparent bg-secondary/75 hover:bg-muted"
                style={{minWidth:0,flexShrink:1,maxWidth:240}}
                onChange={onSourceChange}
                trigger={sourceTrigger()}/>
            </If>
            <If when={!!file()} else={
              <If when={fileStats().length>0}>
                <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
                  <Text class={`shrink-0 ${captionClass}`} style={tabular}>{fileStats().length+' 个文件'}</Text>
                  <If when={totalAdded()>0}><Text class={`shrink-0 ${typeClass.caption} text-success font-medium`} style={tabular}>{'+'+totalAdded()}</Text></If>
                  <If when={totalRemoved()>0}><Text class={`shrink-0 ${typeClass.caption} text-destructive font-medium`} style={tabular}>{'-'+totalRemoved()}</Text></If>
                </View>
              </If>
            }>
              <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
                <Text class={`${typeClass.caption} font-medium text-foreground`} style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {selectedFileParts()?.name??''}
                </Text>
                <View class="shrink-0">
                  <IconButton size="sm" compact icon="files" label="全部文件" onPress={showAllFiles}/>
                </View>
                <If when={activeAdded()>0}><Text class={`shrink-0 ${typeClass.caption} text-success font-medium`} style={tabular}>{'+'+activeAdded()}</Text></If>
                <If when={activeRemoved()>0}><Text class={`shrink-0 ${typeClass.caption} text-destructive font-medium`} style={tabular}>{'-'+activeRemoved()}</Text></If>
              </View>
            </If>
          </View>
          <If when={!!visible() || (isRunning() && hasDiffContent())}>
            <View class="flex-row flex-wrap items-center justify-end gap-2" style={{maxWidth:'100%'}}>
              <If when={!!visible()}>
                <View class="shrink-0 flex-row items-center gap-3">
                  <If when={canSplitLayout()}>
                    <AppTabs testID="diff-layout-switcher" variant="segmented" compact orientation="horizontal" accessibilityLabel="差异排版模式">
                      <AppTab label="统一" accessibilityLabel="统一视图" selected={wideLayout()==='unified'} onPress={()=>wideLayout.set('unified')}/>
                      <AppTab label="分栏" accessibilityLabel="分栏视图" selected={wideLayout()==='split'} onPress={()=>wideLayout.set('split')}/>
                    </AppTabs>
                  </If>
                  <AppSwitch compact accessibilityLabel="忽略空白差异" checked={ignoreWhitespace()} disabled={referencing()!==null}
                    onChange={onWhitespaceChange}>
                    <Text class={captionClass}>忽略空白差异</Text>
                  </AppSwitch>
                </View>
              </If>
              <View class="shrink-0 flex-row items-center gap-1">
                <If when={isRunning() && hasDiffContent()}>
                  <IconButton size="sm" compact icon="refresh" label="刷新改动"
                    busy={request.loading()} onPress={()=>refreshTick.set(refreshTick()+1)}/>
                </If>
                <If when={!!visible()}>
                  <View class="shrink-0 flex-row items-center gap-1">
                    <CompactIconButton wide icon="chevronUp" label="上一处改动" onPress={()=>void view()?.previousHunk()}/>
                    <CompactIconButton wide icon="chevronDown" label="下一处改动" onPress={()=>void view()?.nextHunk()}/>
                  </View>
                </If>
              </View>
            </View>
          </If>
        </View>
      </If>
    </If>

    <If when={truncated() && !file()}>
      <View testID="diff-truncated-banner"
        class={`flex-row flex-wrap items-center justify-between gap-2 ${layoutSpace.rowPad}`+(mobileSurface()?'':' rounded-[10px] bg-warning/10')}
        style={mobileSurface()
          ? {...mobileMinimalCardSurface({tone:'muted',radius:16}),backgroundColor:color.tintWarning,borderWidth:1,borderColor:color.tintWarningBorder}
          : {borderWidth:1,borderColor:color.tintWarningBorder}}>
        <Text class={`flex-1 ${typeClass.caption} text-warning`} style={{minWidth:160}}>
          {'共 '+fileStats().length+' 个文件，差异过长已截断。请选择单个文件查看完整改动。'}
        </Text>
        <If when={!p.expanded && fileStats().length>0}>
          <Action variant="subtle" size={r.mobile?'md':'sm'} centered touch={r.mobile} label="选择文件"
            onPress={()=>r.setDiffFilePickerOpen(true)}/>
        </If>
      </View>
    </If>

    <If when={patch()?.cachedAt}>{at=><Text class={captionClass} style={tabular}>{'离线缓存于 '+new Date(at()).toLocaleString()}</Text>}</If>
    <If when={sourceKey() && request.error()}>{e=><View accessibilityLiveRegion="polite"
      class={`flex-row flex-wrap items-center gap-2 ${layoutSpace.rowPad}`+(mobileSurface()?'':' rounded-[10px] bg-destructive/10')}
      style={mobileSurface()?mobileMinimalCardSurface({tone:'danger',radius:16}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
      <Text class={`flex-1 ${typeClass.caption} text-destructive`} style={{minWidth:0}}>{formatAccessError(e())}</Text>
      <Action variant="subtle" size={r.mobile?'md':'sm'} touch={r.mobile} label="重试" onPress={()=>refreshTick.set(refreshTick()+1)}/>
    </View>}</If>
    <If when={!!fileError()}>
      <View accessibilityLiveRegion="polite"
        class={`${layoutSpace.rowPad}`+(mobileSurface()?'':' rounded-[10px] bg-destructive/10')}
        style={mobileSurface()?mobileMinimalCardSurface({tone:'danger',radius:16}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
        <Text class={`${typeClass.caption} text-destructive`}>{fileError()}</Text>
      </View>
    </If>

    <If when={sourceKey() && showInitialSkeleton()}>
      <View testID="diff-loading-skeleton" accessibilityLabel="正在读取改动" accessibilityLiveRegion="polite"
        class={'flex-1 overflow-hidden '+(p.mobileGlass?'':'bg-card border border-border rounded-[10px]')}
        style={p.mobileGlass
          ? {...mobileMinimalCardSurface({radius:16}),borderBottomLeftRadius:0,borderBottomRightRadius:0,borderBottomWidth:0,minHeight:0}
          : {minHeight:0}}>
        <View class="flex-row items-center justify-between gap-2 px-3 py-2 bg-sidebar/55 border-b border-border/70">
          <SkeletonBlock width="42%" height={14}/>
          <SkeletonBlock width={64} height={14}/>
        </View>
        <View class={`${layoutSpace.cardPad} gap-2`}>
          <SkeletonBlock width="84%" height={14}/>
          <SkeletonBlock width="66%" height={14}/>
          <SkeletonBlock width="92%" height={14}/>
          <SkeletonBlock width="58%" height={14}/>
          <SkeletonBlock width="78%" height={14}/>
          <SkeletonBlock width="48%" height={14}/>
        </View>
      </View>
    </If>

    <If when={!!unavailableReason() || (!hasDiffContent() && !request.loading() && !request.error())}>
      <AppScroll class="flex-1" style={{minHeight:0}}>
        <View style={p.mobileGlass?{paddingBottom:(p.bottomInset?.()??0)+space.lg}:undefined}>
          <If when={unavailableReason()} else={
            <InspectorEmptyCard repo={r} kind="diff" compact={p.compact} mobileGlass={p.mobileGlass} running={isRunning()}
              selectedTask={activeTask}
              refreshing={request.loading()} onRefresh={()=>refreshTick.set(refreshTick()+1)}/>
          }>
            {reason=><View accessibilityLiveRegion="polite">
              <EmptyState compact icon="fileDiff" title="无法查看任务改动" description={reason()}/>
            </View>}
          </If>
        </View>
      </AppScroll>
    </If>

    <If when={hasDiffContent()}>
      <View testID={p.mobileGlass?'mobile-diff-frosted-surface':undefined}
        class={'flex-1 flex-row overflow-hidden '+(p.mobileGlass?'':'bg-card border border-border rounded-[10px]')}
        style={p.mobileGlass
          ? {...mobileMinimalCardSurface({radius:16}),borderBottomLeftRadius:0,borderBottomRightRadius:0,borderBottomWidth:0,minHeight:0}
          : {minHeight:0}}>
        <SplitGroup axis="horizontal" class="flex-1" subtleHandle disabled={!showFiles()} showThumb={showFiles()}
          handleAccessibilityLabel="调整文件列表宽度" onReset={()=>fileListWidth.set(248)}>
        <ResizablePanel visible={showFiles()} size={fileListWidth()} minSize={192} maxSize={420}
          onResize={e=>fileListWidth.set(e.size)}>
          <View testID="wide-diff-file-list" class="flex-1 flex-col bg-sidebar/50" style={{minHeight:0}}>
            <View class={`flex-row items-center justify-between gap-2 ${layoutSpace.rowPad} border-b border-border/70`}>
              <Text class="text-foreground" style={{...chatType.role,...tabular}}>{fileStats().length+' 个改动文件'}</Text>
              <View class="shrink-0 flex-row items-center gap-2">
                <If when={totalAdded()>0}>
                  <Text class={`${typeClass.caption} text-success font-medium`} style={tabular}>{'+'+totalAdded()}</Text>
                </If>
                <If when={totalRemoved()>0}>
                  <Text class={`${typeClass.caption} text-destructive font-medium`} style={tabular}>{'-'+totalRemoved()}</Text>
                </If>
              </View>
            </View>
            <DiffFileList files={fileStats} selectedFile={file} openingFile={openingFile} touch={false}
              fill
              onSelectAll={showAllFiles} onSelectFile={path=>void selectFile(path)}/>
          </View>
        </ResizablePanel>

        <ResizablePanel testID="diff-code-panel" class="flex-1 relative overflow-hidden"
          onLayout={e=>{
            const w=e.bounds.size.width;
            if(w>0 && Math.abs(w-untracked(codeWidth))>0.5)codeWidth.set(w);
          }}
          style={{minWidth:0,minHeight:0}}>
          <If when={!!visible()} else={
            <EmptyState
              class="flex-1"
              compact
              icon="fileDiff"
              title={file()?'该文件无文本差异':'请选择文件查看差异'}
              description={file()?'可能是二进制文件，或仅变更了文件模式。':'本次差异过长，请从文件列表中选择单个文件查看。'}
              actionLabel={!file() && !p.expanded && fileStats().length>0?'选择文件':undefined}
              onAction={!file() && !p.expanded && fileStats().length>0?()=>r.setDiffFilePickerOpen(true):undefined}
              actionVariant="secondary"/>
          }>
            <DiffView class="flex-1" patch={visible()} ignoreWhitespace={ignoreWhitespace()} layout={diffLayout()} inline="wordAlt" lineHeight={r.mobile?24:22}
              contentInset={{bottom:diffBottomInset()}}
              selectLineOnPress={diffSelectLineOnPress(r.mobile)}
              ref={v=>{
                latestView=v;
                queueMicrotask(()=>{if(!disposed && latestView===v && untracked(view)!==v)view.set(v);});
              }}
              onStatsChange={e=>{if(!file() && !hasServerIndex() && !truncated())viewStats.set(e.stats);}}
              onLineSelectionChange={e=>selection.set(e.range)}
              renderFileHeader={f=>{
                const parts=cachedPathParts(f.path);
                const touchHeight=r.mobile?(mobileTouchSize()??44):undefined;
                return <View class="flex-1 flex-row items-center justify-between gap-2 px-3 bg-sidebar/55 border-b border-border/70"
                  style={{minHeight:touchHeight??28,minWidth:0}}>
                  <Button accessibilityLabel={(f.collapsed?'展开':'折叠')+'文件 '+f.path} expanded={!f.collapsed} onPress={()=>view()?.toggleFile(f.path)}
                    class={'flex-1 flex-row items-center gap-2 px-1 -mx-1 rounded-md hover:bg-muted/60 active:bg-accent/70 '+focusRingClass}
                    activeStyle={pressScale()}
                    style={{minWidth:0,minHeight:touchHeight,...pressTransition()}}>
                    <View class="shrink-0"><Glyph name={f.collapsed?'chevronRight':'chevronDown'} size={12} tone="muted"/></View>
                    <Text class={`${typeClass.caption} text-foreground font-medium`}
                      style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {parts.name}
                    </Text>
                    <If when={!!parts.dir && !r.mobile}>
                      <Text class={`flex-1 ${typeClass.micro} text-muted-foreground`}
                        style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {parts.dir}
                      </Text>
                    </If>
                  </Button>
                  <View class="shrink-0 flex-row items-center gap-2">
                    <DiffStatColumns added={f.added} removed={f.deleted} binary={f.binary} compact={r.mobile}/>
                    <If when={!file() && fileStats().length>1}>
                      <IconButton size="sm" compact={!r.mobile} touch={r.mobile} icon="focus" iconSize={13}
                        busy={openingFile()===f.path} label={'仅查看文件 '+f.path} hint="仅看此文件"
                        onPress={()=>void selectFile(f.path)}/>
                    </If>
                  </View>
                </View>;
              }}
              renderHunkActions={h=><ReferenceDrag hunk={h}>
                <IconButton round elevated={!r.mobile} size={r.mobile?'lg':'sm'} compact={!r.mobile} touch={r.mobile} icon="quote" iconSize={13} tone="default"
                  disabled={referencing()!==null} busy={referencing()===h.index}
                  label="引用此修改块" hint={p.compact?'引用到输入框':'点击引用或拖到输入框'}
                  onPress={()=>void reference(h)}/>
              </ReferenceDrag>}/>
          </If>

          <If when={selectionInfo()}>
            {info=><View testID="diff-selection-bar"
              class="absolute items-center"
              style={{
                left:p.compact?space.md:space.lg,
                right:p.compact?space.md:space.lg,
                bottom:p.mobileGlass?Math.max(space.lg,(p.bottomInset?.()??0)+space.sm):space.lg,
                pointerEvents:'box-none',
                zIndex:15
              }}>
              <View class={'flex-row items-center justify-between gap-2'+(p.mobileGlass?'':' bg-popover/95')}
                style={{
                  width:p.compact?'100%':undefined,
                  maxWidth:p.compact?'100%':480,
                  minWidth:p.compact?0:280,
                  paddingLeft:space.md,
                  paddingRight:space.sm,
                  paddingVertical:p.compact?space.xs:space.sm,
                  borderRadius:radius.popup,
                  ...(p.mobileGlass
                    ? mobileGlassIslandSurface({elevated:true})
                    : {
                        borderWidth:1,
                        borderColor:color.surfaceHairline,
                        ...(supportsDesktopBackdropBlur()?{backdropFilter:'blur(8px)'}:{}),
                        boxShadow:elevatedShadow()
                      }),
                  ...(reduceMotion()?{}:{opacity:barOpacity,transform:[{translateY:barLift},{scale:barScale}]})
                }}>
                <Text class={`flex-1 ${typeClass.caption} text-foreground font-medium`}
                  style={{...tabular,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {info().summary}
                </Text>
                <View class="shrink-0 flex-row items-center gap-1">
                  <ReferenceDrag>
                    <Action variant="primary" size={r.mobile?'md':'sm'} centered touch={r.mobile}
                      label="引用所选行" hint={p.compact?undefined:'点击引用或拖到输入框'}
                      disabled={referencing()!==null}
                      busy={referencing()===-1}
                      busyLabel="正在引用所选行"
                      onPress={()=>void reference()}/>
                  </ReferenceDrag>
                  <IconButton size={r.mobile?'md':'sm'} touch={r.mobile} icon="close"
                    label="清除选择"
                    disabled={referencing()!==null}
                    onPress={()=>{view()?.setSelectedLines(null);selection.set(null);}}/>
                </View>
              </View>
            </View>}
          </If>
        </ResizablePanel>
        </SplitGroup>
      </View>
    </If>

    <If when={!p.expanded && p.compact}>
      <AppSheet side="bottom" surface="canvas" open={pickerOpen()}
        detents={APP_SHEET_DETENTS.medium}
        onOpenChange={e=>r.setDiffFilePickerOpen(e.open)}
        onClose={retainedPicker.clear}
        accessibilityLabel="改动文件清单">
        <AppSheetHeader title="改动文件" closeLabel="关闭文件清单" onClose={closeFilePicker}/>
        <View testID="diff-file-picker" class={`flex-1 ${layoutSpace.sheetPad} pt-1 ${layoutSpace.cardGap}`} style={{minHeight:0}}>
          <View class="shrink-0 flex-row items-center justify-between gap-2 px-1">
            <Text class={captionClass} style={tabular}>{pickerFiles().length+' 个改动文件'}</Text>
            <If when={pickerAdded()>0 || pickerRemoved()>0}>
              <View class="shrink-0 flex-row items-center gap-2">
                <If when={pickerAdded()>0}>
                  <Text class={`${typeClass.caption} text-success font-medium`} style={tabular}>{'+'+pickerAdded()}</Text>
                </If>
                <If when={pickerRemoved()>0}>
                  <Text class={`${typeClass.caption} text-destructive font-medium`} style={tabular}>{'-'+pickerRemoved()}</Text>
                </If>
              </View>
            </If>
          </View>
          <View class={'flex-1'+(mobileSurface()?'':' rounded-[10px] border border-border bg-card overflow-hidden')}
            style={mobileSurface()?{...mobileMinimalCardSurface(),minHeight:0}:{minHeight:0}}>
            <View class="flex-1 overflow-hidden" style={{borderRadius:mobileSurface()?20:radius.sheet,minHeight:0}}>
              <DiffFileList files={pickerFiles} selectedFile={file} openingFile={openingFile} touch={r.mobile} fill
                onSelectAll={showAllFiles} onSelectFile={path=>void selectFile(path)}/>
            </View>
          </View>
        </View>
      </AppSheet>
    </If>
  </View>;
}
