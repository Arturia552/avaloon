import {batch,cleanup,signal,Storage,untracked,type InputRef,type Signal} from 'nsh';
import {
  canonicalRepoFilePath,draftAttachmentName,formatRepoFileDraftPath,
  isDraftImageAttachment,isReusableRepoFile,mobileUploadPrefix,newId
} from '../../../shared/chat';
import type {RequestFn} from '../../../shared/request';
import type {CodeReference} from '../diffReference';
import {getTaskSpec} from '../repoSelectors';
import type {NativeDiscussMode,RepoMessageAttachment,Requirement,StoreNotifyFn,TaskRow} from '../repoTypes';
import type {SnapshotCursor} from './snapshotSync';

export type AddCodeRefResult={status:'added'|'duplicate'|'limit_reached';id:string};
export const MAX_CODE_REFS=12;

export type DraftTask={id:string;title:string};
export type SentDraft={
  text:string;files:string[];refs:CodeReference[];task?:DraftTask;
  questionKey:string;options:{index:number;label:string}[];questionTaskId?:string|null;
  mode?:NativeDiscussMode;
};
export type CoordinatorRetry={body:string;id:string;messageCount:number;cursor:SnapshotCursor;rev?:number};
export type SavedDrafts={
  text:Record<string,string>;files:Record<string,string[]>;refs:Record<string,CodeReference[]>;
  tasks:Record<string,DraftTask>;retries:Record<string,CoordinatorRetry>;
};

export function formatSkippedAttachmentsToast(skipped:Array<{name:string;reason:string}>,crossDevice:boolean):string{
  if(skipped.length===1){
    const item=skipped[0];
    return crossDevice
      ? '已跳过不可跨端回填的附件：'+item.name
      : '已跳过不可用附件：'+item.name+(item.reason?'（'+item.reason+'）':'');
  }
  const names=skipped.slice(0,2).map(item=>item.name).join('、')+(skipped.length>2?' 等 '+skipped.length+' 个':'');
  return crossDevice
    ? '已跳过 '+skipped.length+' 个不可跨端回填的附件：'+names
    : '已跳过 '+skipped.length+' 个不可用附件：'+names;
}

export type DraftsDeps={
  request:RequestFn;
  storage:Pick<typeof Storage,'getItem'|'setItem'|'removeItem'>;
  mobile:boolean;
  isRemotePeer:boolean;
  isClosed:()=>boolean;
  readOnlyOption?:()=>boolean;
  notify:StoreNotifyFn;
  repos:Signal<string[]>;
  activeRepo:Signal<string>;
  requirement:Signal<string>;
  currentDraftKey:()=>string;
  projectsReady:()=>boolean;
  networkOffline:()=>boolean;
  isDisconnected:()=>boolean;
  readOnly:()=>boolean;
  busy:()=>boolean;
  repo:()=>{root:string}|null;
  selectedRequirement:()=>Requirement|undefined;
  drafts:Signal<Record<string,string>>;
  draftFiles:Signal<Record<string,string[]>>;
  draftCodeRefs:Signal<Record<string,CodeReference[]>>;
  draftTasks:Signal<Record<string,DraftTask>>;
  discussionRetries:Map<string,CoordinatorRetry>;
  setComposerError:(message:string,key?:string)=>void;
  getLoadingRoots:()=>string[];
  getImagePreviews:()=>Signal<Record<string,string>>;
  getMessagePreviews:()=>Signal<Record<string,string>>;
  pruneDraftPreviews:()=>void;
  loadAttachmentPreview:(filePath:string,force?:boolean)=>void;
};

export function createDraftsController(deps:DraftsDeps){
  const {
    request,storage,mobile,isRemotePeer,isClosed,notify,repos,activeRepo,requirement,
    currentDraftKey,projectsReady,networkOffline,isDisconnected,readOnly,
    busy,repo,selectedRequirement,drafts,draftFiles,draftCodeRefs,draftTasks,
    discussionRetries,setComposerError
  }=deps;

  const highlightedCodeRefId=signal('');
  let codeRefHighlightTimer:ReturnType<typeof setTimeout>|undefined;
  function highlightCodeRef(id:string){
    if(codeRefHighlightTimer!==undefined){
      clearTimeout(codeRefHighlightTimer);
      codeRefHighlightTimer=undefined;
    }
    highlightedCodeRefId.set(id);
    if(!id)return;
    codeRefHighlightTimer=setTimeout(()=>{
      codeRefHighlightTimer=undefined;
      if(!isClosed() && highlightedCodeRefId()===id)highlightedCodeRefId.set('');
    },1200);
  }

  const composerEditing=signal(false);
  const composerComposing=signal(false);
  const newRequirementSeq=signal(0);
  let composerInput:InputRef|undefined;
  let focusComposerAt:((pos:number)=>void)|undefined;
  let composerModEnter:(()=>boolean)|undefined;
  let fillDraftSeq=0;

  const draftsReady=signal(false);
  let draftRetryTimer:ReturnType<typeof setTimeout>|undefined;
  let draftSavePending=false;
  let draftBackup:string|undefined;
  let draftSave=Promise.resolve();
  let draftSaveTimer:ReturnType<typeof setTimeout>|undefined;

  function writeDraftsNow(){
    if(draftSaveTimer){clearTimeout(draftSaveTimer);draftSaveTimer=undefined;}
    draftSavePending=false;
    const payload:SavedDrafts={text:{},files:{},refs:{},tasks:draftTasks(),retries:{}};
    for(const [k,v] of Object.entries(drafts()))if(v)payload.text[k]=v;
    for(const [k,v] of Object.entries(draftFiles()))if(v.length)payload.files[k]=v;
    for(const [k,v] of Object.entries(draftCodeRefs()))if(v.length)payload.refs[k]=v;
    for(const [key,retry] of discussionRetries){
      if(payload.text[key] || payload.files[key] || payload.refs[key])payload.retries[key]=retry;
    }
    const hasAny=Object.keys(payload.text).length || Object.keys(payload.files).length || Object.keys(payload.refs).length || Object.keys(payload.tasks).length;
    draftSave=draftSave.then(async()=>{
      if(draftBackup!==undefined){
        await storage.setItem('repo-drafts-backup-'+newId(),draftBackup);
        draftBackup=undefined;
      }
      if(hasAny)await storage.setItem('repo-drafts',JSON.stringify(payload));
      else await storage.removeItem('repo-drafts');
    }).catch(()=>{
      if(!isClosed())notify('草稿保存失败，请勿关闭工作区','warning');
    });
  }
  function persistDrafts(immediate=false){
    if(!untracked(draftsReady)){draftSavePending=true;return;}
    if(immediate){writeDraftsNow();return;}
    if(draftSaveTimer)clearTimeout(draftSaveTimer);
    draftSaveTimer=setTimeout(writeDraftsNow,250);
  }
  function parseDrafts(raw:string):Partial<SavedDrafts>{
    const parsed=JSON.parse(raw) as Partial<SavedDrafts>;
    if(!parsed || typeof parsed!=='object' || Array.isArray(parsed))throw Error('草稿格式有误');
    for(const group of [parsed.text,parsed.files,parsed.refs,parsed.tasks,parsed.retries]){
      if(group===undefined)continue;
      if(!group || typeof group!=='object' || Array.isArray(group))throw Error('草稿格式有误');
      for(const key of Object.keys(group)){
        const pair=JSON.parse(key);
        if(!Array.isArray(pair) || pair.length!==2 || !pair.every(v=>typeof v==='string'))throw Error('草稿标识有误');
      }
    }
    if(Object.values(parsed.text??{}).some(v=>typeof v!=='string')
      || Object.values(parsed.files??{}).some(v=>!Array.isArray(v) || v.some(path=>typeof path!=='string'))
      || Object.values(parsed.refs??{}).some(v=>!Array.isArray(v) || v.some(ref=>
        !ref || [ref.id,ref.path,ref.label,ref.text].some(value=>typeof value!=='string')))
      || Object.values(parsed.tasks??{}).some(v=>!v || typeof v.id!=='string' || typeof v.title!=='string')
      || Object.values(parsed.retries??{}).some(v=>!v || typeof v.id!=='string'))throw Error('草稿内容有误');
    return parsed;
  }
  function pruneDrafts(roots:string[]){
    if(deps.readOnlyOption?.())return;
    const keys=Object.keys({...drafts(),...draftFiles(),...draftCodeRefs(),...draftTasks()});
    if(!keys.length)return;
    const listed=new Set(roots);
    const obsolete=keys.filter(key=>!listed.has(JSON.parse(key)[0]));
    if(!obsolete.length)return;
    const text={...drafts()},files={...draftFiles()},refs={...draftCodeRefs()},tasks={...draftTasks()};
    for(const key of obsolete){delete text[key];delete files[key];delete refs[key];delete tasks[key];discussionRetries.delete(key);}
    batch(()=>{drafts.set(text);draftFiles.set(files);draftCodeRefs.set(refs);draftTasks.set(tasks);deps.pruneDraftPreviews();});
    persistDrafts(true);
  }
  async function restoreDrafts(delay=250){
    let raw:string|null;
    try{
      raw=await storage.getItem('repo-drafts');
    }catch{
      if(isClosed())return;
      draftRetryTimer=setTimeout(()=>void restoreDrafts(Math.min(delay*2,30000)),delay);
      if(delay===250)notify('草稿读取失败，正在重试，暂未保存新编辑','warning');
      return;
    }
    if(isClosed())return;
    let parsed:Partial<SavedDrafts>={};
    if(raw!==null){
      try{
        parsed=parseDrafts(raw);
        if(draftSavePending)draftBackup=raw;
      }catch{
        draftBackup=raw;
        notify('草稿数据损坏，保存新草稿前将备份原数据','warning');
      }
    }
    batch(()=>{
      for(const [key,retry] of Object.entries(parsed.retries??{})){
        if(!(key in drafts()) && !(key in draftFiles()) && !(key in draftCodeRefs()))discussionRetries.set(key,retry);
      }
      if(parsed.text)drafts.set({...parsed.text,...drafts()});
      if(parsed.files)draftFiles.set({...parsed.files,...draftFiles()});
      if(parsed.refs)draftCodeRefs.set({...parsed.refs,...draftCodeRefs()});
      if(parsed.tasks)draftTasks.set({...parsed.tasks,...draftTasks()});
      draftsReady.set(true);
    });
    if(mobile && projectsReady())pruneDrafts(repos());
    if(draftSavePending)writeDraftsNow();
  }
  const restoredDrafts=restoreDrafts();

  function draftKey(){return currentDraftKey();}
  function draftValue(){return drafts()[draftKey()]??'';}
  function setDraftTask(id:string,title:string){
    draftTasks.set({...draftTasks(),[draftKey()]:{id,title}});
    persistDrafts();
  }
  function selectDraftTask(task:TaskRow){
    if(readOnly() || task.requirement!==requirement() || !task.enabled)return;
    setDraftTask(task.id,getTaskSpec(task).title);
  }
  function removeDraftTask(key=draftKey()){
    const next={...draftTasks()};
    delete next[key];
    draftTasks.set(next);
    persistDrafts(true);
  }
  function setDraftValue(v:string,immediate=false){
    const key=draftKey();
    fillDraftSeq++;
    if(v!==draftValue())discussionRetries.delete(key);
    drafts.set({...drafts(),[key]:v});
    persistDrafts(immediate);
  }
  function canAppendDraftText(){
    const root=activeRepo();
    return !isClosed() && draftsReady() && projectsReady() && !isDisconnected() && !busy() && !!root && repos().includes(root)
      && repo()?.root===root && !deps.getLoadingRoots().includes(root) && (!requirement() || !!selectedRequirement());
  }
  function appendDraftText(key:string,text:string){
    if(!text.trim() || draftKey()!==key || !canAppendDraftText())return false;
    const previous=draftValue();
    setDraftValue(previous?previous+'\n\n'+text:text,true);
    return true;
  }
  function applyQuotedDraft(
    key:string,
    quoteText:string,
    stagedPaths:string[],
    stagedPreviews:Record<string,string>
  ){
    if(isClosed() || draftKey()!==key)return;
    const prevText=drafts()[key]??'';
    const nextText=!prevText.trim()
      ? quoteText
      : prevText.includes(quoteText)
        ? prevText
        : prevText+'\n\n'+quoteText;
    const prevFiles=draftFiles()[key]??[];
    const nextFiles=stagedPaths.length
      ? [...new Set([...prevFiles,...stagedPaths])].slice(0,16)
      : prevFiles;
    const imagePreviews=deps.getImagePreviews();
    batch(()=>{
      fillDraftSeq++;
      if(nextText!==prevText)discussionRetries.delete(key);
      drafts.set({...drafts(),[key]:nextText});
      if(nextFiles!==prevFiles)draftFiles.set({...draftFiles(),[key]:nextFiles});
      if(Object.keys(stagedPreviews).length){
        imagePreviews.set({...untracked(imagePreviews),...stagedPreviews});
      }
      setComposerError('',key);
      if(!mobile){
        for(const filePath of stagedPaths){
          if(nextFiles.includes(filePath) && isDraftImageAttachment(filePath) && !stagedPreviews[filePath]){
            deps.loadAttachmentPreview(filePath,false);
          }
        }
      }
    });
    persistDrafts(true);
    focusComposerAt?.(nextText.length);
  }

  async function fillDraft(text:string,attachments:readonly RepoMessageAttachment[]=[]){
    if(isClosed())return;
    const key=draftKey(),root=activeRepo(),rid=requirement(),seq=++fillDraftSeq;
    const items:RepoMessageAttachment[]=[];
    const seen=new Set<string>();
    for(const item of attachments){
      if(!item?.path)continue;
      const canonical=canonicalRepoFilePath(item.path);
      if(seen.has(canonical))continue;
      seen.add(canonical);
      items.push(item);
    }
    const nextFiles:string[]=[];
    const skipped:Array<{name:string;reason:string}>=[];
    const crossDevice=mobile || isRemotePeer;
    if(items.length){
      if(crossDevice){
        for(const item of items){
          if(isReusableRepoFile(item.path)){
            if(nextFiles.length<16){
              nextFiles.push(formatRepoFileDraftPath(item.path,item.name,item.bytes,item.mime));
            }
          }else{
            skipped.push({name:item.name || draftAttachmentName(item.path),reason:'不可跨端回填'});
          }
        }
      }else{
        try{
          const res=await request<{results?:Array<{path:string;available:boolean;reason?:string}>}>(
            '/attachments/check',
            {root,requirement:rid||undefined,paths:items.map(item=>canonicalRepoFilePath(item.path))}
          );
          if(isClosed() || seq!==fillDraftSeq || draftKey()!==key)return;
          const results=Array.isArray(res?.results)?res.results:[];
          for(let i=0;i<items.length;i++){
            const item=items[i];
            const result=results[i];
            if(result?.available){
              if(nextFiles.length<16){
                nextFiles.push(isReusableRepoFile(item.path)
                  ? formatRepoFileDraftPath(item.path,item.name,item.bytes,item.mime)
                  : item.path);
              }
            }else{
              skipped.push({name:item.name || draftAttachmentName(item.path),reason:result?.reason || '文件不可用'});
            }
          }
        }catch{
          if(isClosed() || seq!==fillDraftSeq || draftKey()!==key)return;
          for(const item of items){
            skipped.push({name:item.name || draftAttachmentName(item.path),reason:'校验失败'});
          }
        }
      }
    }
    if(isClosed() || seq!==fillDraftSeq || draftKey()!==key)return;
    const prevFiles=untracked(draftFiles)[key]??[];
    const staleUploads=crossDevice && !networkOffline()
      ? prevFiles.filter(p=>p.startsWith(mobileUploadPrefix) && !nextFiles.includes(p))
      : [];
    const seedPreviews:Record<string,string>={};
    const previewToLoad:string[]=[];
    const imagePreviews=deps.getImagePreviews();
    const msgPrevs=untracked(deps.getMessagePreviews());
    const imgPrevs=untracked(imagePreviews);
    for(const filePath of nextFiles){
      if(!isDraftImageAttachment(filePath))continue;
      const canonical=canonicalRepoFilePath(filePath);
      const existing=msgPrevs[canonical] ?? msgPrevs[filePath] ?? imgPrevs[filePath];
      if(existing && !existing.startsWith('blob:')){
        seedPreviews[filePath]=existing;
      }else{
        previewToLoad.push(filePath);
      }
    }
    batch(()=>{
      discussionRetries.delete(key);
      drafts.set({...drafts(),[key]:text});
      const nextDraftFiles={...draftFiles()};
      if(nextFiles.length)nextDraftFiles[key]=nextFiles;
      else delete nextDraftFiles[key];
      draftFiles.set(nextDraftFiles);
      if(draftCodeRefs()[key]?.length){
        const nextRefs={...draftCodeRefs()};
        delete nextRefs[key];
        draftCodeRefs.set(nextRefs);
      }
      setComposerError('',key);
      if(Object.keys(seedPreviews).length){
        imagePreviews.set({...untracked(imagePreviews),...seedPreviews});
      }
      deps.pruneDraftPreviews();
      for(const filePath of previewToLoad){
        deps.loadAttachmentPreview(filePath,false);
      }
    });
    for(const filePath of staleUploads){
      void request('/attachments/cancel',{path:filePath}).catch(()=>{});
    }
    persistDrafts(true);
    focusComposerAt?.(text.length);
    if(skipped.length){
      notify(formatSkippedAttachmentsToast(skipped,crossDevice),'warning');
    }
  }

  function focusComposer(){
    composerInput?.focus();
  }
  function blurComposer(){
    composerInput?.blur();
  }
  function insertComposerNewline(){
    if(composerComposing())return;
    if(composerModEnter?.())return;
    composerInput?.insertText('\n');
  }
  function bindComposer(ref:InputRef,focusAt:(pos:number)=>void,onModEnter?:()=>boolean){
    const replaced=Boolean(composerInput && composerInput!==ref);
    composerInput=ref;
    focusComposerAt=focusAt;
    composerModEnter=onModEnter;
    if(replaced && (untracked(composerEditing) || untracked(composerComposing))){
      queueMicrotask(()=>{
        if(isClosed() || composerInput!==ref)return;
        batch(()=>{
          if(untracked(composerEditing))composerEditing.set(false);
          if(untracked(composerComposing))composerComposing.set(false);
        });
      });
    }
  }
  function unbindComposer(ref:InputRef){
    if(composerInput!==ref)return;
    composerInput=undefined;
    focusComposerAt=undefined;
    composerModEnter=undefined;
    if(untracked(composerEditing) || untracked(composerComposing)){
      queueMicrotask(()=>{
        if(isClosed() || composerInput)return;
        batch(()=>{
          if(untracked(composerEditing))composerEditing.set(false);
          if(untracked(composerComposing))composerComposing.set(false);
        });
      });
    }
  }
  function draftAttachments(){return draftFiles()[draftKey()]??[];}
  function draftRefs(){return draftCodeRefs()[draftKey()]??[];}
  const codeRefDrags=new Map<string,()=>void>();
  function registerCodeRefDrag(reference:()=>void){
    const id='diff-ref:'+newId();
    codeRefDrags.set(id,reference);
    cleanup(()=>{codeRefDrags.delete(id);});
    return id;
  }
  function codeRefDrop(value:unknown){
    if(mobile || readOnly() || typeof value!=='string')return;
    return codeRefDrags.get(value);
  }
  function addCodeRef(ref:CodeReference):AddCodeRefResult{
    const key=draftKey();
    const list=draftCodeRefs()[key]??[];
    if(list.some(item=>item.id===ref.id)){
      highlightCodeRef(ref.id);
      notify('已引用 '+ref.label+'，已在输入框中定位');
      return {status:'duplicate',id:ref.id};
    }
    if(list.length>=MAX_CODE_REFS){
      notify('已达 12 条，请移除一条再引用','warning');
      return {status:'limit_reached',id:ref.id};
    }
    draftCodeRefs.set({...draftCodeRefs(),[key]:[...list,ref]});
    persistDrafts(true);
    notify('已引用 '+ref.label,'success');
    return {status:'added',id:ref.id};
  }
  function removeCodeRef(id:string){
    const key=draftKey();
    if(highlightedCodeRefId()===id)highlightCodeRef('');
    draftCodeRefs.set({...draftCodeRefs(),[key]:(draftCodeRefs()[key]??[]).filter(item=>item.id!==id)});
    persistDrafts(true);
  }

  function clearDraftFor(key:string,sent:string,sentFiles:string[]=[],sentRefIds:string[]=[]){
    if(key===draftKey())fillDraftSeq++;
    let changed=false;
    batch(()=>{
      if(sent && drafts()[key]===sent){
        drafts.set({...drafts(),[key]:''});
        changed=true;
      }
      if(sentFiles.length){
        const current=draftFiles()[key]??[];
        const rest=current.filter(p=>!sentFiles.includes(p));
        if(rest.length!==current.length){
          draftFiles.set({...draftFiles(),[key]:rest});
          deps.pruneDraftPreviews();
          changed=true;
        }
      }
      if(sentRefIds.length){
        if(sentRefIds.includes(highlightedCodeRefId()))highlightCodeRef('');
        const current=draftCodeRefs()[key]??[];
        const rest=current.filter(r=>!sentRefIds.includes(r.id));
        if(rest.length!==current.length){
          draftCodeRefs.set({...draftCodeRefs(),[key]:rest});
          changed=true;
        }
      }
    });
    if(changed)persistDrafts(true);
  }
  function restoreDraftFor(key:string,sent:SentDraft,append=false){
    if(isClosed())return false;
    const text=drafts()[key]??'',files=draftFiles()[key]??[],refs=draftCodeRefs()[key]??[];
    if(!append && (text || files.length || refs.length || draftTasks()[key]))return false;
    const nextFiles=append?[...new Set([...files,...sent.files])]:sent.files;
    const nextRefs=append?[...refs,...sent.refs.filter(item=>!refs.some(ref=>ref.id===item.id))]:sent.refs;
    if(nextFiles.length>16 || nextRefs.length>MAX_CODE_REFS){
      notify('追加后最多可有 16 个附件和 12 处引用，请先移除部分内容','warning');
      return false;
    }
    batch(()=>{
      if(key===draftKey())fillDraftSeq++;
      if(append)discussionRetries.delete(key);
      if(sent.text)drafts.set({...drafts(),[key]:text?text+'\n\n'+sent.text:sent.text});
      if(sent.task && !draftTasks()[key])draftTasks.set({...draftTasks(),[key]:sent.task});
      if(sent.files.length){
        draftFiles.set({...draftFiles(),[key]:nextFiles});
        if(!mobile && key===draftKey()){
          for(const filePath of sent.files){
            if(isDraftImageAttachment(filePath))deps.loadAttachmentPreview(filePath,false);
          }
        }
      }
      if(sent.refs.length)draftCodeRefs.set({...draftCodeRefs(),[key]:nextRefs});
      deps.pruneDraftPreviews();
    });
    persistDrafts(true);
    return true;
  }

  function dispose(){
    if(draftRetryTimer!==undefined)clearTimeout(draftRetryTimer);
    if(codeRefHighlightTimer!==undefined){
      clearTimeout(codeRefHighlightTimer);
      codeRefHighlightTimer=undefined;
    }
    if(draftSaveTimer)writeDraftsNow();
  }

  return {
    highlightedCodeRefId,
    highlightCodeRef,
    composerEditing,
    composerComposing,
    newRequirementSeq,
    bumpNewRequirementSeq:()=>newRequirementSeq.update(n=>n+1),
    draftsReady,
    restoredDrafts,
    persistDrafts,
    pruneDrafts,
    bumpFillDraftSeq:()=>{fillDraftSeq++;},
    focusComposerAtPos:(pos:number)=>{focusComposerAt?.(pos);},
    draftKey,
    draftValue,
    setDraftTask,
    selectDraftTask,
    removeDraftTask,
    setDraftValue,
    canAppendDraftText,
    appendDraftText,
    applyQuotedDraft,
    fillDraft,
    focusComposer,
    blurComposer,
    insertComposerNewline,
    bindComposer,
    unbindComposer,
    draftAttachments,
    draftRefs,
    registerCodeRefDrag,
    codeRefDrop,
    addCodeRef,
    removeCodeRef,
    clearDraftFor,
    restoreDraftFor,
    dispose
  };
}
