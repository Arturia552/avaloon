import {
  colorScheme,computed,ErrorBoundary,platform,signal,Text,View,
  type JSX
} from 'nsh';
import {isAvailable as desktopAvailable,Window} from 'nsh/desktop';
import {
  canvasKindLabel,isWebSandboxKind,supportsViewportSwitch,
  type BridgeDispatchPlan,type CanvasBridgeContext,type CanvasKind,type CanvasStageEngineHandle,
  type CanvasTheme,type CanvasViewportMode,type CanvasVirtualFile,type SandboxCanvasProps
} from '../../../shared/canvas';
import {
  Action,AppScroll,AppTab,AppTabs,IconButton,TitleBar,Toolbar,
  captionClass,hapticSelection,headingClass,tabular,typeClass
} from '../../../shared/ui';
import {SandboxWebCanvasView} from './SandboxWebCanvasView';

export function canOpenStandaloneCanvasWindow():boolean{
  return desktopAvailable && platform.desktop;
}

export type CanvasStandaloneWindowProps={
  open:boolean;
  windowId?:string;
  canvasId:string;
  slug:string;
  title:string;
  kind:CanvasKind;
  version:number;
  content:string;
  entryFile?:string|null;
  files?:CanvasVirtualFile[]|null;
  pendingPaths?:string[]|null;
  renderedSvg?:string|null;
  uiState?:Record<string,unknown>|null;
  bridgeContext?:CanvasBridgeContext|null;
  contextJson?:string|null;
  stateSyncJson?:string|null;
  stageEngine?:CanvasStageEngineHandle|null;
  theme?:CanvasTheme;
  onClose:()=>void;
  onRuntimeError?:(message:string,line?:number,col?:number)=>void;
  onLinkClick?:(href:string)=>void;
  onMermaidSvg?:(svg:string)=>void;
  onExportSvg?:(svg:string)=>void;
  onQuoteToChat?:()=>void;
  onEvaluateBridgeMessage?:(raw:string)=>BridgeDispatchPlan;
  onBridgeDispatch?:(plan:BridgeDispatchPlan,reply:(ackJson:string)=>void)=>Promise<void>|void;
  onRawBridgeMessage?:(raw:string,reply:(ackJson:string)=>void)=>void;
  onBridgePrompt?:SandboxCanvasProps['onBridgePrompt'];
  onBridgeFillDraft?:SandboxCanvasProps['onBridgeFillDraft'];
  onBridgeAction?:SandboxCanvasProps['onBridgeAction'];
  onBridgeToast?:SandboxCanvasProps['onBridgeToast'];
  onBridgeCopy?:SandboxCanvasProps['onBridgeCopy'];
  onBridgeStateSet?:SandboxCanvasProps['onBridgeStateSet'];
  renderBody?:()=>JSX.Element;
};

export function CanvasStandaloneWindow(p:CanvasStandaloneWindowProps):JSX.Element{
  if(!canOpenStandaloneCanvasWindow()){
    return null;
  }

  const viewport=signal<CanvasViewportMode>('desktop');
  const reloadKey=signal(0);
  const resolvedTheme=computed<CanvasTheme>(()=>p.theme??(colorScheme()==='dark'?'dark':'light'));
  const isSandboxKind=computed(()=>isWebSandboxKind(p.kind));
  const hasViewportSwitch=computed(()=>supportsViewportSwitch(p.kind));
  const windowTitle=computed(()=>`${p.title} (v${p.version}) - Avaloon 画布`);
  const standaloneBridgeContext=computed<CanvasBridgeContext|null>(()=>{
    if(!p.bridgeContext)return null;
    if(p.bridgeContext.viewMode==='standalone')return p.bridgeContext;
    return {...p.bridgeContext,viewMode:'standalone'};
  });

  return <If when={p.open}>
    <Window
      open={p.open}
      id={p.windowId??'canvas-standalone-preview'}
      title={windowTitle()}
      titleBar={{style:'hidden',height:36}}
      minSize={{width:420,height:360}}
      defaultSize={{width:960,height:720}}
      defaultPosition="parentCenter"
      resizable={true}
      minimizable={true}
      maximizable={true}
      closable={true}
      closeOnPress={true}
      closeOnEscape={true}
      restoreBounds={true}
      smoothWheel={true}
      onOpenChange={e=>{if(!e.open)p.onClose();}}>
      <View testID="canvas-standalone-window" class="flex-1 bg-background" style={{flexDirection:'column',minHeight:0}}>
        <TitleBar testID="canvas-standalone-titlebar" class="items-center bg-sidebar border-b border-border/70" style={{minHeight:36}}>
          <View class="flex-1 flex-row items-center justify-between gap-3 px-3" style={{minWidth:0}}>
            <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
              <View class="shrink-0 px-2 rounded-md bg-accent">
                <Text class={`${typeClass.micro} font-medium text-foreground`}>{canvasKindLabel(p.kind)}</Text>
              </View>
              <Text role="header" accessibilityLevel={1} class={`${typeClass.label} text-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis',flexShrink:1}}>
                {p.title}
              </Text>
              <Text class={`shrink-0 ${typeClass.micro} text-muted-foreground`} style={tabular}>v{p.version}</Text>
              <If when={p.files && p.files.length>1?p.files.length:0}>
                {count=><Text class={`shrink-0 ${typeClass.micro} text-muted-foreground`} style={tabular}>{`${count()} 文件`}</Text>}
              </If>
            </View>
            <Toolbar axis="horizontal" accessibilityLabel="独立预览窗口操作" class="flex-row items-center gap-1" style={{flexShrink:0}}>
              <If when={hasViewportSwitch()}>
                <AppTabs variant="segmented" compact orientation="horizontal" accessibilityLabel="独立窗口视口切换">
                  <AppTab label="桌面" icon="expand" selected={viewport()==='desktop'} onPress={()=>{hapticSelection();viewport.set('desktop');}}/>
                  <AppTab label="手机" icon="remote" selected={viewport()==='mobile'} onPress={()=>{hapticSelection();viewport.set('mobile');}}/>
                </AppTabs>
              </If>
              <If when={isSandboxKind()}>
                <IconButton size="sm" compact icon="refresh" label={p.kind==='mermaid'?'重新渲染':'重载'}
                  onPress={()=>{hapticSelection();reloadKey.update(n=>n+1);}}/>
              </If>
              <If when={!!p.onQuoteToChat}>
                <IconButton size="sm" compact icon="quote" label="引用到对话" onPress={()=>p.onQuoteToChat?.()}/>
              </If>
              <IconButton size="sm" compact icon="close" label="关闭预览" onPress={p.onClose}/>
            </Toolbar>
          </View>
        </TitleBar>
        <View class="flex-1" style={{minHeight:0,minWidth:0}}>
          <ErrorBoundary fallback={(err,reset)=><View class="flex-1 items-center justify-center p-6 gap-3 bg-background">
            <Text role="header" accessibilityLevel={2} class={headingClass}>独立画布窗口渲染异常</Text>
            <Text class={captionClass} style={{maxWidth:480,textAlign:'center'}}>
              {err instanceof Error && err.message?err.message:String(err)}
            </Text>
            <View class="flex-row flex-wrap items-center justify-center gap-2">
              <Action size="sm" variant="primary" label="重试" onPress={reset}/>
              <Action size="sm" variant="secondary" label="关闭窗口" onPress={p.onClose}/>
            </View>
          </View>}>
            <If when={p.renderBody} else={
              <If when={isSandboxKind()} else={
                <AppScroll class="flex-1 bg-card" contentClass="p-4">
                  <Text class={`${typeClass.body} text-foreground`}>{p.content}</Text>
                </AppScroll>
              }>
                <SandboxWebCanvasView
                  kind={p.kind as SandboxCanvasProps['kind']}
                  canvasId={p.canvasId}
                  slug={p.slug}
                  title={p.title}
                  version={p.version}
                  content={p.content}
                  entryFile={p.entryFile}
                  files={p.files}
                  pendingPaths={p.pendingPaths}
                  renderedSvg={p.renderedSvg}
                  uiState={p.uiState}
                  viewSurface="standalone"
                  bridgeContext={standaloneBridgeContext()}
                  contextJson={p.contextJson}
                  stateSyncJson={p.stateSyncJson}
                  stageEngine={p.stageEngine}
                  theme={resolvedTheme()}
                  viewport={viewport()}
                  reloadKey={reloadKey()}
                  hideToolbar={hasViewportSwitch()}
                  onViewportChange={v=>viewport.set(v)}
                  onRuntimeError={p.onRuntimeError}
                  onLinkClick={p.onLinkClick}
                  onMermaidSvg={p.onMermaidSvg}
                  onExportSvg={p.onExportSvg}
                  onEvaluateBridgeMessage={p.onEvaluateBridgeMessage}
                  onBridgeDispatch={p.onBridgeDispatch}
                  onRawBridgeMessage={p.onRawBridgeMessage}
                  onBridgePrompt={p.onBridgePrompt}
                  onBridgeFillDraft={p.onBridgeFillDraft}
                  onBridgeAction={p.onBridgeAction}
                  onBridgeToast={p.onBridgeToast}
                  onBridgeCopy={p.onBridgeCopy}
                  onBridgeStateSet={p.onBridgeStateSet}/>
              </If>
            }>
              {render=>render()()}
            </If>
          </ErrorBoundary>
        </View>
      </View>
    </Window>
  </If>;
}
