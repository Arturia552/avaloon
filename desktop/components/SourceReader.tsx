import {batch,cleanup,computed,effect,keymap,linkedSignal,Loading,signal,Text,untracked,View} from 'nsh';
import type {EditorRange,EditorRef,EditorSelection} from 'nsh/base';
import {formatAccessError} from '../../shared/request';
import {sourceCodeReference,type SourceSelection} from '../store/diffReference';
import {
  isRequirementActive,
  type RepoInspectorItem,
  type RepoStore,
  type SourceReadResponse,
  type SourceTarget,
  type SourceWriteResponse
} from '../store/repoStore';
import {
  Action,AppCodeEditor,AppProgress,Glyph,IconButton,MotionScope,StatusDot,Tree,
  captionClass,codeFont,focusRingClass,hapticImpact,layoutSpace,pushToast,space,typeClass,typeScale,
  type TreeItem
} from '../../shared/ui';

type ReaderProps={repo:RepoStore;root:string;compact?:boolean};

type SourceDirectoryState={items?:TreeItem[];error?:string};

function buildFileTreeItems(
  items:TreeItem[],
  directories:ReadonlyMap<string,SourceDirectoryState>
):TreeItem[]{
  return items.map(item=>{
    if(!item.id.endsWith('/'))return item;
    const path=item.id.slice(0,-1);
    const dir=directories.get(path);
    if(dir?.error!==undefined)return {...item,children:[{id:'\0'+path,label:'读取失败，重试'}]};
    return dir?.items?.length?{...item,children:buildFileTreeItems(dir.items,directories)}:item;
  });
}

function FileTree(p:{repo:RepoStore;root:string;selectedFile:()=>string;onOpen:(path:string)=>void}){
  const directories=signal(new Map<string,SourceDirectoryState>());
  let lastSelected:string|null=untracked(p.selectedFile)||null;
  const selected=linkedSignal<string|null>(()=>{
    const active=p.selectedFile();
    if(active){
      lastSelected=active;
      return active;
    }
    return lastSelected;
  });
  const controller=new AbortController();
  cleanup(()=>controller.abort());

  async function readDirectory(path:string,abort:AbortSignal){
    const entries=await p.repo.listSourceDirectory(p.root,path,abort);
    return entries.map(entry=>entry.kind==='directory'
      ? {id:entry.path+'/',label:entry.name,expandable:true}
      : {id:entry.path,label:entry.name});
  }
  const root=computed(async({signal:abort})=>untracked(()=>readDirectory('',abort)));
  const tree=computed(()=>buildFileTreeItems(root()??[],directories()));

  async function load(path:string){
    const previous=directories().get(path);
    if(previous && previous.error===undefined)return;
    directories.update(prev=>new Map(prev).set(path,{}));
    let directory:SourceDirectoryState;
    try{
      directory={items:await readDirectory(path,controller.signal)};
    }catch(e){
      if(controller.signal.aborted)return;
      directory={error:formatAccessError(e,'读取目录失败')};
    }
    if(!controller.signal.aborted){
      directories.update(prev=>new Map(prev).set(path,directory));
    }
  }

  function activate(id:string){
    if(id.startsWith('\0'))void load(id.slice(1));
    else if(!id.endsWith('/'))p.onOpen(id);
  }

  return <Tree class="flex-1" accessibilityLabel="文件树" items={tree()} selected={selected()}
    itemClass={'group px-2 py-1 rounded-md hover:bg-muted selected:bg-accent '+focusRingClass}
    empty={<View class="p-2 gap-2">
      <If when={root.error()} else={<Text class={captionClass}>空目录</Text>}>
        <Text class={captionClass}>{formatAccessError(root.error(),'读取目录失败')}</Text>
        <View class="flex-row">
          <Action size="sm" label="重试" busy={root.loading()} busyLabel="正在读取目录" onPress={()=>root.refetch()}/>
        </View>
      </If>
    </View>}
    onExpand={e=>{if(e.id.endsWith('/'))void load(e.id.slice(0,-1));}}
    onSelectedChange={e=>{lastSelected=e.selected;selected.set(e.selected);}} onAction={e=>activate(e.id)}
    renderItem={entry=><View class="flex-1 flex-row items-center gap-2" style={{minWidth:0,paddingLeft:entry.depth*space.md}}>
      <If when={entry.folder}>
        <View class="group-aria-expanded:rotate-90"><Glyph name="chevronRight" size={10} tone="muted"/></View>
      </If>
      <If when={!entry.id.startsWith('\0')}>
        <Glyph name={entry.folder?'folder':'file'} size={14} tone="muted"/>
      </If>
      <Text class="flex-1 text-foreground" style={{...typeScale.label,fontWeight:400,numberOfLines:1,textOverflow:'ellipsis'}}>{entry.label}</Text>
    </View>}/>;
}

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

function isUnsupportedSourceRoute(error:unknown):boolean{
  const msg=formatAccessError(error);
  return /(?:unknown|unsupported)\s+route|(?:unknown|unsupported)\s+\/source\/read|此操作仅在桌面端可用|^404\b/i.test(msg);
}

function SourceDocument(p:{repo:RepoStore;root:string;path:string;compact?:boolean}){
  const r=p.repo;
  const ownerDesktop=()=>!r.mobile && !r.readOnly() && r.peerRole()==='owner';
  const reqLocked=()=>{
    const req=r.selectedRequirement();
    if(!req)return false;
    const st=req.state,ex=req.executionState;
    return isRequirementActive(st) || isRequirementActive(ex)
      || ['delivering','deleting','handing_off','handed_off','integration_conflict'].includes(st)
      || ['delivering','deleting'].includes(ex??'');
  };

  async function loadSource(rootPath:string,filePath:string,abort:AbortSignal):Promise<SourceReadResponse>{
    const rid=r.requirement();
    if(!r.mobile){
      try{
        const res=await r.request<SourceReadResponse>('/source/read',{
          root:rootPath,
          ...(rid?{requirement:rid}:{}),
          path:filePath
        },{signal:abort});
        if(res && typeof res==='object' && typeof res.content==='string'){
          return {
            content:res.content,
            target:res.target==='candidate'?'candidate':'workspace',
            writable:Boolean(res.writable)
          };
        }
      }catch(e){
        if(abort.aborted)throw e;
        if(!isUnsupportedSourceRoute(e))throw e;
      }
    }
    const content=await r.readSourceFile(rootPath,filePath,abort);
    const req=r.selectedRequirement();
    const target:SourceTarget=req?.candidate && req?.dir && !reqLocked()?'candidate':'workspace';
    return {content,target,writable:ownerDesktop() && !reqLocked()};
  }

  const source=computed(async({signal:abort})=>{
    const rootPath=p.root;
    const filePath=p.path;
    return untracked(()=>loadSource(rootPath,filePath,abort));
  });
  const editing=signal(false);
  const draft=signal('');
  const userModifiedDraft=signal(false);
  const saving=signal(false);
  const saveError=signal('');
  const range=signal<EditorRange|null>(null);

  let disposed=false;
  let latestEditor:EditorRef|null=null;
  let revealedItem:RepoInspectorItem|null=null;
  let revisionSyncSeq=0;
  let draftSyncSeq=0;
  cleanup(()=>{
    disposed=true;
    revisionSyncSeq++;
    draftSyncSeq++;
    latestEditor=null;
    revealedItem=null;
  });

  function revealTargetLine(editor:EditorRef|null,item:RepoInspectorItem|null){
    if(disposed || !editor || !item || item===revealedItem || item.kind!=='source' || item.file!==p.path)return;
    const line=validSourceLine(item.line);
    revealedItem=item;
    if(line!==undefined)editor.revealLineAtTop(Math.max(0,line-1));
  }

  effect(()=>{
    const item=r.activeInspector();
    if(source()===undefined)return;
    revealTargetLine(latestEditor,item);
  });

  const baseContent=()=>source()?.content??'';
  const currentText=()=>editing()?draft():baseContent();
  const target=():SourceTarget=>source()?.target??'workspace';
  const canEdit=()=>ownerDesktop() && !r.disconnected() && !reqLocked() && (source()?.writable??false);
  const dirty=computed(()=>editing() && draft()!==baseContent());

  const revisionKey=computed(()=>{
    const req=r.selectedRequirement();
    const repo=r.snapshot()?.repo;
    return [
      r.requirement()||'',
      req?.state??'',
      req?.executionState??'',
      req?.candidate??'',
      req?.dir??'',
      reqLocked()?'1':'0',
      repo?.head??'',
      (repo?.changes??[]).join('\0'),
      ownerDesktop()?'1':'0'
    ].join('|');
  });

  let lastRevisionKey=untracked(revisionKey);
  let staleRevision=false;
  let pendingExternalSync=false;

  effect(()=>{
    const nextKey=revisionKey();
    if(nextKey===lastRevisionKey)return;
    lastRevisionKey=nextKey;
    const seq=++revisionSyncSeq;
    if(untracked(saving))return;
    if(untracked(dirty)){
      staleRevision=true;
      return;
    }
    staleRevision=false;
    queueMicrotask(()=>{
      if(disposed || seq!==revisionSyncSeq)return;
      if(untracked(saving))return;
      if(untracked(dirty)){
        staleRevision=true;
        return;
      }
      if(untracked(reqLocked) && untracked(editing)){
        editing.set(false);
      }
      pendingExternalSync=true;
      source.refetch();
    });
  });

  effect(()=>{
    const loaded=source();
    if(!loaded || !pendingExternalSync)return;
    pendingExternalSync=false;
    if(!untracked(editing) || untracked(userModifiedDraft))return;
    const seq=++draftSyncSeq;
    queueMicrotask(()=>{
      if(disposed || seq!==draftSyncSeq || untracked(source)!==loaded)return;
      if(untracked(editing) && !untracked(userModifiedDraft) && untracked(draft)!==loaded.content){
        draft.set(loaded.content);
      }
    });
  });

  const selectedLines=computed(()=>{
    const cur=range();
    return cur && {startLine:cur.start.line+1,endLine:cur.end.line+(cur.end.column===0?0:1)};
  });
  const starts=computed(()=>{
    const text=currentText(),offsets=[0];
    for(let i=text.indexOf('\n');i>=0;i=text.indexOf('\n',i+1))offsets.push(i+1);
    return offsets;
  });
  function excerpt({start,end}:EditorRange){
    const offsets=starts();
    if(end.line>=offsets.length)return '';
    return currentText().slice(offsets[start.line]+start.column,offsets[end.line]+end.column);
  }
  const hasSelectionText=computed(()=>{
    const cur=range();
    return !!cur && excerpt(cur).length>0;
  });

  function quoteToChat(){
    const cur=range();
    const lines=selectedLines();
    if(!cur || !lines || r.readOnly())return;
    const text=excerpt(cur);
    if(!text.length)return;
    const ref=sourceCodeReference({path:p.path,...lines,text});
    const res=r.addCodeRef(ref);
    if(res.status==='limit_reached')return;
    hapticImpact('light');
    if(p.compact)r.closeInspector();
    r.focusComposer();
  }

  function enterEdit(){
    if(!canEdit())return;
    batch(()=>{
      draft.set(baseContent());
      userModifiedDraft.set(false);
      saveError.set('');
      editing.set(true);
    });
    queueMicrotask(()=>{if(!disposed)latestEditor?.focus();});
  }

  function exitEdit(){
    if(saving())return;
    const needsRefresh=staleRevision;
    staleRevision=false;
    revisionSyncSeq++;
    draftSyncSeq++;
    batch(()=>{
      draft.set(baseContent());
      userModifiedDraft.set(false);
      saveError.set('');
      editing.set(false);
    });
    if(needsRefresh){
      pendingExternalSync=true;
      source.refetch();
    }
  }

  async function save(){
    if(!dirty() || saving() || !canEdit())return;
    const content=draft();
    const rootPath=p.root;
    const filePath=p.path;
    const rid=r.requirement();
    saving.set(true);
    saveError.set('');
    try{
      const res=await r.request<SourceWriteResponse>('/source/write',{
        root:rootPath,
        ...(rid?{requirement:rid}:{}),
        path:filePath,
        content
      });
      if(disposed)return;
      const savedTarget:SourceTarget=res?.target==='candidate'?'candidate':'workspace';
      staleRevision=false;
      batch(()=>{
        source.mutate({
          content,
          target:savedTarget,
          writable:ownerDesktop() && !untracked(reqLocked)
        });
        userModifiedDraft.set(false);
      });
      pushToast(savedTarget==='candidate'?'已保存并更新候选':'已保存到工作区','success');
      await r.refresh(rootPath);
      if(!disposed){
        lastRevisionKey=untracked(revisionKey);
        if(untracked(reqLocked)){
          source.mutate({content,target:savedTarget,writable:false});
          editing.set(false);
        }
      }
    }catch(e){
      if(!disposed){
        const msg=formatAccessError(e,'保存失败');
        saveError.set(msg);
        pushToast(msg,'danger');
      }
    }finally{
      if(!disposed)saving.set(false);
    }
  }

  effect(()=>{
    if(!editing())return;
    return keymap.bind('mod+s',()=>{
      if(dirty() && !saving() && canEdit())void save();
    },{when:'always',overFocused:true});
  });

  return <View class="flex-1 gap-2" style={{minWidth:0,minHeight:0}}>
    <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minHeight:28,minWidth:0}}>
      <View class="flex-row items-center gap-2 flex-1" style={{minWidth:120}}>
        <Text class="text-foreground" style={{...codeFont,...typeScale.caption,fontWeight:500,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
          {p.path}
        </Text>
        <If when={source()!==undefined && (editing() || target()==='candidate')}>
          <View class="shrink-0 px-2 rounded bg-muted/80">
            <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>
              {target()==='candidate'?'候选':'工作区'}
            </Text>
          </View>
        </If>
        <If when={dirty()}>
          <View testID="source-dirty-indicator" class="shrink-0 flex-row items-center gap-1">
            <StatusDot tone="warning"/>
            <Text class={`${typeClass.micro} font-medium text-warning`}>未保存</Text>
          </View>
        </If>
      </View>

      <View class="shrink-0 flex-row flex-wrap items-center gap-1">
        <If when={!r.readOnly() && selectedLines() && hasSelectionText()}>
          <Action size="sm" variant="tonal" compact leadingIcon="quote"
            label={'引用到对话 '+lineLabel(selectedLines()!)}
            onPress={quoteToChat}/>
        </If>
        <If when={ownerDesktop() && source()!==undefined}>
          <If when={editing()} else={
            <Action size="sm" variant="secondary" compact leadingIcon="edit" label="编辑"
              disabled={!canEdit()} onPress={enterEdit}/>
          }>
            <Action size="sm" variant="ghost" compact label={dirty()?'放弃修改':'退出编辑'}
              disabled={saving()} onPress={exitEdit}/>
            <Action size="sm" variant="primary" compact label="保存"
              hint={'保存 ('+keymap.label('mod+s')+')'}
              disabled={!dirty() || saving() || !canEdit()}
              busy={saving()} busyLabel="正在保存"
              onPress={()=>void save()}/>
          </If>
        </If>
      </View>
    </View>

    <If when={!!saveError()}>
      <Text class={`${typeClass.caption} text-destructive`}>{saveError()}</Text>
    </If>

    <If when={source.error()}>
      <View class="p-3 gap-2">
        <Text class={captionClass}>{formatAccessError(source.error())}</Text>
        <View class="flex-row">
          <Action size="sm" label="重试" busy={source.loading()} busyLabel="正在读取源码" onPress={()=>source.refetch()}/>
        </View>
      </View>
    </If>

    <If when={source()!==undefined}>
      <AppCodeEditor class="flex-1" style={{minWidth:0,minHeight:0}} accessibilityLabel={'源码 '+p.path}
        value={currentText()} language={p.path} readOnly={!editing() || saving()} lineNumbers softWrap={false}
        ref={editor=>{
          latestEditor=editor;
          if(editor && untracked(source)!==undefined)revealTargetLine(editor,untracked(r.activeInspector));
        }}
        onChange={e=>{
          if(!editing())return;
          draft.set(e.value);
          userModifiedDraft.set(e.value!==baseContent());
          if(saveError())saveError.set('');
        }}
        onSelectionChange={e=>range.set(orderedRange(e.selections.at(-1)))}/>
    </If>
  </View>;
}

export function SourceReader(p:ReaderProps){
  const sourceInspector=computed(()=>{
    const item=p.repo.activeInspector();
    return item?.kind==='source'?item:null;
  });
  const initialFile=computed(()=>sourceInspector()?.file??'');
  let lastRoot=untracked(()=>p.root);
  let lastFile=untracked(initialFile);
  const file=linkedSignal<string>(()=>{
    const currentRoot=p.root;
    const target=initialFile();
    if(currentRoot!==lastRoot){
      lastRoot=currentRoot;
      lastFile=target;
      return target;
    }
    if(target){
      lastFile=target;
      return target;
    }
    return lastFile;
  });
  const width=signal(440);
  const stacked=()=>width()<360;
  let lastShowTree=true;
  let lastAutoHideRoot=untracked(()=>p.root);
  let lastAutoHideItem:RepoInspectorItem|null=untracked(sourceInspector);
  const showTree=linkedSignal<boolean>(()=>{
    const currentRoot=p.root;
    const item=sourceInspector();
    const target=item?.file??'';
    if(currentRoot!==lastAutoHideRoot){
      lastAutoHideRoot=currentRoot;
      lastAutoHideItem=item;
      if(!target){
        lastShowTree=true;
        return true;
      }
      if(untracked(stacked)){
        lastShowTree=false;
        return false;
      }
      return lastShowTree;
    }
    if(target && item!==lastAutoHideItem){
      lastAutoHideItem=item;
      if(untracked(stacked)){
        lastShowTree=false;
        return false;
      }
    }
    return lastShowTree;
  });
  const showDocument=()=>!(stacked() && showTree());
  const treeWidth=()=>stacked()?'100%':Math.min(220,Math.max(132,Math.round(width()*0.3)));

  function toggleTree(){
    const next=!showTree();
    lastShowTree=next;
    showTree.set(next);
  }

  function open(path:string){
    batch(()=>{
      lastFile=path;
      file.set(path);
      if(p.repo.activeInspector()?.kind==='source' && p.repo.activeInspector()?.file!==path){
        p.repo.openInspector({kind:'source',file:path},{replace:true});
      }
      lastAutoHideItem=untracked(sourceInspector);
      if(stacked()){
        lastShowTree=false;
        showTree.set(false);
      }
    });
  }

  return <View testID="source-reader" class="flex-1 gap-2" style={{minWidth:0,minHeight:0}} onLayout={e=>{
    if(e.bounds.size.width>0)width.set(e.bounds.size.width);
  }}>
    <View class={`flex-row items-center ${layoutSpace.inlineGap} px-3 pt-2`}>
      <IconButton size="sm" compact icon="tree" label="文件树" hint={showTree()?'隐藏文件树':'显示文件树'}
        selected={showTree()} expanded={showTree()} onPress={toggleTree}/>
      <If when={!showTree() && !!file()}>
        <Text class={captionClass} style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
          {file()}
        </Text>
      </If>
    </View>
    <View class="flex-1 flex-row gap-2 px-3 pb-3" style={{minWidth:0,minHeight:0}}>
      <MotionScope active={showTree}>
        <View class="shrink-0 bg-sidebar/75 border border-border/60 rounded-lg overflow-hidden"
          style={{display:showTree()?'flex':'none',width:treeWidth(),minHeight:0}}>
          <Each of={[p.root]} key={root=>root}>
            {root=><Loading fallback={<View class="p-2"><AppProgress class="w-full" indeterminate accessibilityLabel="正在读取目录"/></View>}>
              <FileTree repo={p.repo} root={root()} selectedFile={file} onOpen={open}/>
            </Loading>}
          </Each>
        </View>
      </MotionScope>
      <MotionScope active={showDocument}>
        <View class="flex-1" style={{minWidth:0,minHeight:0,display:showDocument()?'flex':'none'}}>
          <If when={!file()}>
            <View class="flex-1 items-center justify-center p-4">
              <Text class={captionClass}>从左侧文件树选择文件查看或引用</Text>
            </View>
          </If>
          <Each of={file()?[{key:p.root+'\0'+(p.repo.requirement()||'')+'\0'+file(),path:file()}]:[]} key={item=>item.key}>
            {item=><Loading fallback={<View class="p-3 gap-2">
              <Text class={captionClass}>{item().path}</Text>
              <AppProgress class="w-full" indeterminate accessibilityLabel="正在读取源码"/>
            </View>}>
              <SourceDocument repo={p.repo} root={p.root} path={item().path} compact={p.compact}/>
            </Loading>}
          </Each>
        </View>
      </MotionScope>
    </View>
  </View>;
}
