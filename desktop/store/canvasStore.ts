import {batch,cleanup,computed,signal,untracked} from 'nsh';
import {
  CANVAS_ROUTES,
  type CanvasActionKind,
  type CanvasActionResponse,
  type CanvasCacheSvgResponse,
  type CanvasDetail,
  type CanvasExportRepoRequest,
  type CanvasExportRepoResponse,
  type CanvasInlineEditCancelRequest,
  type CanvasInlineEditCancelResponse,
  type CanvasInlineEditRequest,
  type CanvasInlineEditResponse,
  type CanvasListResponse,
  type CanvasPatchRequest,
  type CanvasPatchResponse,
  type CanvasSaveRequest,
  type CanvasSummary,
  type CanvasTheme
} from '../../shared/canvas';
import {errorCode,formatAccessError,isAbortError,type RequestFn} from '../../shared/request';
import type {RepoSnapshot,StoreNotifyFn} from './repoTypes';

const MAX_CANVAS_DETAIL_CACHE=32;
const EMPTY_CANVASES:CanvasSummary[]=[];

export type CanvasSaveInput=Omit<CanvasSaveRequest,'root'|'requirement'>;
export type CanvasPatchInput=Omit<CanvasPatchRequest,'root'|'requirement'>;
export type CanvasInlineEditInput=Omit<CanvasInlineEditRequest,'root'|'requirement'>;
export type CanvasInlineEditCancelInput=Omit<CanvasInlineEditCancelRequest,'root'|'requirement'>;
export type CanvasExportRepoInput=Omit<CanvasExportRepoRequest,'root'|'requirement'>;

export type CanvasExportRepoResult=
  | {status:'exported';response:CanvasExportRepoResponse}
  | {status:'exists';message:string}
  | {status:'error';message:string}
  | {status:'cancelled'};

export type CanvasStoreDeps={
  request:RequestFn;
  isClosed:()=>boolean;
  activeRepo:()=>string;
  requirement:()=>string;
  snapshot:()=>RepoSnapshot|null;
  disconnected:()=>boolean;
  patchStoredSnapshot:(root:string,patch:(snap:RepoSnapshot)=>RepoSnapshot)=>void;
  refresh:(root?:string)=>Promise<void>;
  notify?:StoreNotifyFn;
};

function detailCacheKey(
  root:string,
  requirement:string,
  canvasId:string,
  version:number,
  theme?:CanvasTheme
):string{
  return `${root}\0${requirement}\0${canvasId}\0${version}\0${theme??''}`;
}

function sessionScopeKey(root:string,requirement:string):string{
  return `${root}\0${requirement}`;
}

function sortCanvases(list:readonly CanvasSummary[]):CanvasSummary[]{
  return list.slice().sort((a,b)=>{
    if(a.archived!==b.archived)return a.archived?1:-1;
    if(a.pinned!==b.pinned)return a.pinned?-1:1;
    return b.updatedAt-a.updatedAt || a.slug.localeCompare(b.slug);
  });
}

function toSummary(detail:CanvasDetail):CanvasSummary{
  return {
    id:detail.id,
    requirement:detail.requirement,
    slug:detail.slug,
    title:detail.title,
    kind:detail.kind,
    ...(detail.language!==undefined?{language:detail.language}:{}),
    currentVersion:detail.currentVersion,
    pinned:detail.pinned,
    archived:detail.archived,
    createdByKind:detail.createdByKind,
    createdByKey:detail.createdByKey,
    ...(detail.sourceMessageId!==undefined?{sourceMessageId:detail.sourceMessageId}:{}),
    createdAt:detail.createdAt,
    updatedAt:detail.updatedAt
  };
}

function toDetail(patched:CanvasPatchResponse):CanvasDetail{
  return {
    ...toSummary(patched),
    version:patched.version,
    content:patched.content,
    ...(patched.renderedSvg!==undefined?{renderedSvg:patched.renderedSvg}:{}),
    versions:patched.versions
  };
}

function isInlineEditCancelledError(err:unknown):boolean{
  if(isAbortError(err))return true;
  const msg=err instanceof Error && err.message?err.message:String(err??'');
  return msg.includes('ERR_CANVAS_INLINE_EDIT_CANCELLED');
}

function isExportExistsError(err:unknown):boolean{
  if(errorCode(err)==='ERR_CANVAS_EXPORT_EXISTS')return true;
  const msg=err instanceof Error && err.message?err.message:String(err??'');
  return msg.includes('ERR_CANVAS_EXPORT_EXISTS');
}

type ActiveInlineEdit={
  ctrl:AbortController;
  root:string;
  requirement:string;
  canvasId:string;
  requestId:string;
};

export function createCanvasStore(deps:CanvasStoreDeps){
  const detailCache=signal<Record<string,CanvasDetail>>({});
  const detailOrder:string[]=[];
  const archivedLists=signal<Record<string,CanvasSummary[]>>({});
  const loadingKeys=signal<Record<string,boolean>>({});
  const detailErrors=signal<Record<string,string>>({});
  const listLoading=signal(false);
  const saving=signal(false);
  const acting=signal(false);
  const exporting=signal(false);
  const inlineEditing=signal(false);
  const lastError=signal('');

  const inFlight=new Map<string,Promise<CanvasDetail|null>>();
  const inlineEditControllers=new Map<string,ActiveInlineEdit>();
  const controllers=new Set<AbortController>();
  let inlineEditSeq=0;
  let disposed=false;

  function trackController():AbortController{
    const ctrl=new AbortController();
    controllers.add(ctrl);
    return ctrl;
  }

  function releaseController(ctrl:AbortController){
    controllers.delete(ctrl);
  }

  function putDetail(key:string,detail:CanvasDetail){
    const prev=untracked(detailCache);
    const next={...prev,[key]:detail};
    const existingIdx=detailOrder.indexOf(key);
    if(existingIdx>=0)detailOrder.splice(existingIdx,1);
    detailOrder.push(key);
    while(detailOrder.length>MAX_CANVAS_DETAIL_CACHE){
      const evicted=detailOrder.shift();
      if(evicted)delete next[evicted];
    }
    detailCache.set(next);
  }

  function removeCanvasFromCache(root:string,requirement:string,canvasId:string){
    const prefix=`${root}\0${requirement}\0${canvasId}\0`;
    const prev=untracked(detailCache);
    let changed=false;
    const next:Record<string,CanvasDetail>={};
    for(const [k,v] of Object.entries(prev)){
      if(k.startsWith(prefix)){
        changed=true;
        const idx=detailOrder.indexOf(k);
        if(idx>=0)detailOrder.splice(idx,1);
      }else{
        next[k]=v;
      }
    }
    if(changed)detailCache.set(next);
  }

  function patchCanvasSummaryInSnapshot(root:string,summary:CanvasSummary|null,removedId?:string){
    deps.patchStoredSnapshot(root,snap=>{
      const current=snap.canvases??[];
      const next=current.filter(item=>item.id!==(summary?.id??removedId));
      if(summary && !summary.archived)next.push(summary);
      return {...snap,canvases:sortCanvases(next)};
    });
  }

  const snapshotCanvases=computed<CanvasSummary[]>(()=>{
    const rid=deps.requirement();
    if(!rid)return EMPTY_CANVASES;
    const raw=deps.snapshot()?.canvases;
    if(!raw?.length)return EMPTY_CANVASES;
    const filtered=raw.filter(item=>item.requirement===rid);
    return filtered.length?sortCanvases(filtered):EMPTY_CANVASES;
  });

  function canvasesForSession(includeArchived=false):CanvasSummary[]{
    const root=deps.activeRepo(),rid=deps.requirement();
    if(!root || !rid)return EMPTY_CANVASES;
    const active=snapshotCanvases();
    if(!includeArchived)return active;
    const fetched=archivedLists()[sessionScopeKey(root,rid)];
    if(!fetched?.length)return active;
    const byId=new Map<string,CanvasSummary>();
    for(const item of fetched)byId.set(item.id,item);
    for(const item of active)byId.set(item.id,item);
    return sortCanvases([...byId.values()]);
  }

  async function list(includeArchived=false):Promise<CanvasSummary[]>{
    const root=deps.activeRepo(),rid=deps.requirement();
    if(disposed || deps.isClosed() || !root || !rid || deps.disconnected())return canvasesForSession(includeArchived);
    const ctrl=trackController();
    listLoading.set(true);
    try{
      const res=await deps.request<CanvasListResponse>(
        CANVAS_ROUTES.list,
        {root,requirement:rid,includeArchived},
        {signal:ctrl.signal}
      );
      if(disposed || deps.isClosed())return EMPTY_CANVASES;
      const items=Array.isArray(res?.canvases)?sortCanvases(res.canvases):[];
      batch(()=>{
        if(includeArchived){
          archivedLists.set({...untracked(archivedLists),[sessionScopeKey(root,rid)]:items});
        }
        const activeOnly=items.filter(item=>!item.archived);
        deps.patchStoredSnapshot(root,snap=>{
          const others=(snap.canvases??[]).filter(item=>item.requirement!==rid);
          return {...snap,canvases:[...others,...activeOnly]};
        });
        lastError.set('');
      });
      return items;
    }catch(e){
      if(!isAbortError(e) && !disposed){
        lastError.set(formatAccessError(e,'加载画布列表失败'));
      }
      return canvasesForSession(includeArchived);
    }finally{
      releaseController(ctrl);
      if(!disposed)listLoading.set(false);
    }
  }

  function getDetail(canvasId:string,version:number,theme?:CanvasTheme):CanvasDetail|undefined{
    const root=deps.activeRepo(),rid=deps.requirement();
    if(!root || !rid || !canvasId)return undefined;
    const exact=detailCache()[detailCacheKey(root,rid,canvasId,version,theme)];
    if(exact)return exact;
    if(theme)return detailCache()[detailCacheKey(root,rid,canvasId,version,undefined)];
    return undefined;
  }

  function isDetailLoading(canvasId:string,version:number,theme?:CanvasTheme):boolean{
    const root=deps.activeRepo(),rid=deps.requirement();
    if(!root || !rid || !canvasId)return false;
    return !!loadingKeys()[detailCacheKey(root,rid,canvasId,version,theme)];
  }

  function detailError(canvasId:string,version:number,theme?:CanvasTheme):string{
    const root=deps.activeRepo(),rid=deps.requirement();
    if(!root || !rid || !canvasId)return '';
    return detailErrors()[detailCacheKey(root,rid,canvasId,version,theme)]??'';
  }

  async function loadDetail(
    canvasId:string,
    options?:{version?:number;theme?:CanvasTheme;force?:boolean}
  ):Promise<CanvasDetail|null>{
    const root=deps.activeRepo(),rid=deps.requirement();
    if(disposed || deps.isClosed() || !root || !rid || !canvasId)return null;
    const summary=canvasesForSession(true).find(item=>item.id===canvasId);
    const targetVersion=options?.version??summary?.currentVersion??0;
    const theme=options?.theme;
    const key=detailCacheKey(root,rid,canvasId,targetVersion,theme);
    if(!options?.force){
      const cached=untracked(detailCache)[key];
      if(cached)return cached;
      const pendingReq=inFlight.get(key);
      if(pendingReq)return pendingReq;
    }
    if(deps.disconnected())return untracked(detailCache)[key]??null;

    const ctrl=trackController();
    loadingKeys.set({...untracked(loadingKeys),[key]:true});
    const run=(async()=>{
      try{
        const detail=await deps.request<CanvasDetail>(
          CANVAS_ROUTES.get,
          {
            root,
            requirement:rid,
            canvasId,
            ...(options?.version!==undefined?{version:options.version}:{}),
            ...(theme?{theme}:{})
          },
          {signal:ctrl.signal}
        );
        if(disposed || deps.isClosed() || !detail)return null;
        const resolvedKey=detailCacheKey(root,rid,detail.id,detail.version,theme);
        batch(()=>{
          putDetail(resolvedKey,detail);
          if(resolvedKey!==key)putDetail(key,detail);
          const nextErrs={...untracked(detailErrors)};
          delete nextErrs[key];
          delete nextErrs[resolvedKey];
          detailErrors.set(nextErrs);
        });
        return detail;
      }catch(e){
        if(!isAbortError(e) && !disposed){
          const msg=formatAccessError(e,'读取画布内容失败');
          detailErrors.set({...untracked(detailErrors),[key]:msg});
        }
        return null;
      }finally{
        releaseController(ctrl);
        inFlight.delete(key);
        if(!disposed){
          const nextLoading={...untracked(loadingKeys)};
          delete nextLoading[key];
          loadingKeys.set(nextLoading);
        }
      }
    })();
    inFlight.set(key,run);
    return run;
  }

  async function save(input:CanvasSaveInput):Promise<CanvasDetail|null>{
    const root=deps.activeRepo(),rid=deps.requirement();
    if(disposed || deps.isClosed() || !root || !rid || deps.disconnected())return null;
    const ctrl=trackController();
    saving.set(true);
    lastError.set('');
    try{
      const detail=await deps.request<CanvasDetail>(
        CANVAS_ROUTES.save,
        {root,requirement:rid,...input},
        {signal:ctrl.signal}
      );
      if(disposed || deps.isClosed() || !detail)return null;
      const summary=toSummary(detail);
      batch(()=>{
        putDetail(detailCacheKey(root,rid,detail.id,detail.version,undefined),detail);
        putDetail(detailCacheKey(root,rid,detail.id,detail.version,'light'),detail);
        putDetail(detailCacheKey(root,rid,detail.id,detail.version,'dark'),detail);
        patchCanvasSummaryInSnapshot(root,summary);
        const scope=sessionScopeKey(root,rid);
        const archived=untracked(archivedLists)[scope];
        if(archived){
          const next=archived.filter(item=>item.id!==summary.id);
          next.push(summary);
          archivedLists.set({...untracked(archivedLists),[scope]:sortCanvases(next)});
        }
      });
      void deps.refresh(root).catch(()=>{});
      return detail;
    }catch(e){
      if(!isAbortError(e) && !disposed){
        const msg=formatAccessError(e,'保存画布失败');
        lastError.set(msg);
        deps.notify?.(msg,'danger');
      }
      return null;
    }finally{
      releaseController(ctrl);
      if(!disposed)saving.set(false);
    }
  }

  async function patch(input:CanvasPatchInput):Promise<CanvasPatchResponse|null>{
    const root=deps.activeRepo(),rid=deps.requirement();
    if(disposed || deps.isClosed() || !root || !rid || deps.disconnected())return null;
    const ctrl=trackController();
    saving.set(true);
    lastError.set('');
    try{
      const patched=await deps.request<CanvasPatchResponse>(
        CANVAS_ROUTES.patch,
        {root,requirement:rid,...input},
        {signal:ctrl.signal}
      );
      if(disposed || deps.isClosed() || !patched)return null;
      const detail=toDetail(patched);
      const summary=toSummary(detail);
      batch(()=>{
        putDetail(detailCacheKey(root,rid,detail.id,detail.version,undefined),detail);
        putDetail(detailCacheKey(root,rid,detail.id,detail.version,'light'),detail);
        putDetail(detailCacheKey(root,rid,detail.id,detail.version,'dark'),detail);
        patchCanvasSummaryInSnapshot(root,summary);
        const scope=sessionScopeKey(root,rid);
        const archived=untracked(archivedLists)[scope];
        if(archived){
          const next=archived.filter(item=>item.id!==summary.id);
          next.push(summary);
          archivedLists.set({...untracked(archivedLists),[scope]:sortCanvases(next)});
        }
      });
      void deps.refresh(root).catch(()=>{});
      return patched;
    }catch(e){
      if(!isAbortError(e) && !disposed){
        const msg=formatAccessError(e,'更新画布补丁失败');
        lastError.set(msg);
        deps.notify?.(msg,'danger');
      }
      return null;
    }finally{
      releaseController(ctrl);
      if(!disposed)saving.set(false);
    }
  }

  function inlineEditSlotKey(root:string,requirement:string,canvasId:string):string{
    return `${root}\0${requirement}\0${canvasId}`;
  }

  async function inlineEdit(input:CanvasInlineEditInput):Promise<CanvasInlineEditResponse|null>{
    const root=deps.activeRepo(),rid=deps.requirement();
    if(disposed || deps.isClosed() || !root || !rid || !input.canvasId || deps.disconnected())return null;
    const slotKey=inlineEditSlotKey(root,rid,input.canvasId);
    const prev=inlineEditControllers.get(slotKey);
    if(prev){
      prev.ctrl.abort();
      inlineEditControllers.delete(slotKey);
    }
    const requestId=input.requestId?.trim() || `inline-edit-${Date.now()}-${++inlineEditSeq}`;
    const ctrl=trackController();
    const entry:ActiveInlineEdit={ctrl,root,requirement:rid,canvasId:input.canvasId,requestId};
    inlineEditControllers.set(slotKey,entry);
    inlineEditing.set(true);
    lastError.set('');
    try{
      const res=await deps.request<CanvasInlineEditResponse>(
        CANVAS_ROUTES.inlineEdit,
        {root,requirement:rid,...input,requestId},
        {signal:ctrl.signal}
      );
      if(disposed || deps.isClosed() || ctrl.signal.aborted)return null;
      return res??null;
    }catch(e){
      if(!ctrl.signal.aborted && !isInlineEditCancelledError(e) && !disposed){
        const msg=formatAccessError(e,'AI 改写失败');
        lastError.set(msg);
        deps.notify?.(msg,'danger');
      }
      return null;
    }finally{
      releaseController(ctrl);
      if(inlineEditControllers.get(slotKey)===entry){
        inlineEditControllers.delete(slotKey);
      }
      if(!disposed)inlineEditing.set(inlineEditControllers.size>0);
    }
  }

  async function cancelInlineEdit(canvasId?:string,requestId?:string):Promise<boolean>{
    const root=deps.activeRepo(),rid=deps.requirement();
    const normalizedCanvasId=canvasId?.trim() || undefined;
    const normalizedRequestId=requestId?.trim() || undefined;
    const matched:ActiveInlineEdit[]=[];

    for(const [k,active] of inlineEditControllers.entries()){
      if(normalizedCanvasId && active.canvasId!==normalizedCanvasId)continue;
      if(normalizedRequestId && active.requestId!==normalizedRequestId)continue;
      if(!normalizedCanvasId && !normalizedRequestId){
        if(root && active.root!==root)continue;
        if(rid && active.requirement!==rid)continue;
      }
      active.ctrl.abort();
      inlineEditControllers.delete(k);
      matched.push(active);
    }
    const abortedLocal=matched.length>0;
    if(!disposed)inlineEditing.set(inlineEditControllers.size>0);

    if(disposed || deps.isClosed() || deps.disconnected())return abortedLocal;

    if(matched.length>0){
      const results=await Promise.all(matched.map(async item=>{
        try{
          const res=await deps.request<CanvasInlineEditCancelResponse>(CANVAS_ROUTES.inlineEditCancel,{
            root:item.root,
            requirement:item.requirement,
            canvasId:item.canvasId,
            requestId:item.requestId
          });
          return !!res?.cancelled;
        }catch{
          return false;
        }
      }));
      return results.some(Boolean) || abortedLocal;
    }

    if(!root || !rid)return false;
    const payload:CanvasInlineEditCancelRequest={
      root,
      requirement:rid,
      ...(normalizedCanvasId?{canvasId:normalizedCanvasId}:{}),
      ...(normalizedRequestId?{requestId:normalizedRequestId}:{})
    };
    try{
      const res=await deps.request<CanvasInlineEditCancelResponse>(
        CANVAS_ROUTES.inlineEditCancel,
        payload
      );
      return !!res?.cancelled;
    }catch{
      return false;
    }
  }

  async function runAction(
    canvasId:string,
    action:CanvasActionKind,
    version?:number
  ):Promise<CanvasSummary|null>{
    const root=deps.activeRepo(),rid=deps.requirement();
    if(disposed || deps.isClosed() || !root || !rid || !canvasId || deps.disconnected())return null;
    const ctrl=trackController();
    acting.set(true);
    lastError.set('');
    try{
      const res=await deps.request<CanvasActionResponse>(
        CANVAS_ROUTES.action,
        {root,requirement:rid,canvasId,action,...(version!==undefined?{version}:{})},
        {signal:ctrl.signal}
      );
      if(disposed || deps.isClosed())return null;
      const updated=res?.canvas??null;
      batch(()=>{
        if(action==='delete' || action==='restore_version'){
          removeCanvasFromCache(root,rid,canvasId);
        }
        patchCanvasSummaryInSnapshot(root,action==='delete'?null:updated,canvasId);
        const scope=sessionScopeKey(root,rid);
        const archived=untracked(archivedLists)[scope];
        if(archived){
          const next=archived.filter(item=>item.id!==canvasId);
          if(action!=='delete' && updated)next.push(updated);
          archivedLists.set({...untracked(archivedLists),[scope]:sortCanvases(next)});
        }
      });
      void deps.refresh(root).catch(()=>{});
      return updated;
    }catch(e){
      if(!isAbortError(e) && !disposed){
        const msg=formatAccessError(e,'操作画布失败');
        lastError.set(msg);
        deps.notify?.(msg,'danger');
      }
      return null;
    }finally{
      releaseController(ctrl);
      if(!disposed)acting.set(false);
    }
  }

  async function cacheMermaidSvg(
    canvasId:string,
    version:number,
    theme:CanvasTheme,
    svg:string
  ):Promise<string|null>{
    const root=deps.activeRepo(),rid=deps.requirement();
    if(disposed || deps.isClosed() || !root || !rid || !canvasId || !svg.trim() || deps.disconnected())return null;
    const ctrl=trackController();
    try{
      const res=await deps.request<CanvasCacheSvgResponse>(
        CANVAS_ROUTES.cacheSvg,
        {root,requirement:rid,canvasId,version,theme,svg},
        {signal:ctrl.signal}
      );
      if(disposed || deps.isClosed())return null;
      const cleanSvg=res?.svg??svg;
      const key=detailCacheKey(root,rid,canvasId,version,theme);
      const existing=untracked(detailCache)[key]??untracked(detailCache)[detailCacheKey(root,rid,canvasId,version,undefined)];
      if(existing){
        putDetail(key,{...existing,renderedSvg:cleanSvg});
      }
      return cleanSvg;
    }catch{
      return null;
    }finally{
      releaseController(ctrl);
    }
  }

  async function exportToRepo(input:CanvasExportRepoInput):Promise<CanvasExportRepoResult>{
    const root=deps.activeRepo(),rid=deps.requirement();
    const relativePath=input.relativePath.trim();
    if(disposed || deps.isClosed() || !root || !rid || !input.canvasId || !relativePath || deps.disconnected()){
      return {status:'cancelled'};
    }
    const ctrl=trackController();
    exporting.set(true);
    lastError.set('');
    try{
      const response=await deps.request<CanvasExportRepoResponse>(
        CANVAS_ROUTES.exportRepo,
        {
          root,
          requirement:rid,
          canvasId:input.canvasId,
          ...(input.version!==undefined?{version:input.version}:{}),
          relativePath,
          ...(input.overwrite!==undefined?{overwrite:input.overwrite}:{})
        },
        {signal:ctrl.signal}
      );
      if(disposed || deps.isClosed() || !response)return {status:'cancelled'};
      void deps.refresh(root).catch(()=>{});
      return {status:'exported',response};
    }catch(e){
      if(isAbortError(e) || disposed)return {status:'cancelled'};
      if(isExportExistsError(e)){
        const raw=formatAccessError(e,'目标文件已存在');
        const message=raw.replace(/^ERR_CANVAS_EXPORT_EXISTS:\s*/,'').trim() || '目标文件已存在';
        return {status:'exists',message};
      }
      const msg=formatAccessError(e,'写入仓库文件失败');
      lastError.set(msg);
      deps.notify?.(msg,'danger');
      return {status:'error',message:msg};
    }finally{
      releaseController(ctrl);
      if(!disposed)exporting.set(false);
    }
  }

  function clear(){
    const activeInlineEdits=[...inlineEditControllers.values()];
    inlineEditControllers.clear();
    for(const ctrl of controllers)ctrl.abort();
    controllers.clear();
    if(!deps.disconnected()){
      for(const item of activeInlineEdits){
        void deps.request<CanvasInlineEditCancelResponse>(CANVAS_ROUTES.inlineEditCancel,{
          root:item.root,
          requirement:item.requirement,
          canvasId:item.canvasId,
          requestId:item.requestId
        }).catch(()=>{});
      }
    }
    inFlight.clear();
    detailOrder.length=0;
    batch(()=>{
      detailCache.set({});
      archivedLists.set({});
      loadingKeys.set({});
      detailErrors.set({});
      exporting.set(false);
      inlineEditing.set(false);
      lastError.set('');
    });
  }

  function dispose(){
    if(disposed)return;
    disposed=true;
    clear();
  }
  cleanup(dispose);

  return {
    snapshotCanvases,
    canvasesForSession,
    list,
    getDetail,
    isDetailLoading,
    detailError,
    loadDetail,
    save,
    patch,
    inlineEdit,
    cancelInlineEdit,
    runAction,
    cacheMermaidSvg,
    exportToRepo,
    listLoading,
    saving,
    acting,
    exporting,
    inlineEditing,
    lastError,
    clear,
    dispose
  };
}

export type CanvasStore=ReturnType<typeof createCanvasStore>;
