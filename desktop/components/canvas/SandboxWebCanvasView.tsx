import {
  batch,cleanup,Clipboard,computed,effect,Image,linkedSignal,platform,signal,Text,untracked,View,WebView,
  type JSX,type WebViewRef
} from 'nsh';
import {
  CANVAS_SANDBOX_HOST,CANVAS_SANDBOX_ORIGIN,SANDBOX_CDN_TIMEOUT_MS,canvasKindLabel,
  formatBridgeAckMessage,formatBridgeContextMessage,formatBridgeStateSyncMessage,formatBridgeThemeMessage,
  parseSandboxPostMessage,sanitizeSvg,supportsMultiFileCanvas,supportsViewportSwitch,
  wrapHtmlSandbox,wrapHtmlSandboxFiles,wrapMermaidSandbox,wrapReactSandbox,wrapReactSandboxFiles,wrapVueSandbox,wrapVueSandboxFiles,
  type BridgeDispatchPlan,type CanvasBridgeAck,type CanvasTheme,type CanvasViewportMode,type CanvasVirtualFile,type SandboxCanvasProps
} from '../../../shared/canvas';
import {bytesToBase64} from '../../../shared/chat';
import {
  Action,AppScroll,AppTab,AppTabs,IconButton,Spinner,Toolbar,
  captionClass,color,createDelayedReveal,hapticSelection,headingClass,layoutSpace,mobileMinimalCardSurface,pushToast,radius,softShadow,space,tabular,typeClass
} from '../../../shared/ui';

export type SandboxWebCanvasViewProps=SandboxCanvasProps & {
  bottomInset?:number;
  mobileStage?:boolean;
  contextJson?:string|null;
  stateSyncJson?:string|null;
  onEvaluateBridgeMessage?:(raw:string)=>BridgeDispatchPlan;
  onBridgeDispatch?:(plan:BridgeDispatchPlan,reply:(ackJson:string)=>void)=>Promise<void>|void;
  onRawBridgeMessage?:(raw:string,reply:(ackJson:string)=>void)=>void;
  onExportSvg?:(svg:string)=>void;
  onViewportChange?:(viewport:CanvasViewportMode)=>void;
  onReload?:()=>void;
  hideToolbar?:boolean;
};

const utf8Encoder=new TextEncoder();
const CANVAS_SANDBOX_ALLOWED_HOSTS=[CANVAS_SANDBOX_HOST];
const MOBILE_VIEWPORT_WIDTH=390;
const MIN_ZOOM=0.5;
const MAX_ZOOM=2.5;
const ZOOM_STEP=0.25;

let cachedWebViewAvailable:boolean|null=null;
let inflightAvailability:Promise<boolean>|null=null;

function probeWebViewAvailable():Promise<boolean>{
  if(cachedWebViewAvailable!==null)return Promise.resolve(cachedWebViewAvailable);
  if(!inflightAvailability){
    inflightAvailability=WebView.available()
      .then(ok=>{
        cachedWebViewAvailable=!!ok;
        return cachedWebViewAvailable;
      })
      .catch(()=>{
        cachedWebViewAvailable=false;
        return false;
      });
  }
  return inflightAvailability;
}

function svgToDataUrl(svg:string):string{
  return 'data:image/svg+xml;base64,'+bytesToBase64(utf8Encoder.encode(svg));
}

function parseSvgIntrinsicSize(svg:string):{width:number;height:number}{
  const head=svg.slice(0,512);
  const vb=head.match(/\bviewBox\s*=\s*["']\s*[-\d.]+\s+[-\d.]+\s+([\d.]+)\s+([\d.]+)\s*["']/i);
  if(vb){
    const w=Number(vb[1]),h=Number(vb[2]);
    if(Number.isFinite(w) && Number.isFinite(h) && w>0 && h>0){
      return {width:Math.min(2400,Math.max(120,Math.round(w))),height:Math.min(2400,Math.max(80,Math.round(h)))};
    }
  }
  const wm=head.match(/\bwidth\s*=\s*["']\s*([\d.]+)/i);
  const hm=head.match(/\bheight\s*=\s*["']\s*([\d.]+)/i);
  const w=wm?Number(wm[1]):Number.NaN;
  const h=hm?Number(hm[1]):Number.NaN;
  if(Number.isFinite(w) && Number.isFinite(h) && w>0 && h>0){
    return {width:Math.min(2400,Math.max(120,Math.round(w))),height:Math.min(2400,Math.max(80,Math.round(h)))};
  }
  return {width:680,height:420};
}

function formatWebViewErrorMessage(e:{message?:string;code?:string}):string{
  if(e.code==='ERR_FEATURE_UNAVAILABLE_ON_PLATFORM'){
    return '当前平台不支持内置 WebView 沙箱预览，请切换至源码视图查看。';
  }
  if(e.code==='ERR_ACCESS_DENIED'){
    return 'WebView 沙箱权限未启用或受限，请检查应用能力配置或切换至源码视图。';
  }
  if(e.code==='ERR_NSH_WEBVIEW_TERMINATED'){
    return 'WebView 渲染进程已意外终止，请点击重新加载恢复，或切换至源码视图。';
  }
  const detail=e.message?.trim();
  const isWindows=platform.os==='windows';
  if(detail){
    return isWindows
      ? `WebView 沙箱启动失败（请确认本机已安装 WebView2 运行时）：${detail}`
      : `WebView 沙箱加载失败：${detail}`;
  }
  return isWindows
    ? 'WebView 沙箱不可用（Windows 请确认已安装 WebView2 运行时），可切换至源码视图查看。'
    : 'WebView 沙箱当前不可用，可点击重新加载或切换至源码视图查看。';
}

export function SandboxWebCanvasView(p:SandboxWebCanvasViewProps):JSX.Element{
  let disposed=false;
  let webViewRef:WebViewRef|undefined;
  let loadTimeoutTimer:ReturnType<typeof setTimeout>|null=null;
  let lastReportedSvgKey='';
  let lastReportedCompileErrKey='';
  let lastDocTheme:CanvasTheme|null=null;
  let webViewReady=false;
  let lastSentContextJson='';
  let lastSentStateSyncJson='';

  function clearLoadWatchdog(){
    if(loadTimeoutTimer!==null){
      clearTimeout(loadTimeoutTimer);
      loadTimeoutTimer=null;
    }
  }

  const webViewAvailable=signal<boolean|null>(cachedWebViewAvailable);
  const localViewport=signal<CanvasViewportMode>(p.viewport??'desktop');
  const viewport=computed<CanvasViewportMode>(()=>p.viewport??localViewport());
  const internalReload=signal(0);
  const remounting=signal(false);
  const zoom=signal(1);

  const isAppKind=computed(()=>p.kind==='react' || p.kind==='vue');
  const isBridgeKind=computed(()=>p.kind==='html' || p.kind==='react' || p.kind==='vue');
  const isCdnKind=computed(()=>p.kind==='react' || p.kind==='vue' || p.kind==='mermaid');
  const canSwitchViewport=computed(()=>supportsViewportSwitch(p.kind));
  const isMobileViewport=computed(()=>canSwitchViewport() && viewport()==='mobile');
  const effectiveFiles=computed<CanvasVirtualFile[]|null>(()=>{
    if(!supportsMultiFileCanvas(p.kind))return null;
    if(Array.isArray(p.files) && p.files.length>0)return p.files;
    if(Array.isArray(p.pendingPaths) && p.pendingPaths.length>0){
      const entry=p.entryFile?.trim()
        || (p.kind==='react'?'App.tsx':p.kind==='vue'?'App.vue':'index.html');
      return [{path:entry,content:p.content,isStub:false}];
    }
    return null;
  });
  const filesSignature=computed<string>(()=>{
    const files=effectiveFiles();
    if(!files)return '';
    return `${p.entryFile??''}\0${files.map(f=>`${f.path}\u0001${f.isStub?1:0}\u0001${f.content.length}\u0001${f.content}`).join('\u0002')}`;
  });
  const pendingSignature=computed<string>(()=>{
    const pending=p.pendingPaths;
    return pending?.length?pending.join('\u0001'):'';
  });
  const renderSignature=computed(()=>{
    const filesSig=filesSignature();
    const multi=filesSig?`\0${filesSig}\0${pendingSignature()}`:'';
    const stageFlag=p.kind==='html'?(p.mobileStage?'\0m1':'\0m0'):'';
    return isAppKind()
      ? `${p.kind}\0${p.canvasId}\0${p.version}\0${p.content}${multi}`
      : `${p.kind}\0${p.canvasId}\0${p.version}\0${p.theme}${stageFlag}\0${p.content}${multi}`;
  });
  const effectiveReload=computed(()=>(p.reloadKey??0)+internalReload());

  const resolvedContextJson=computed<string|null>(()=>{
    if(!isBridgeKind())return null;
    if(p.contextJson!==undefined)return p.contextJson || null;
    if(!p.bridgeContext)return null;
    const ctx=p.viewSurface && p.bridgeContext.viewMode!==p.viewSurface
      ? {...p.bridgeContext,viewMode:p.viewSurface}
      : p.bridgeContext;
    return formatBridgeContextMessage(ctx);
  });

  const resolvedStateSyncJson=computed<string|null>(()=>{
    if(!isBridgeKind())return null;
    if(p.stateSyncJson!==undefined)return p.stateSyncJson || null;
    if(p.uiState===undefined)return null;
    return formatBridgeStateSyncMessage(p.uiState);
  });

  const localMermaidCache=signal<{key:string;svg:string}|null>(null);
  const bypassCacheKey=signal<string|null>(null);
  const svgImageFailed=signal(false);
  const naturalSvgSize=signal<{width:number;height:number}|null>(null);

  const webViewError=linkedSignal<string|null>(()=>{
    void renderSignature();
    void effectiveReload();
    return null;
  });
  const runtimeError=linkedSignal<string|null>(()=>{
    void renderSignature();
    void effectiveReload();
    return null;
  });
  const loadTimedOut=linkedSignal<boolean>(()=>{
    void renderSignature();
    void effectiveReload();
    return false;
  });
  const loading=linkedSignal<boolean>(()=>{
    void renderSignature();
    void effectiveReload();
    return true;
  });

  effect(()=>{
    void renderSignature();
    void effectiveReload();
    webViewReady=false;
    lastSentContextJson='';
    lastSentStateSyncJson='';
    svgImageFailed.set(false);
    naturalSvgSize.set(null);
  });

  function resetForReload(bumpInternal:boolean){
    clearLoadWatchdog();
    webViewReady=false;
    lastSentContextJson='';
    lastSentStateSyncJson='';
    if(p.kind==='mermaid'){
      bypassCacheKey.set(untracked(renderSignature));
      svgImageFailed.set(false);
    }
    batch(()=>{
      webViewError.set(null);
      runtimeError.set(null);
      loadTimedOut.set(false);
      loading.set(true);
      if(bumpInternal)internalReload.update(n=>n+1);
    });
    if(bumpInternal)p.onReload?.();
    if(webViewRef){
      remounting.set(true);
      queueMicrotask(()=>{
        if(!disposed)remounting.set(false);
      });
    }
  }

  let prevExternalReload=untracked(()=>p.reloadKey??0);
  effect(()=>{
    const next=p.reloadKey??0;
    if(next===prevExternalReload)return;
    prevExternalReload=next;
    resetForReload(false);
  });

  if(cachedWebViewAvailable===null){
    void probeWebViewAvailable().then(ok=>{
      if(!disposed)webViewAvailable.set(ok);
    });
  }

  cleanup(()=>{
    disposed=true;
    clearLoadWatchdog();
    webViewRef=undefined;
  });

  const cachedMermaidSvg=computed<string|null>(()=>{
    if(p.kind!=='mermaid')return null;
    const sig=renderSignature();
    if(bypassCacheKey()===sig)return null;
    const local=localMermaidCache();
    if(local && local.key===sig && local.svg.trim())return local.svg;
    const propSvg=p.renderedSvg?.trim();
    if(!propSvg)return null;
    const sanitized=sanitizeSvg(propSvg).svg;
    return sanitized.trim()?sanitized:null;
  });

  const sandboxDocument=computed<{ok:boolean;html:string;error:string|null;warnings:string[]}|null>(()=>{
    void renderSignature();
    void effectiveReload();
    const files=untracked(effectiveFiles);
    const entryFile=untracked(()=>p.entryFile);
    const pending=untracked(()=>p.pendingPaths);
    if(p.kind==='html'){
      const currentTheme=untracked(()=>p.theme);
      const mobileStage=untracked(()=>!!p.mobileStage);
      lastDocTheme=currentTheme;
      if(files){
        const wrapped=wrapHtmlSandboxFiles(files,entryFile,currentTheme,mobileStage,pending);
        return {
          ok:wrapped.ok,
          html:wrapped.html,
          error:wrapped.ok?null:(wrapped.error?.trim() || 'HTML 多文件编译失败'),
          warnings:wrapped.warnings
        };
      }
      const wrapped=wrapHtmlSandbox(untracked(()=>p.content),currentTheme,mobileStage);
      return {ok:true,html:wrapped.html,error:null,warnings:wrapped.warnings};
    }
    if(p.kind==='mermaid'){
      if(cachedMermaidSvg())return null;
      const currentTheme=untracked(()=>p.theme);
      lastDocTheme=currentTheme;
      const wrapped=wrapMermaidSandbox(untracked(()=>p.content),currentTheme);
      return {ok:true,html:wrapped.html,error:null,warnings:[]};
    }
    const initialTheme=untracked(()=>p.theme);
    lastDocTheme=initialTheme;
    const wrapped=files
      ? (p.kind==='react'
        ? wrapReactSandboxFiles(files,entryFile,initialTheme,pending)
        : wrapVueSandboxFiles(files,entryFile,initialTheme,pending))
      : (p.kind==='react'
        ? wrapReactSandbox(untracked(()=>p.content),initialTheme)
        : wrapVueSandbox(untracked(()=>p.content),initialTheme));
    return {
      ok:wrapped.ok,
      html:wrapped.html,
      error:wrapped.ok?null:(wrapped.error?.trim() || `${canvasKindLabel(p.kind)} 编译失败`),
      warnings:wrapped.warnings
    };
  });

  const compileError=computed<string|null>(()=>sandboxDocument()?.error??null);

  effect(()=>{
    const err=compileError();
    const key=err?`${renderSignature()}\0${effectiveReload()}\0${err}`:'';
    if(!err){
      lastReportedCompileErrKey='';
      return;
    }
    loading.set(false);
    if(key!==lastReportedCompileErrKey){
      lastReportedCompileErrKey=key;
      p.onRuntimeError?.(err);
    }
  });

  function postRawToWebView(json:string){
    if(disposed || !webViewRef || !json || untracked(loadTimedOut))return;
    try{webViewRef.postMessage(json);}catch{}
  }

  function pushBridgeFrames(force=false){
    if(disposed || !webViewRef || !untracked(isBridgeKind) || untracked(loadTimedOut))return;
    const ctx=untracked(resolvedContextJson);
    if(ctx && (force || ctx!==lastSentContextJson)){
      postRawToWebView(ctx);
      lastSentContextJson=ctx;
    }
    const st=untracked(resolvedStateSyncJson);
    if(st && (force || st!==lastSentStateSyncJson)){
      postRawToWebView(st);
      lastSentStateSyncJson=st;
    }
  }

  function syncAppTheme(theme:CanvasTheme){
    if(disposed || !webViewRef || !untracked(isAppKind) || untracked(loadTimedOut))return;
    try{
      webViewRef.postMessage(formatBridgeThemeMessage(theme));
      lastDocTheme=theme;
    }catch{}
  }

  effect(()=>{
    const nextTheme=p.theme;
    if(!isAppKind() || !webViewRef || nextTheme===lastDocTheme)return;
    syncAppTheme(nextTheme);
  });

  effect(()=>{
    const ctx=resolvedContextJson();
    if(!webViewReady || !ctx || ctx===lastSentContextJson)return;
    postRawToWebView(ctx);
    lastSentContextJson=ctx;
  });

  effect(()=>{
    const st=resolvedStateSyncJson();
    if(!webViewReady || !st || st===lastSentStateSyncJson)return;
    postRawToWebView(st);
    lastSentStateSyncJson=st;
  });

  function setViewport(next:CanvasViewportMode){
    hapticSelection();
    localViewport.set(next);
    p.onViewportChange?.(next);
  }

  function triggerReload(){
    hapticSelection();
    resetForReload(true);
  }

  function adjustZoom(delta:number){
    hapticSelection();
    zoom.update(cur=>Math.max(MIN_ZOOM,Math.min(MAX_ZOOM,Math.round((cur+delta)*100)/100)));
  }

  async function handleExportSvg(svg:string){
    if(p.onExportSvg){
      p.onExportSvg(svg);
      return;
    }
    try{
      await Clipboard.writeText(svg);
      pushToast('已复制 SVG 到剪贴板','success');
    }catch{
      pushToast('导出 SVG 失败，请切至源码视图手动复制','warning');
    }
  }

  function createReplyForCurrentDocument():(ackJson:string)=>void{
    const expectedSig=untracked(renderSignature);
    const expectedReload=untracked(effectiveReload);
    return (ackJson:string)=>{
      if(disposed || untracked(renderSignature)!==expectedSig || untracked(effectiveReload)!==expectedReload)return;
      postRawToWebView(ackJson);
    };
  }

  async function dispatchAckedCallback(
    requestId:string,
    reply:(ackJson:string)=>void,
    run:()=>Promise<CanvasBridgeAck>|CanvasBridgeAck
  ){
    try{
      const ack=await run();
      reply(formatBridgeAckMessage(requestId,ack));
    }catch(e){
      const reason=e instanceof Error && e.message?e.message:'宿主处理失败';
      reply(formatBridgeAckMessage(requestId,{ok:false,status:'rejected',reason}));
    }
  }

  function handleReady(){
    clearLoadWatchdog();
    batch(()=>{
      loadTimedOut.set(false);
      loading.set(false);
    });
    webViewReady=true;
    if(untracked(isAppKind))syncAppTheme(untracked(()=>p.theme));
    pushBridgeFrames(true);
  }

  function handleRuntimeError(message:string,line?:number,col?:number){
    clearLoadWatchdog();
    loading.set(false);
    const loc=line!==undefined?(col!==undefined?` (L${line}:${col})`:` (L${line})`):'';
    runtimeError.set(message+loc);
    p.onRuntimeError?.(message,line,col);
  }

  function handleLinkClick(href:string){
    if(p.onLinkClick)p.onLinkClick(href);
    else pushToast('沙箱内已拦截外链跳转：'+href,'muted');
  }

  function handleMermaidSvg(svg:string){
    if(p.kind!=='mermaid')return;
    clearLoadWatchdog();
    batch(()=>{
      loadTimedOut.set(false);
      loading.set(false);
    });
    const sanitized=sanitizeSvg(svg).svg.trim();
    if(!sanitized){
      const err='Mermaid 渲染生成的 SVG 经净化后为空';
      runtimeError.set(err);
      p.onRuntimeError?.(err);
      return;
    }
    const sig=untracked(renderSignature);
    if(untracked(bypassCacheKey)===sig)bypassCacheKey.set(null);
    localMermaidCache.set({key:sig,svg:sanitized});
    const reportKey=sig+'\0'+sanitized.length;
    if(lastReportedSvgKey!==reportKey){
      lastReportedSvgKey=reportKey;
      p.onMermaidSvg?.(sanitized);
    }
  }

  function handleBridgePlan(plan:BridgeDispatchPlan){
    switch(plan.action){
      case 'ignore':
      case 'resize':
        return;
      case 'ready':
        handleReady();
        return;
      case 'runtimeError':
        handleRuntimeError(plan.text??'沙箱运行错误',plan.line??undefined,plan.col??undefined);
        return;
      case 'linkClick':
        if(plan.href)handleLinkClick(plan.href);
        return;
      case 'mermaidSvg':
        if(plan.svg)handleMermaidSvg(plan.svg);
        return;
      case 'reject':
        if(plan.ackJson)postRawToWebView(plan.ackJson);
        return;
      case 'toast':
        if(!plan.text)return;
        if(p.onBridgeDispatch){
          void p.onBridgeDispatch(plan,createReplyForCurrentDocument());
          return;
        }
        if(p.onBridgeToast)p.onBridgeToast(plan.text,plan.tone??undefined);
        else pushToast(plan.text,plan.tone??'default');
        return;
      case 'fillDraft':
        if(!plan.text)return;
        if(p.onBridgeDispatch){
          void p.onBridgeDispatch(plan,createReplyForCurrentDocument());
          return;
        }
        p.onBridgeFillDraft?.(plan.text);
        return;
      case 'copyText':{
        if(!plan.requestId || !plan.text)return;
        const reply=createReplyForCurrentDocument();
        if(p.onBridgeDispatch){
          void p.onBridgeDispatch(plan,reply);
          return;
        }
        const text=plan.text;
        if(p.onBridgeCopy){
          void dispatchAckedCallback(plan.requestId,reply,()=>p.onBridgeCopy!(text));
        }else{
          void dispatchAckedCallback(plan.requestId,reply,async()=>{
            await Clipboard.writeText(text);
            return {ok:true,status:'copied'};
          });
        }
        return;
      }
      case 'persistState':{
        if(!plan.requestId)return;
        const reply=createReplyForCurrentDocument();
        if(p.onBridgeDispatch){
          void p.onBridgeDispatch(plan,reply);
          return;
        }
        if(!p.onBridgeStateSet){
          reply(formatBridgeAckMessage(plan.requestId,{ok:false,status:'rejected',reason:'当前视图不支持保存画布状态'}));
          return;
        }
        const state=(plan.state??null) as Record<string,unknown>|null;
        const replace=plan.replace??undefined;
        void dispatchAckedCallback(plan.requestId,reply,()=>p.onBridgeStateSet!({
          state,
          ...(replace!==undefined?{replace}:{})
        }));
        return;
      }
      case 'sendPrompt':{
        if(!plan.requestId || !plan.text)return;
        const reply=createReplyForCurrentDocument();
        if(p.onBridgeDispatch){
          void p.onBridgeDispatch(plan,reply);
          return;
        }
        const text=plan.text;
        const mode=plan.mode??undefined;
        if(plan.bridgeAction && p.onBridgeAction){
          const action=plan.bridgeAction;
          void dispatchAckedCallback(plan.requestId,reply,()=>p.onBridgeAction!({
            action,
            payload:text,
            ...(mode?{mode}:{}),
            userActivated:true
          }));
        }else if(p.onBridgePrompt){
          void dispatchAckedCallback(plan.requestId,reply,()=>p.onBridgePrompt!({
            text,
            ...(mode?{mode}:{}),
            userActivated:true
          }));
        }else{
          reply(formatBridgeAckMessage(plan.requestId,{ok:false,status:'rejected',reason:'当前视图不支持向对话发送消息'}));
        }
        return;
      }
    }
  }

  function handleMessage(e:{data:string}){
    if(disposed)return;
    if(p.onEvaluateBridgeMessage || p.stageEngine){
      const plan=p.onEvaluateBridgeMessage
        ? p.onEvaluateBridgeMessage(e.data)
        : p.stageEngine!.evaluateBridgeMessage({
          raw:e.data,
          canvasId:p.canvasId,
          slug:p.slug,
          kind:p.kind,
          version:p.version,
          readOnly:p.bridgeContext?.readOnly??false,
          offline:false,
          allowPromptDispatch:Boolean(p.onBridgeDispatch || p.onBridgePrompt || p.onBridgeAction),
          allowFillDraft:Boolean(p.onBridgeDispatch || p.onBridgeFillDraft),
          allowStatePersist:Boolean(p.onBridgeDispatch || p.onBridgeStateSet)
        });
      handleBridgePlan(plan);
      return;
    }
    const msg=parseSandboxPostMessage(e.data);
    if(msg){
      switch(msg.type){
        case 'ready':handleReady();return;
        case 'resize':return;
        case 'runtime_error':handleRuntimeError(msg.message,msg.line,msg.col);return;
        case 'link_click':handleLinkClick(msg.href);return;
        case 'mermaid_svg':handleMermaidSvg(msg.svg);return;
      }
    }
    p.onRawBridgeMessage?.(e.data,createReplyForCurrentDocument());
  }

  function handleWebViewError(e:{message:string;code?:string}){
    if(disposed)return;
    clearLoadWatchdog();
    loading.set(false);
    const msg=formatWebViewErrorMessage(e);
    webViewError.set(msg);
    p.onRuntimeError?.(msg);
  }

  function FallbackCard(opt:{title:string;detail:string;canReload?:boolean;cardTestID?:string}){
    return <View testID="canvas-sandbox-fallback" class="flex-1 items-center justify-center p-6 bg-background"
      style={{minHeight:180,paddingBottom:space.xl+(p.bottomInset??0)}}>
      <View testID={opt.cardTestID??'canvas-sandbox-fallback-card'}
        accessibilityLiveRegion="polite"
        class={platform.desktop
          ? `w-full bg-card border border-border rounded-[10px] ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`
          : `w-full ${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`}
        style={{maxWidth:460,...(platform.desktop?{}:mobileMinimalCardSurface())}}>
        <Text role="header" accessibilityLevel={2} class={headingClass}>{opt.title}</Text>
        <Text class={captionClass}>{opt.detail}</Text>
        <View class="flex-row flex-wrap items-center gap-2">
          <If when={opt.canReload!==false}>
            <Action size={platform.desktop?'sm':'md'} touch={!platform.desktop} variant="secondary" leadingIcon="refresh" label="重新加载" onPress={triggerReload}/>
          </If>
          <If when={!!p.onSwitchToSource}>
            <Action size={platform.desktop?'sm':'md'} touch={!platform.desktop} variant="primary" leadingIcon="fileCode" label="切到源码" onPress={()=>p.onSwitchToSource?.()}/>
          </If>
        </View>
      </View>
    </View>;
  }

  const cachedSvgDataUrl=computed(()=>{
    const svg=cachedMermaidSvg();
    return svg?svgToDataUrl(svg):null;
  });

  const showingWebViewBranch=computed(()=>
    !(p.kind==='mermaid' && !!cachedSvgDataUrl() && !svgImageFailed())
    && webViewAvailable()!==false
    && !webViewError()
    && !compileError()
    && !loadTimedOut()
  );
  const preparing=computed(()=>showingWebViewBranch() && (remounting() || !sandboxDocument()));
  const showPreparingIndicator=createDelayedReveal(preparing);
  const loadingBarActive=computed(()=>showingWebViewBranch() && !remounting() && !!sandboxDocument() && loading());
  const showLoadingBar=createDelayedReveal(loadingBarActive);

  const cachedSvgDimensions=computed(()=>{
    const svg=cachedMermaidSvg();
    if(!svg)return {width:680,height:420};
    return naturalSvgSize()??parseSvgIntrinsicSize(svg);
  });

  const needsCdnWatchdog=computed(()=>{
    if(!isCdnKind())return false;
    if(!loading() || loadTimedOut())return false;
    if(webViewAvailable()===false)return false;
    if(webViewError() || compileError() || runtimeError())return false;
    if(remounting() || !sandboxDocument())return false;
    return true;
  });

  effect(()=>{
    const expectedSig=renderSignature();
    const expectedReload=effectiveReload();
    clearLoadWatchdog();
    if(!needsCdnWatchdog())return;
    loadTimeoutTimer=setTimeout(()=>{
      loadTimeoutTimer=null;
      if(disposed)return;
      if(untracked(renderSignature)!==expectedSig || untracked(effectiveReload)!==expectedReload)return;
      if(!untracked(loading) || untracked(runtimeError) || untracked(webViewError) || untracked(compileError))return;
      webViewRef=undefined;
      batch(()=>{
        loading.set(false);
        loadTimedOut.set(true);
      });
    },SANDBOX_CDN_TIMEOUT_MS);
    return clearLoadWatchdog;
  });

  function timeoutDetail():string{
    return `${canvasKindLabel(p.kind)} 预览超过 12 秒未响应，可能受网络限制。请点击「重新加载」重试，或「切到源码」查看。`;
  }

  function preparingLabel():string{
    if(p.kind==='mermaid')return '正在准备 Mermaid 沙箱...';
    if(p.kind==='react')return '正在编译 React 组件...';
    if(p.kind==='vue')return '正在编译 Vue 组件...';
    return '正在准备安全沙箱...';
  }

  function loadingLabel():string{
    if(p.kind==='mermaid')return '正在渲染 Mermaid 图表...';
    if(p.kind==='react')return '正在加载 React 运行时并渲染组件...';
    if(p.kind==='vue')return '正在加载 Vue 运行时并渲染组件...';
    return '正在加载沙箱页面...';
  }

  return <View testID="canvas-sandbox-root" class="flex-1 bg-background" style={{flexDirection:'column',minHeight:0,minWidth:0}}>
    <If when={!p.hideToolbar}>
      <View class="flex-row flex-wrap items-center justify-between gap-2 px-3 py-0.5 border-b border-border/70 bg-card" style={{minHeight:36,minWidth:0}}>
        <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0,flexShrink:1}}>
          <If when={canSwitchViewport()}>
            <AppTabs variant="segmented" compact orientation="horizontal" accessibilityLabel="沙箱视口切换">
              <AppTab label="桌面" icon="expand" selected={viewport()==='desktop'} onPress={()=>setViewport('desktop')}/>
              <AppTab label="手机" icon="remote" selected={viewport()==='mobile'} onPress={()=>setViewport('mobile')}/>
            </AppTabs>
          </If>
          <If when={p.kind==='mermaid' && !!cachedMermaidSvg()}>
            <Toolbar axis="horizontal" accessibilityLabel="图表缩放控制" class="flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
              <IconButton size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop} icon="minus" label="缩小" disabled={zoom()<=MIN_ZOOM} onPress={()=>adjustZoom(-ZOOM_STEP)}/>
              <Text class={`${typeClass.micro} text-muted-foreground px-1`} style={tabular}>{Math.round(zoom()*100)}%</Text>
              <IconButton size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop} icon="plus" label="放大" disabled={zoom()>=MAX_ZOOM} onPress={()=>adjustZoom(ZOOM_STEP)}/>
              <If when={zoom()!==1}>
                <Action size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop} variant="ghost" label="重置" onPress={()=>{hapticSelection();zoom.set(1);}}/>
              </If>
            </Toolbar>
          </If>
          <If when={p.kind==='mermaid' && !cachedMermaidSvg()}>
            <Text class={`${typeClass.caption} text-muted-foreground`}>
              {loadTimedOut()?'Mermaid 加载超时':(webViewError() || runtimeError()?'Mermaid 渲染失败':'Mermaid 渲染中')}
            </Text>
          </If>
        </View>
        <Toolbar axis="horizontal" accessibilityLabel="沙箱预览操作" class="flex-row items-center gap-1" style={{flexShrink:0}}>
          <If when={p.kind==='mermaid' && !!cachedMermaidSvg()}>
            <IconButton size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop} icon="copy" label="导出 SVG"
              onPress={()=>{const svg=untracked(cachedMermaidSvg);if(svg)void handleExportSvg(svg);}}/>
          </If>
          <IconButton size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop} icon="refresh" label={p.kind==='mermaid'?'重新渲染':'重载'} onPress={triggerReload}/>
        </Toolbar>
      </View>
    </If>

    <If when={!!sandboxDocument()?.warnings.length}>
      <View class="px-3 py-1 bg-warning/10 border-b" style={{borderBottomColor:color.tintWarningBorder}}>
        <Text class={`${typeClass.caption} text-warning`}>
          安全沙箱已清理：{sandboxDocument()!.warnings.join('；')}
        </Text>
      </View>
    </If>

    <If when={runtimeError()}>
      {err=><View testID="canvas-sandbox-runtime-error" accessibilityLiveRegion="polite"
        class={platform.desktop
          ? 'flex-row flex-wrap items-center justify-between gap-2 px-3 py-2 border-b bg-destructive/10'
          : `mx-3 mt-2 ${layoutSpace.rowPad} flex-row flex-wrap items-center justify-between gap-2`}
        style={platform.desktop
          ? {borderBottomColor:color.tintDangerBorder}
          : mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16})}>
        <Text class={`${typeClass.caption} text-destructive flex-1`} style={{minWidth:0}}>
          运行错误：{err()}
        </Text>
        <View class="flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
          <Action size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop}
            variant="secondary" leadingIcon="refresh" label="重试" onPress={triggerReload}/>
          <If when={!!p.onSwitchToSource}>
            <Action size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop}
              variant="tonal" leadingIcon="fileCode" label="源码" onPress={()=>p.onSwitchToSource?.()}/>
          </If>
        </View>
      </View>}
    </If>

    <If when={p.kind==='mermaid' && !!cachedSvgDataUrl() && !svgImageFailed()} else={
      <If when={webViewAvailable()===false} else={
        <If when={webViewError()} else={
          <If when={compileError()} else={
            <If when={loadTimedOut()} else={
              <If when={!remounting() && !!sandboxDocument()} else={
                <View class="flex-1 items-center justify-center gap-2 bg-background p-6"
                  style={{paddingBottom:space.xl+(p.bottomInset??0)}}>
                  <If when={showPreparingIndicator()}>
                    <View accessibilityLiveRegion="polite" class="items-center gap-2">
                      <Spinner size={20} tone="lead"/>
                      <Text class={captionClass}>
                        {preparingLabel()}
                      </Text>
                    </View>
                  </If>
                </View>
              }>
                <View class={'flex-1 '+(isMobileViewport()?'items-center bg-background p-4':'bg-card')}
                  style={{minHeight:0,minWidth:0,flexDirection:'column',paddingBottom:(isMobileViewport()?space.lg:0)+(p.bottomInset??0)}}>
                  <View
                    class={isMobileViewport()?'flex-1 bg-card border border-border overflow-hidden':'flex-1'}
                    style={isMobileViewport()
                      ? {width:MOBILE_VIEWPORT_WIDTH,maxWidth:'100%',minHeight:0,borderRadius:radius.dialog,boxShadow:softShadow()}
                      : {width:'100%',minHeight:0,minWidth:0,flexDirection:'column'}}>
                    <WebView
                      testID="canvas-sandbox-webview"
                      ref={node=>{webViewRef=node;}}
                      baseUrl={CANVAS_SANDBOX_ORIGIN}
                      html={sandboxDocument()!.html}
                      incognito={false}
                      allowNavigation={CANVAS_SANDBOX_ALLOWED_HOSTS}
                      javaScriptEnabled={true}
                      scrollable={true}
                      accessibilityLabel={p.title+' 沙箱预览'}
                      style={{flex:1,width:'100%',minHeight:0}}
                      onMessage={handleMessage}
                      onLoad={()=>{
                        if(!disposed){
                          if(!untracked(isCdnKind))loading.set(false);
                          if(untracked(isAppKind))syncAppTheme(untracked(()=>p.theme));
                          pushBridgeFrames(false);
                        }
                      }}
                      onError={handleWebViewError}/>
                  </View>
                  <If when={showLoadingBar()}>
                    <View accessibilityLiveRegion="polite" class="px-3 py-1 bg-sidebar border-t border-border/60 flex-row items-center gap-2">
                      <Spinner size={12} tone="lead"/>
                      <Text class={`${typeClass.micro} text-muted-foreground`}>
                        {loadingLabel()}
                      </Text>
                    </View>
                  </If>
                </View>
              </If>
            }>
              <FallbackCard
                cardTestID="canvas-sandbox-timeout"
                title={`${canvasKindLabel(p.kind)} 沙箱加载超时`}
                detail={timeoutDetail()}/>
            </If>
          }>
            {err=><FallbackCard title={`${canvasKindLabel(p.kind)} 编译失败`} detail={err()}/>}
          </If>
        }>
          {err=><FallbackCard title="WebView 沙箱预览不可用" detail={err()}/>}
        </If>
      }>
        <FallbackCard title="当前环境不支持沙箱预览" detail="当前平台或配置未启用 WebView，无法渲染交互预览，请切到源码查看。" canReload={false}/>
      </If>
    }>
      <AppScroll testID="canvas-mermaid-svg-scroll" class="flex-1 bg-background"
        contentStyle={{flexGrow:1,alignItems:'center',justifyContent:'center',padding:space.lg,paddingBottom:space.lg+(p.bottomInset??0)}}>
        <View class="items-center justify-center rounded-[10px] border border-border/60 p-3"
          style={{backgroundColor:color.paper,maxWidth:zoom()<=1?'100%':undefined}}>
          <Image
            testID="canvas-mermaid-svg-image"
            src={cachedSvgDataUrl()!}
            accessibilityLabel={p.title+' Mermaid 图表'}
            onLoad={e=>{
              if(!disposed && e.size.width>0 && e.size.height>0){
                naturalSvgSize.set({width:e.size.width,height:e.size.height});
              }
            }}
            onError={()=>{
              if(!disposed){
                svgImageFailed.set(true);
                bypassCacheKey.set(untracked(renderSignature));
              }
            }}
            style={{
              width:Math.round(cachedSvgDimensions().width*zoom()),
              height:Math.round(cachedSvgDimensions().height*zoom()),
              maxWidth:zoom()<=1?'100%':undefined,
              objectFit:'contain'
            }}/>
        </View>
      </AppScroll>
    </If>
  </View>;
}
