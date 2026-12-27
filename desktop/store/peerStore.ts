import {batch,cleanup,computed,Picker,signal,Storage,untracked} from 'nsh';
import {
  ATTACHMENT_MAX_FILE_BYTES,ATTACHMENT_MAX_MEDIA_FILE_BYTES,attachmentQuotaErrorMessage,base64ToBytes,
  bytesToBase64,canonicalRepoFilePath,checkAttachmentBatchQuota,formatMobileUploadPath,isImageFilename,
  isReusableRepoFile,mediaKindFor,mediaMimeForFilename,mobileUploadHandle,mobileUploadPrefix,
  remainingAttachmentSlots,repoFilePrefix,sniffImageFormat
} from '../../shared/chat';
import type {
  HandoffTargetOptions,HandoffTransferResponse,PeerLinkMode,PeerRole,PeersListResponse,RemotePeerSummary
} from '../../shared/remote-protocol';
import {formatAccessError,RequestRejected,type RequestFn,type RequestOptions} from '../../shared/request';
import {
  getNativeFederationSnapshotStore,
  type NativeFederatedSessionSearchHit,
  type NativeFederationMachineScope,
  type NativeFederationSearchMachine,
  type NativeFederationSnapshotStore,
  type NativeRepoSnapshotSummary
} from '../../shared/nativeEngines';
import type {TerminalStreamEvent} from '../../shared/terminal';
import {
  canonicalAttachmentPath,
  createRepoStore,
  getSessionBoardAttention,
  repoBasename,
  type RepoFederationBindings,
  type RepoSnapshot,
  type RepoStore,
  type StoreConfirmFn,
  type StoreNoticeTone,
  type StoreNotifyFn
} from './repoStore';

export type CrossPcAttentionBadge='待确认计划'|'待回答'|'待审查合并'|'需处理'|'Watchdog 暂停'|'公告板 @你'|'等待你回应';

export type CrossPcAttentionItem={
  key:string;
  pcId:string;
  pcName:string;
  isLocal:boolean;
  root:string;
  repoName:string;
  requirementId:string;
  title:string;
  badge:CrossPcAttentionBadge;
  tone:StoreNoticeTone;
};

export type HandoffDialogState={
  mode:'transfer'|'patch';
  sourcePcId:string;
  root:string;
  requirement:string;
  candidate?:string|null;
};

function normalizePeerItem(raw:Partial<RemotePeerSummary>):RemotePeerSummary|null{
  const pcId=raw.pcId?.trim();
  if(!pcId)return null;
  const online=raw.online??(raw.linkMode!=='offline');
  const linkMode:PeerLinkMode=online?(raw.linkMode==='direct'?'direct':'relay'):'offline';
  const role:PeerRole='owner';
  return {
    ...raw,
    pcId,
    name:raw.name?.trim() || pcId,
    role,
    linkMode,
    online,
    activeJobs:raw.activeJobs??0
  };
}

function scopedPeerStorage(pcId:string,base:Pick<typeof Storage,'getItem'|'setItem'|'removeItem'>=Storage):Pick<typeof Storage,'getItem'|'setItem'|'removeItem'>{
  const prefix='peer-repo/'+pcId+'/';
  return {
    getItem:key=>base.getItem(prefix+key),
    setItem:(key,val)=>base.setItem(prefix+key,val),
    removeItem:key=>base.removeItem(prefix+key)
  };
}

const defaultPreviewMaxDimension=240;
// Matches Rust's 256 KiB thumbnail byte cap (~350 KiB base64 + data URL header).
const maxInlinePreviewUrlChars=384*1024;

function remoteUploadHandle(filePath:string):string{
  if(!filePath.startsWith(mobileUploadPrefix))return filePath;
  const handle=mobileUploadHandle(filePath);
  if(handle)return handle;
  throw new RequestRejected('远端附件已失效，请重新选择文件');
}

function sniffBase64Header(b64:string,fallbackName:string,fallbackMime:string):{name:string;mime:string}{
  if(!b64)return {name:fallbackName,mime:fallbackMime};
  try{
    return sniffImageFormat(base64ToBytes(b64.slice(0,64)),fallbackName);
  }catch{
    return {name:fallbackName,mime:fallbackMime};
  }
}

function stripTerminalPeerId(event:TerminalStreamEvent):TerminalStreamEvent{
  switch(event.kind){
    case 'output':
      return {kind:'output',root:event.root,generation:event.generation,startOffset:event.startOffset,cursor:event.cursor,data:event.data};
    case 'state':
      return {
        kind:'state',
        root:event.root,
        generation:event.generation,
        status:event.status,
        exitCode:event.exitCode,
        shell:event.shell,
        cols:event.cols,
        rows:event.rows,
        activeClientId:event.activeClientId,
        ...(event.interacted!==undefined?{interacted:event.interacted}:{})
      };
    case 'closed':
      return {kind:'closed',root:event.root,generation:event.generation};
    case 'resync':
      return {kind:'resync',root:event.root,generation:event.generation};
  }
}

export function createScopedPeerRequest(peerId:string,baseRequest:RequestFn):RequestFn{
  const buildThumbnail=async (
    bytes:Uint8Array,
    maxDimension:number,
    options?:RequestOptions
  )=>{
    if(!baseRequest.imageThumbnail || !bytes.length)return null;
    try{
      return await baseRequest.imageThumbnail(bytes,maxDimension>0?maxDimension:defaultPreviewMaxDimension,options);
    }catch(err){
      if(options?.signal?.aborted)throw err;
      return null;
    }
  };

  const uploadBytes=async <T={handle:string}>(
    route:string,
    meta:{name:string;mime:string;[key:string]:unknown},
    bytes:Uint8Array,
    options?:RequestOptions
  ):Promise<T>=>{
    if(baseRequest.peerUpload){
      return baseRequest.peerUpload<T>(peerId,route,meta,bytes,options);
    }
    return baseRequest<T>('/peers/rpc',{peerId,route,body:{...meta,data:bytesToBase64(bytes)}},options);
  };

  const uploadBase64Attachment=async (
    data:string,
    fallbackName:string,
    fallbackMime:string,
    options?:RequestOptions
  )=>{
    const detected=sniffBase64Header(data,fallbackName,fallbackMime);
    const uploaded=await baseRequest<{handle:string}>('/peers/rpc',{
      peerId,
      route:'/attachments/upload',
      body:{name:detected.name,mime:detected.mime,data}
    },options);
    const path=formatMobileUploadPath(uploaded.handle,Math.floor(data.length*0.75),detected.name);
    return {path,name:detected.name,mime:detected.mime};
  };

  const fn:RequestFn=async <T>(route:string,body:object,options?:RequestOptions)=>{
    options?.signal?.throwIfAborted();
    if(route==='/open-local-path'){
      throw new RequestRejected('本地路径仅支持在主机桌面端打开');
    }
    if(route==='/pick' || route==='/reveal' || route==='/projects/remove'){
      throw new RequestRejected('此操作仅限目标 PC 本机执行');
    }
    if(route==='/projects/migrate'){
      return baseRequest<T>('/peers/rpc',{peerId,route:'/projects',body:{}},options);
    }
    if(route==='/attachments/pick'){
      const attached=(body as {attached?:string[]}).attached??[];
      const remaining=remainingAttachmentSlots(attached);
      if(remaining<=0)throw new RequestRejected(attachmentQuotaErrorMessage('count'));
      const picked=await Picker.pickFiles({multiple:true,limit:remaining,maxSize:ATTACHMENT_MAX_MEDIA_FILE_BYTES});
      options?.signal?.throwIfAborted();
      const files:NonNullable<(typeof picked)[number]['file']>[]=[];
      for(const item of picked){
        if(!item)continue;
        if(!item.file){
          const isMedia=mediaKindFor(item.name,item.type)!==null;
          throw new RequestRejected(attachmentQuotaErrorMessage(isMedia?'media_file_size':'file_size'));
        }
        files.push(item.file);
      }
      const quotaError=checkAttachmentBatchQuota(
        attached,
        files.map(file=>({size:file.size,name:file.name,mime:file.type}))
      );
      if(quotaError)throw new RequestRejected(attachmentQuotaErrorMessage(quotaError));
      const paths:string[]=[];
      const previews:Record<string,string>={};
      for(let idx=0;idx<files.length;idx++){
        const file=files[idx];
        options?.onUploadProgress?.(idx+1,files.length);
        const bytes=new Uint8Array(await file.arrayBuffer());
        options?.signal?.throwIfAborted();
        const mime=file.type || mediaMimeForFilename(file.name) || (isImageFilename(file.name)?'image/png':'text/plain');
        const isImage=(mime.startsWith('image/') || isImageFilename(file.name)) && bytes.length>0;
        const [uploaded,thumb]=await Promise.all([
          uploadBytes<{handle:string}>('/attachments/upload',{name:file.name,mime},bytes,options),
          isImage?buildThumbnail(bytes,defaultPreviewMaxDimension,options):Promise.resolve(null)
        ]);
        const uploadedPath=formatMobileUploadPath(uploaded.handle,file.size,file.name);
        paths.push(uploadedPath);
        if(thumb?.dataUrl)previews[uploadedPath]=thumb.dataUrl;
      }
      return (Object.keys(previews).length?{paths,previews}:{paths}) as T;
    }
    if(route==='/attachments/upload-local-paths'){
      const {paths=[]}=body as {paths?:string[]};
      return baseRequest<T>('/peers/upload-paths',{peerId,paths},options);
    }
    if(route==='/attachments/paste-clipboard'){
      const reqMaxDim=(body as {maxDimension?:number}).maxDimension;
      const clipBody={...body,maxDimension:reqMaxDim && reqMaxDim>0?reqMaxDim:defaultPreviewMaxDimension};
      const clip=await baseRequest<{found:boolean;path?:string;name?:string;mime?:string;dataUrl?:string}>('/attachments/paste-clipboard',clipBody,options);
      if(!clip?.found)return {found:false} as T;
      const boundedPreview=clip.dataUrl && clip.dataUrl.length<=maxInlinePreviewUrlChars?clip.dataUrl:'';
      if(clip.path){
        try{
          const uploaded=await baseRequest<{files:Array<{path:string;name:string;mime:string;dataUrl?:string}>}>('/peers/upload-paths',{peerId,paths:[clip.path]},options);
          const first=uploaded?.files?.[0];
          if(first){
            return {found:true,path:first.path,name:first.name,mime:first.mime,dataUrl:boundedPreview} as T;
          }
        }catch(err){
          if(!clip.dataUrl?.includes(';base64,'))throw err;
        }
      }
      if(clip.dataUrl?.includes(';base64,')){
        const b64=clip.dataUrl.slice(clip.dataUrl.indexOf(';base64,')+8);
        const uploaded=await uploadBase64Attachment(b64,clip.name || 'screenshot.png',clip.mime || 'image/png',options);
        return {found:true,...uploaded,dataUrl:boundedPreview} as T;
      }
      return {found:false} as T;
    }
    let nextBody:object=body;
    if(route==='/attachments/cancel'){
      const pathValue=(body as {path?:string;handle?:string}).path;
      if(pathValue?.startsWith(repoFilePrefix))return {} as T;
      if(pathValue)nextBody={handle:remoteUploadHandle(pathValue)};
    }else if(route==='/attachments/preview'){
      const {path:pathValue,maxDimension,binary,root,requirement}=body as {
        path?:string;maxDimension?:number;binary?:boolean;root?:string;requirement?:string;
      };
      const scope={
        ...(maxDimension!==undefined?{maxDimension}:{}),
        ...(binary!==undefined?{binary}:{}),
        ...(root?{root}:{}),
        ...(requirement?{requirement}:{})
      };
      if(pathValue?.startsWith(mobileUploadPrefix)){
        nextBody={handle:remoteUploadHandle(pathValue),...scope};
      }else if(pathValue?.startsWith(repoFilePrefix)){
        nextBody={path:canonicalRepoFilePath(pathValue),...scope};
      }else if(pathValue){
        nextBody={path:canonicalAttachmentPath(pathValue),...scope};
      }
    }else if(route==='/attachments/media'){
      const {path:pathValue,handle,binary,root,requirement}=body as {
        path?:string;handle?:string;binary?:boolean;root?:string;requirement?:string;
      };
      const scope={
        binary:binary??true,
        ...(root?{root}:{}),
        ...(requirement?{requirement}:{})
      };
      if(handle){
        nextBody={handle,...scope};
      }else if(pathValue?.startsWith(mobileUploadPrefix)){
        nextBody={handle:remoteUploadHandle(pathValue),...scope};
      }else if(pathValue?.startsWith(repoFilePrefix)){
        nextBody={path:canonicalRepoFilePath(pathValue),...scope};
      }else if(pathValue){
        nextBody={path:canonicalAttachmentPath(pathValue),...scope};
      }
    }else if(route==='/coordinator'){
      const fields=body as {attachments?:string[]};
      if(fields.attachments?.length){
        const resolvedHandles:string[]=[];
        const rawLocalPaths:string[]=[];
        for(const p of fields.attachments){
          if(p.startsWith(mobileUploadPrefix))resolvedHandles.push(remoteUploadHandle(p));
          else if(isReusableRepoFile(p))resolvedHandles.push(canonicalRepoFilePath(p));
          else if(p.startsWith(repoFilePrefix))throw new RequestRejected('仓库附件标识无效');
          else rawLocalPaths.push(p);
        }
        if(rawLocalPaths.length){
          const uploaded=await baseRequest<{files:Array<{handle?:string;path:string}>}>('/peers/upload-paths',{peerId,paths:rawLocalPaths},options);
          for(const item of uploaded?.files??[]){
            resolvedHandles.push(item.handle || remoteUploadHandle(item.path));
          }
        }
        nextBody={...body,attachments:resolvedHandles};
      }
    }else if(route==='/attachments/paste'){
      const {name='screenshot.png',data='',mime='image/png'}=body as {name?:string;data?:string;mime?:string};
      return await uploadBase64Attachment(data,name,mime,options) as T;
    }
    return baseRequest<T>('/peers/rpc',{peerId,route,body:nextBody},options);
  };
  const prefix='peer:'+peerId+':';
  if(baseRequest.subscribe){
    fn.subscribe=listener=>baseRequest.subscribe!(topic=>{
      if(topic.startsWith(prefix))listener(topic.slice(prefix.length)||'*');
    });
  }
  if(baseRequest.subscribeTerminal){
    fn.subscribeTerminal=listener=>baseRequest.subscribeTerminal!(event=>{
      const isGlobalResync=event.kind==='resync' && event.root==='*' && !event.peerId;
      if(event.peerId!==peerId && !isGlobalResync)return;
      listener(stripTerminalPeerId(event));
    });
  }
  if(baseRequest.imageThumbnail){
    fn.imageThumbnail=baseRequest.imageThumbnail;
  }
  fn.pasteImage=async (bytes,maxDimension=0,options)=>{
    options?.signal?.throwIfAborted();
    if(bytes.length>ATTACHMENT_MAX_FILE_BYTES)throw new RequestRejected('粘贴图片超过 8 MB 上限，请压缩后重试');
    const thumb=await buildThumbnail(bytes,maxDimension,options);
    const {name,mime}=thumb?.name && thumb?.mime
      ? {name:thumb.name,mime:thumb.mime}
      : sniffImageFormat(bytes,'screenshot.png');
    const uploaded=await uploadBytes<{handle:string}>('/attachments/upload',{name,mime},bytes,options);
    const path=formatMobileUploadPath(uploaded.handle,bytes.length,name);
    return {path,name,mime,...(thumb?.dataUrl?{dataUrl:thumb.dataUrl}:{})};
  };
  return fn;
}

export function createPeerStore(options:{
  localRepo:RepoStore;
  request:RequestFn;
  peerRequestFactory?:(peerId:string,baseRequest:RequestFn)=>RequestFn;
  storage?:Pick<typeof Storage,'getItem'|'setItem'|'removeItem'>;
  canDock?:()=>boolean;
  onActivate?:()=>void;
  pollIntervalMs?:number;
  notify?:StoreNotifyFn;
  confirm?:StoreConfirmFn;
}){
  const {localRepo,request}=options;
  const makePeerReq=options.peerRequestFactory??createScopedPeerRequest;
  const baseStorage=options.storage??Storage;

  const peers=signal<RemotePeerSummary[]>([]);
  const selectedMachine=signal<string>('local');
  const expandedMachines=signal<Record<string,boolean>>({local:true});
  const inboxExpanded=signal(true);
  const handoffDialog=signal<HandoffDialogState|null>(null);
  const handoffBusy=signal(false);
  const handoffError=signal('');

  const peerStores=new Map<string,{store:RepoStore;listeners:Set<(topic:string)=>void>}>();
  const storeListSignal=signal<number>(0);
  const snapshotVersion=signal<number>(0);
  const FederationStoreCtor=getNativeFederationSnapshotStore();
  if(!FederationStoreCtor)throw new Error('FederationSnapshotStore 原生模块未注册');
  const snapshotStore:NativeFederationSnapshotStore=new FederationStoreCtor();
  let closed=false;
  let refreshInFlight:Promise<void>|null=null;
  let refreshQueued=false;

  function bumpSnapshotVersion(){
    if(!closed)snapshotVersion.update(n=>n+1);
  }

  function resolvePeerName(pcId:string):string{
    if(!pcId || pcId==='local')return '本机';
    return peers().find(p=>p.pcId===pcId)?.name || pcId;
  }

  const onlineOwnerPeers=computed(()=>peers().filter(p=>p.online));
  const federated=computed(()=>peers().length>0);

  function handoffTargetsFor(sourcePcId:string):Array<{pcId:string;name:string;linkMode:PeerLinkMode}>{
    const out:Array<{pcId:string;name:string;linkMode:PeerLinkMode}>=[];
    if(sourcePcId!=='local'){
      out.push({pcId:'local',name:'本机',linkMode:'direct'});
    }
    for(const p of onlineOwnerPeers()){
      if(p.pcId!==sourcePcId){
        out.push({pcId:p.pcId,name:p.name,linkMode:p.linkMode});
      }
    }
    return out;
  }

  function makeBindings(machineId:string):RepoFederationBindings{
    return {
      isActiveMachine:()=>selectedMachine()===machineId,
      optimisticLock:()=>peers().length>0 || machineId!=='local',
      resolvePeerName,
      canHandoff:()=>handoffTargetsFor(machineId).length>0,
      snapshotStore,
      onSnapshotChange:bumpSnapshotVersion,
      isStoreDisposed:()=>closed,
      onRequestHandoff:(mode:'transfer'|'patch',root:string,requirement:string,candidate?:string|null)=>{
        handoffError.set('');
        handoffDialog.set({mode,sourcePcId:machineId,root,requirement,candidate});
      },
      onJumpToPeer:(targetPcId:string,root:string,requirementId?:string)=>{
        const normalized=targetPcId==='local' || !targetPcId?'local':targetPcId;
        void selectMachineRequirement(normalized,root,requirementId??'');
      },
      onSessionTransferred:()=>{
        void refreshPeers();
      }
    };
  }

  localRepo.bindFederation(makeBindings('local'));

  function ensurePeerStore(peer:RemotePeerSummary):RepoStore{
    if(closed)return localRepo;
    const existing=peerStores.get(peer.pcId);
    if(existing)return existing.store;
    const listeners=new Set<(topic:string)=>void>();
    const rawReq=makePeerReq(peer.pcId,request);
    rawReq.subscribe=cb=>{
      listeners.add(cb);
      return ()=>listeners.delete(cb);
    };
    const store=createRepoStore({
      request:rawReq,
      peerId:peer.pcId,
      offline:()=>{
        const cur=peers().find(x=>x.pcId===peer.pcId);
        return cur ? (!cur.online || cur.linkMode==='offline') : false;
      },
      federation:makeBindings(peer.pcId),
      storage:scopedPeerStorage(peer.pcId,baseStorage),
      onActivate:options.onActivate,
      notify:options.notify,
      confirm:options.confirm
    });
    if(options.canDock)store.setCanDock(options.canDock);
    peerStores.set(peer.pcId,{store,listeners});
    storeListSignal.update(n=>n+1);
    return store;
  }

  function getStore(machineId:string):RepoStore{
    if(!machineId || machineId==='local')return localRepo;
    return peerStores.get(machineId)?.store ?? localRepo;
  }

  const activeStore=computed<RepoStore>(()=>{
    storeListSignal();
    const id=selectedMachine();
    if(id==='local')return localRepo;
    return peerStores.get(id)?.store ?? localRepo;
  });

  function refreshPeers():Promise<void>{
    if(refreshInFlight){
      refreshQueued=true;
      return refreshInFlight;
    }
    refreshInFlight=(async()=>{
      do{
        refreshQueued=false;
        try{
          const raw=await request<PeersListResponse>('/peers/list',{});
          if(closed)return;
          const listRaw=Array.isArray(raw)?raw:(Array.isArray(raw?.peers)?raw.peers:[]);
          const normalized=listRaw.map(normalizePeerItem).filter((x):x is RemotePeerSummary=>x!==null);
          const prevPeers=untracked(peers);
          const previous=new Map(prevPeers.map(p=>[p.pcId,p]));
          const nextIds=new Set(normalized.map(p=>p.pcId));
          const peersChanged=prevPeers.length!==normalized.length || normalized.some((item,i)=>{
            const prev=prevPeers[i];
            if(!prev || prev.pcId!==item.pcId)return true;
            const prevKeys=Object.keys(prev) as Array<keyof RemotePeerSummary>;
            const nextKeys=Object.keys(item) as Array<keyof RemotePeerSummary>;
            if(prevKeys.length!==nextKeys.length)return true;
            for(const key of nextKeys){
              if(prev[key]!==item[key])return true;
            }
            return false;
          });
          batch(()=>{
            if(peersChanged)peers.set(normalized);
            let removedAny=false;
            for(const [pcId,entry] of Array.from(peerStores.entries())){
              if(!nextIds.has(pcId)){
                entry.listeners.clear();
                entry.store.dispose();
                peerStores.delete(pcId);
                snapshotStore.removeMachine(pcId);
                removedAny=true;
              }
            }
            if(removedAny){
              storeListSignal.update(n=>n+1);
              bumpSnapshotVersion();
            }
            const curExpanded=untracked(expandedMachines);
            let nextExpanded:Record<string,boolean>|undefined;
            for(const item of normalized){
              if(!(item.pcId in curExpanded)){
                nextExpanded??={...curExpanded};
                nextExpanded[item.pcId]=true;
              }
              const entry=peerStores.get(item.pcId);
              ensurePeerStore(item);
              const prev=previous.get(item.pcId);
              if(entry && !prev){
                for(const fn of entry.listeners)fn('*');
              }else if(entry && prev?.online && item.online && (prev.connectionId??prev.linkMode)!==(item.connectionId??item.linkMode)){
                for(const fn of entry.listeners)fn('peer-link-changed');
              }
            }
            if(nextExpanded)expandedMachines.set(nextExpanded);
            if(selectedMachine()!=='local' && !nextIds.has(selectedMachine())){
              selectedMachine.set('local');
            }
          });
        }catch{
          // Gracefully ignore when /peers/list is absent in single-PC test mocks or web preview
        }
      }while(refreshQueued && !closed);
    })().finally(()=>{
      refreshInFlight=null;
    });
    return refreshInFlight;
  }

  void refreshPeers();

  const stopCallbacks:Array<()=>void>=[];
  if(request.subscribe){
    stopCallbacks.push(request.subscribe(topic=>{
      if(topic.startsWith('peer:')){
        const rest=topic.slice(5);
        const sep=rest.indexOf(':');
        const pcId=sep>=0?rest.slice(0,sep):rest;
        const sub=sep>=0?(rest.slice(sep+1)||'*'):'*';
        const entry=peerStores.get(pcId);
        if(entry){
          for(const fn of entry.listeners)fn(sub);
        }else{
          void refreshPeers();
        }
        return;
      }
      if(topic==='peers' || topic==='remote' || topic==='*'){
        void refreshPeers();
      }
    }));
  }else if(request.subscribeRemote){
    stopCallbacks.push(request.subscribeRemote(()=>{if(!closed)void refreshPeers();}));
  }

  if((options.pollIntervalMs??15_000)>0){
    const timer=setInterval(()=>{
      if(!closed && untracked(federated))void refreshPeers();
    },options.pollIntervalMs??15_000);
    stopCallbacks.push(()=>clearInterval(timer));
  }

  function dispose(){
    if(closed)return;
    closed=true;
    for(const stop of stopCallbacks)stop();
    stopCallbacks.length=0;
    for(const entry of peerStores.values()){
      entry.listeners.clear();
      entry.store.dispose();
    }
    peerStores.clear();
    snapshotStore.dispose();
  }

  cleanup(dispose);

  function setSelectedMachine(machineId:string){
    const targetId=!machineId || machineId==='local'?'local':machineId;
    selectedMachine.set(targetId);
  }

  function selectLocalMachine(){
    selectedMachine.set('local');
  }

  function toggleMachineExpanded(machineId:string){
    const current=expandedMachines();
    expandedMachines.set({...current,[machineId]:!(current[machineId]??true)});
  }

  async function selectMachineRequirement(machineId:string,root:string,requirementId:string,tokens?:string[]){
    const targetId=!machineId || machineId==='local'?'local':machineId;
    const store=getStore(targetId);
    batch(()=>{
      selectedMachine.set(targetId);
      expandedMachines.set({...expandedMachines(),[targetId]:true});
    });
    if(!root)return;
    if(!store.repos().includes(root)){
      await store.refresh('*').catch(()=>{});
    }
    const targetReq=requirementId || store.snapshots()[root]?.requirements.at(-1)?.id || '';
    await store.selectRequirement(root,targetReq,tokens);
  }

  async function startMachineNewRequirement(machineId:string,root:string){
    const targetId=!machineId || machineId==='local'?'local':machineId;
    const store=getStore(targetId);
    batch(()=>{
      selectedMachine.set(targetId);
      expandedMachines.set({...expandedMachines(),[targetId]:true});
    });
    await store.startNewRequirement(root);
  }

  function machineScopes():NativeFederationMachineScope[]{
    const scopes:NativeFederationMachineScope[]=[
      {pcId:'local',pcName:'本机',isLocal:true,roots:localRepo.repos()}
    ];
    for(const peer of peers()){
      const entry=peerStores.get(peer.pcId);
      if(entry){
        scopes.push({
          pcId:peer.pcId,
          pcName:peer.name,
          isLocal:false,
          roots:entry.store.repos()
        });
      }
    }
    return scopes;
  }

  function machineRunningCount(machineId:string):number{
    const targetId=!machineId || machineId==='local'?'local':machineId;
    const store=getStore(targetId);
    snapshotVersion();
    const running=closed?0:snapshotStore.machineRunningCount(targetId,store.repos());
    if(targetId!=='local'){
      const peerMeta=peers().find(p=>p.pcId===targetId);
      return Math.max(running,peerMeta?.activeJobs??0);
    }
    return running;
  }

  const attentionInbox=computed<CrossPcAttentionItem[]>(()=>{
    storeListSignal();
    snapshotVersion();
    if(closed)return [];
    const scopes=machineScopes();
    const base=snapshotStore.attentionInbox(scopes) as CrossPcAttentionItem[];
    const badgeRank=(badge:CrossPcAttentionBadge)=>
      badge==='需处理' || badge==='Watchdog 暂停'?0
        : badge==='待回答' || badge==='公告板 @你' || badge==='等待你回应'?1
          : badge==='待确认计划'?2:3;
    const byKey=new Map<string,{rank:number;order:number;item:CrossPcAttentionItem}>();
    base.forEach((item,idx)=>{
      byKey.set(item.key,{rank:badgeRank(item.badge),order:idx,item});
    });
    let nextOrder=base.length;
    for(const scope of scopes){
      for(const root of scope.roots){
        const snap=snapshotStore.snapshot(scope.pcId,root) as RepoSnapshot|null;
        if(!snap)continue;
        const repoName=repoBasename(root);
        const posts=snap.boardPosts??[];
        for(const req of snap.requirements){
          const attention=getSessionBoardAttention(req,snap.tasks,posts,snap.messages);
          if(!attention.hasAttention || !attention.tone)continue;
          const badge=attention.badge as CrossPcAttentionBadge;
          const rank=badgeRank(badge);
          const key=scope.pcId+'\0'+root+'\0'+req.id;
          const existing=byKey.get(key);
          if(existing && existing.rank<=rank)continue;
          byKey.set(key,{
            rank,
            order:existing?.order??nextOrder++,
            item:{
              key,
              pcId:scope.pcId,
              pcName:scope.pcName??scope.pcId,
              isLocal:Boolean(scope.isLocal),
              root,
              repoName,
              requirementId:req.id,
              title:req.goal.trim() || '未命名会话',
              badge,
              tone:attention.tone
            }
          });
        }
      }
    }
    return [...byKey.values()]
      .sort((a,b)=>a.rank-b.rank || a.order-b.order)
      .map(entry=>entry.item);
  });

  const repoSummaries=computed<NativeRepoSnapshotSummary[]>(()=>{
    storeListSignal();
    snapshotVersion();
    if(closed)return [];
    return snapshotStore.repoSummaries(machineScopes());
  });

  function searchOfflineSessions(
    machines:NativeFederationSearchMachine[],
    tokens:string[],
    limit:number
  ):NativeFederatedSessionSearchHit[]{
    if(closed)return [];
    return snapshotStore.searchSessions(machines,tokens,limit);
  }

  function openHandoffDialog(state:HandoffDialogState){
    handoffError.set('');
    handoffDialog.set(state);
  }

  function closeHandoffDialog(){
    if(handoffBusy())return;
    handoffError.set('');
    handoffDialog.set(null);
  }

  async function executeHandoff(input:HandoffTargetOptions & {mode:'transfer'|'patch';sourcePcId:string;candidate?:string|null}):Promise<boolean>{
    if(handoffBusy())return false;
    handoffBusy.set(true);
    handoffError.set('');
    try{
      const payload={
        root:input.root,
        requirement:input.requirement,
        targetPcId:input.targetPcId,
        ...(input.remoteRoot?.trim()?{remoteRoot:input.remoteRoot.trim()}:{}),
        ...(input.runVerify?{runVerify:true}:{}),
        ...(input.candidate?{candidate:input.candidate}:{})
      };
      const isPatch=input.mode==='patch';
      const route=isPatch
        ? '/handoff/send-patch'
        : input.sourcePcId==='local'
          ? '/handoff/transfer'
          : '/handoff/remote-trigger';
      const res=await (input.sourcePcId==='local'
        ? request<HandoffTransferResponse>(route,payload)
        : request<HandoffTransferResponse>('/peers/rpc',{peerId:input.sourcePcId,route,body:payload}));
      options.notify?.((isPatch?'补丁已投递至 ':'会话已迁移至 ')+resolvePeerName(input.targetPcId),'success');
      handoffDialog.set(null);
      const sourceStore=getStore(input.sourcePcId);
      const targetStore=getStore(input.targetPcId);
      await Promise.allSettled([
        sourceStore.refresh(input.root),
        targetStore.refresh('*'),
        refreshPeers()
      ]);
      if(input.mode==='transfer'){
        const destRoot=res?.targetRoot || targetStore.repos().find(r=>repoBasename(r)===repoBasename(input.root)) || input.root;
        await selectMachineRequirement(input.targetPcId,destRoot,res?.requirement || input.requirement);
      }
      return true;
    }catch(e){
      handoffError.set(formatAccessError(e));
      return false;
    }finally{
      handoffBusy.set(false);
    }
  }

  return {
    localRepo,
    peers:()=>peers(),
    federated,
    onlineOwnerPeers,
    selectedMachine:()=>selectedMachine(),
    setSelectedMachine,
    selectLocalMachine,
    expandedMachines:()=>expandedMachines(),
    inboxExpanded:()=>inboxExpanded(),
    setInboxExpanded:(v:boolean)=>inboxExpanded.set(v),
    activeStore,
    getStore,
    peerStoreFor:(pcId:string)=>peerStores.get(pcId)?.store,
    resolvePeerName,
    refreshPeers,
    toggleMachineExpanded,
    selectMachineRequirement,
    startMachineNewRequirement,
    machineRunningCount,
    attentionInbox,
    repoSummaries,
    searchOfflineSessions,
    snapshotStore:()=>closed?null:snapshotStore,
    snapshotVersion:()=>snapshotVersion(),
    handoffTargetsFor,
    handoffDialog:()=>handoffDialog(),
    handoffBusy:()=>handoffBusy(),
    handoffError:()=>handoffError(),
    openHandoffDialog,
    closeHandoffDialog,
    executeHandoff,
    dispose
  };
}

export type PeerStore=ReturnType<typeof createPeerStore>;
