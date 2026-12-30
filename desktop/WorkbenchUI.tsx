import {Animated,cleanup,Clipboard,computed,createAnimatedValue,createMotion,effect,fontScale,Image,linkedSignal,motions,openUrl,platform,reduceMotion,signal,Text,untracked,View,type CompositeAnimation,type JSX} from 'nsh';
import {
  Button,
  type TextViewCodeAction,type TextViewCodeActionEvent,type TextViewCodeBlock,
  type TextViewDocument,type TextViewImage,type TextViewImageContext,type TextViewLinkPressEvent,type TextViewRef
} from 'nsh/base';
import {canvasKindLabel,prepareChartSpec,supportsViewportSwitch,type CanvasKind,type CanvasSummary} from '../shared/canvas';
import {matchRanges} from './components/matchRanges';
import {
  Action,AndroidCodeBlock,AppPopover,Collapsible,CompactIconButton,Glyph,IconButton,Spinner,StatusHint,TextView,
  captionClass,chatType,color,easeOutCurve,focusRingClass,hapticImpact,hapticNotify,hapticSelection,isMotionActive,isMotionLifecycleActive,layoutSpace,mobileMinimalCardSurface,mobileTouchSize,mono,motion,pressScale,pressTransition,pushToast,radius,softShadow,space,spring,tabular,tooltip,typeClass,typeScale,userBubbleSurface,usesAndroidPlainCodeBlock,
  type SymbolName,type TextViewStyles
} from '../shared/ui';
import {prepareOutgoingSkills,splitLeadingSkills,type ChatSkill} from '../shared/skills';
import {formatAccessError} from '../shared/request';
import {InlineSkillBadge,SkillBadgeStrip,SkillDetailCard} from './components/SkillBadge';
import type {OpenPreviewFn,PreviewImage} from './components/AttachmentPreviewDialog';
import {
  canonicalAttachmentPath,messagePreviewCacheKey,resolveMessagePreviewScope,
  type MessagePreviewScope,type RepoInspectorItem,type RepoStore
} from './store/repoStore';
import {
  collectDocumentImages,isInlineImageDataUrl,isRelativePathLike,resolveMarkdownImage,resolveMarkdownTarget,sameNormalizedRepoRoot,
  type MarkdownLinkContext,type ResolvedMarkdownTarget
} from './markdownLinks';

export * from '../shared/ui';

const markdownOptions={math:false,html:false} as const;
const streamingOptions={...markdownOptions,streaming:true} as const;
const smallBody={fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight} as const;
const metaTabular={...chatType.meta,...tabular} as const;
const codeBlockActions:TextViewCodeAction[]=[{id:'copy'}];
const CODE_BLOCK_PREVIEW_ACTION_ID='preview-canvas';
const codeBlockActionsWithCanvas:TextViewCodeAction[]=[
  {id:CODE_BLOCK_PREVIEW_ACTION_ID,label:'在画布中预览'},
  {id:'copy'}
];

function canvasKindIcon(kind:CanvasKind):SymbolName{
  switch(kind){
    case 'markdown':return 'file';
    case 'code':return 'fileCode';
    case 'svg':return 'image';
    case 'chart':return 'retro';
    case 'mermaid':return 'tree';
    case 'html':return 'panelRight';
    case 'react':return 'skill';
    case 'vue':return 'system';
  }
}

function isPreviewableReactComponent(code:string):boolean{
  const hasJsx=/<[A-Za-z][A-Za-z0-9._-]*[\s/>]|<>/.test(code);
  if(!hasJsx)return false;
  return /\bexport\s+default\b/.test(code)
    || /\bexport\s+(?:async\s+)?function\s+[A-Z][A-Za-z0-9_]*\s*\(/.test(code)
    || /\bexport\s+const\s+[A-Z][A-Za-z0-9_]*\s*(?::[^=]+)?=\s*(?:\(|async\s*\(|(?:React\.)?(?:memo|forwardRef)\b)/.test(code);
}

function inferReactComponentName(code:string):string{
  const m=code.match(/\bexport\s+(?:default\s+)?(?:async\s+)?function\s+([A-Z][A-Za-z0-9_]{0,63})\s*\(/)
    ?? code.match(/\bexport\s+const\s+([A-Z][A-Za-z0-9_]{0,63})\s*(?::[^=]+)?=/)
    ?? code.match(/\bexport\s+default\s+([A-Z][A-Za-z0-9_]{0,63})\b/);
  return m?.[1]??'';
}

function hashSnippetHex(raw:string):string{
  let h=2166136261>>>0;
  for(let i=0;i<raw.length;i++){
    h^=raw.charCodeAt(i);
    h=Math.imul(h,16777619)>>>0;
  }
  return h.toString(16).padStart(8,'0');
}

export function inferCanvasFromCodeBlock(block:TextViewCodeBlock):{
  slug:string;
  title:string;
  kind:CanvasKind;
  language?:string;
  content:string;
}{
  const rawLang=(block.language??'').trim().toLowerCase();
  const content=block.code??'';
  const trimmed=content.trim();
  let kind:CanvasKind='code';
  let language:string|undefined=rawLang || undefined;
  let inferredTitle='';

  if(rawLang==='mermaid' || rawLang==='mmd'){
    kind='mermaid';
    language=undefined;
  }else if(rawLang==='vue'){
    kind='vue';
    language=undefined;
  }else if(rawLang==='react' || ((rawLang==='tsx' || rawLang==='jsx') && isPreviewableReactComponent(trimmed))){
    kind='react';
    language=undefined;
    inferredTitle=inferReactComponentName(trimmed);
  }else if(rawLang==='html' || rawLang==='htm'){
    kind='html';
    language=undefined;
    const m=trimmed.match(/<title[^>]*>([^<]{1,80})<\/title>/i);
    if(m?.[1]?.trim())inferredTitle=m[1].trim();
  }else if(rawLang==='svg' || ((rawLang==='xml' || !rawLang) && /^(?:<\?xml[\s\S]*?\?>\s*)?<svg[\s>]/i.test(trimmed))){
    kind='svg';
    language=undefined;
  }else if(rawLang==='markdown' || rawLang==='md'){
    kind='markdown';
    language=undefined;
    const heading=trimmed.match(/^#{1,3}\s+(.{1,80})$/m);
    if(heading?.[1]?.trim())inferredTitle=heading[1].trim();
  }else if(rawLang==='chart' || (rawLang==='json' && trimmed.startsWith('{') && prepareChartSpec(trimmed).ok)){
    kind='chart';
    language=undefined;
    const prepared=prepareChartSpec(trimmed);
    if(prepared.ok && prepared.spec?.title?.trim())inferredTitle=prepared.spec.title.trim();
  }

  const meta=(block.meta??'').trim();
  if(!inferredTitle && meta){
    const metaTitle=meta.match(/(?:title|file|name)=["']?([^"'\s]{1,64})["']?/i)?.[1];
    if(metaTitle)inferredTitle=metaTitle;
  }
  const title=inferredTitle || (kind==='code' && language?`${language.toUpperCase()} 代码片段`:`${canvasKindLabel(kind)}预览`);
  const slug=`preview-${kind}-${hashSnippetHex(`${kind}\0${language??''}\0${content}`)}`;
  return {slug,title,kind,...(language?{language}:{}),content};
}

export async function promoteCodeBlockToCanvas(
  repo:RepoStore,
  block:TextViewCodeBlock,
  sourceMessageId?:number|null
):Promise<void>{
  if(!repo.requirement() || repo.readOnly() || repo.disconnected())return;
  if(!block.code?.trim()){
    pushToast('代码块内容为空，无法在画布中预览','warning');
    return;
  }
  const spec=inferCanvasFromCodeBlock(block);
  const saved=await repo.canvas.save({
    slug:spec.slug,
    title:spec.title,
    kind:spec.kind,
    ...(spec.language?{language:spec.language}:{}),
    content:spec.content,
    changeNote:'来自对话代码块预览',
    ...(sourceMessageId!=null?{sourceMessageId}:{})
  });
  if(saved){
    hapticSelection();
    if(supportsViewportSwitch(saved.kind) || repo.mobile || repo.mainView()==='canvas'){
      repo.enterCanvasStage(saved.id);
    }else{
      repo.openCanvasInspector(saved.id);
    }
    pushToast(`已在画布中打开「${saved.title}」`,'success');
  }
}

function renderCodeBlockActionContent(action:TextViewCodeAction):JSX.Element|null{
  if(action.id!==CODE_BLOCK_PREVIEW_ACTION_ID)return null;
  return <View class="flex-row items-center gap-1 px-1">
    <Glyph name="panelRight" size={12} tone="muted" animate={false}/>
    <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>在画布中预览</Text>
  </View>;
}

export function MessageCanvasCards(p:{
  canvases:CanvasSummary[];
  activeCanvasId?:string;
  activeStageCanvasId?:string;
  mobile?:boolean;
  onOpenCanvas?:(canvasId:string)=>void;
  onOpenCanvasStage?:(canvasId:string)=>void;
}){
  return <If when={p.canvases.length>0}>
    <View testID="message-canvas-cards" class="self-stretch gap-1.5 pt-1" style={{minWidth:0}}>
      <Each of={p.canvases} key={c=>c.id}>
        {item=>{
          const stageActive=()=>!!p.activeStageCanvasId && p.activeStageCanvasId===item().id;
          const inspectorActive=()=>!!p.activeCanvasId && p.activeCanvasId===item().id;
          const active=()=>stageActive() || inspectorActive();
          const hasStage=()=>!!p.onOpenCanvasStage;
          return <View testID={'message-canvas-card-'+item().slug}
            class={p.mobile
              ? 'flex-row items-center gap-2 px-3 py-2'
              : 'flex-row items-center gap-2 px-3 py-2 rounded-[10px] bg-card border border-border'}
            style={{
              minWidth:0,
              ...(p.mobile
                ? mobileMinimalCardSurface({radius:14,shadow:false})
                : {boxShadow:softShadow()})
            }}>
            <View class="shrink-0">
              <Glyph name={canvasKindIcon(item().kind)} size={15} selected={active()} tone={active()?'default':'muted'} animate={false}/>
            </View>
            <View class="flex-1 gap-0.5" style={{minWidth:0}}>
              <Text class={`${typeClass.label} font-semibold text-foreground`}
                style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                {item().title}
              </Text>
              <View class="flex-row flex-wrap items-center gap-1.5">
                <View class="px-1.5 py-0.5 rounded bg-secondary/85">
                  <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>
                    {canvasKindLabel(item().kind)}
                  </Text>
                </View>
                <Text class={captionClass} style={tabular}>{`v${item().currentVersion}`}</Text>
                <If when={item().pinned}>
                  <Text class={`${typeClass.micro} text-muted-foreground`}>· 置顶</Text>
                </If>
              </View>
            </View>
            <View class="shrink-0 flex-row items-center gap-1">
              <Action size="sm" compact
                variant={(hasStage()?stageActive():inspectorActive())?'tonal':'secondary'}
                leadingIcon={hasStage()?'expand':'panelRight'}
                label={(hasStage()?stageActive():inspectorActive())?'查看中':'打开画布'}
                onPress={()=>{
                  hapticSelection();
                  if(p.onOpenCanvasStage)p.onOpenCanvasStage(item().id);
                  else p.onOpenCanvas?.(item().id);
                }}/>
              <If when={!p.mobile && !!p.onOpenCanvasStage && !!p.onOpenCanvas}>
                <IconButton size="sm" compact icon="panelRight" label="在右侧检查器打开"
                  selected={inspectorActive()}
                  onPress={()=>{hapticSelection();p.onOpenCanvas!(item().id);}}/>
              </If>
            </View>
          </View>;
        }}
      </Each>
    </View>
  </If>;
}
const markdownStyleCache=new Map<string,TextViewStyles>();

function markdownStyles(small=false,outgoing=false):TextViewStyles{
  const desktop=platform.desktop && !small;
  const base=small?smallBody:chatType.body;
  const heading=small?typeScale.label:typeScale.title;
  const ink=small?color.muted:color.ink;
  const monoColor=color.ink;
  const codeBg=outgoing?color.codeInlineSurface:color.source;
  const blockBg=outgoing?color.codeBlockSurface:color.source;
  const borderColor=outgoing?color.codeBlockBorder:'';
  const key=(outgoing?'o':small?'s':'b')+'\0'+ink+'\0'+monoColor+'\0'+codeBg+'\0'+blockBg+'\0'+borderColor;
  const cached=markdownStyleCache.get(key);
  if(cached)return cached;
  if(markdownStyleCache.size>=32)markdownStyleCache.clear();
  const blockBorder=outgoing?{borderWidth:1,borderColor}:{borderWidth:0};
  const monoStyle={...mono,color:monoColor};
  const built:TextViewStyles={
    root:{...base,color:ink},
    paragraph:{...base,color:ink,marginTop:0,marginBottom:desktop && !outgoing?space.xs:0},
    heading:{...base,fontWeight:600,color:ink,marginTop:desktop?space.md:space.xs,marginBottom:desktop?space.xs:0},
    heading1:{...heading,fontWeight:600,color:ink},
    heading2:{...heading,fontWeight:600,color:ink},
    heading3:{...(desktop?heading:base),fontWeight:600,color:ink},
    codeBlock:{backgroundColor:blockBg,borderRadius:radius.control,...blockBorder,padding:outgoing?space.sm:space.md},
    codeBlockCode:{...monoStyle,lineHeight:typeScale.heading.lineHeight},
    code:{...monoStyle,...(desktop?{lineHeight:20}:{}),backgroundColor:codeBg,borderRadius:space.xs,paddingHorizontal:space.xs}
  };
  markdownStyleCache.set(key,built);
  return built;
}

function isAllowedExternalUrl(raw:string){
  if(!/^https?:\/\//i.test(raw))return false;
  try{
    const parsed=new URL(raw);
    return (parsed.protocol==='http:' || parsed.protocol==='https:') && !!parsed.hostname;
  }catch{return false;}
}

export async function openExternalLink(raw:string){
  const target=raw.trim();
  if(!isAllowedExternalUrl(target)){
    pushToast('仅支持 HTTP 和 HTTPS 链接','warning');
    return;
  }
  try{
    const result=await openUrl(target);
    if(result && result.opened===false)pushToast('无法打开链接。请检查默认浏览器或复制链接访问。','danger');
  }catch(e){
    pushToast('打开链接失败：'+formatAccessError(e),'danger');
  }
}

function triggerImpactHaptic(){
  hapticImpact('medium');
}

function triggerSelectionHaptic(){
  hapticSelection();
}

function canLoadRemoteImageDirectly():boolean{
  return !platform.desktop || platform.os==='web';
}

function resolveScopedRepo(repo?:RepoStore,repoRootOverride?:string):{
  root:string|undefined;
  requirement:string|undefined;
  matchesActiveRepo:boolean;
}{
  const activeRoot=repo?(repo.activeRepo() || repo.repo()?.root || ''):'';
  const overrideRoot=repoRootOverride?.trim() || '';
  if(!overrideRoot){
    return {
      root:activeRoot || undefined,
      requirement:repo?.requirement() || undefined,
      matchesActiveRepo:Boolean(repo && activeRoot)
    };
  }
  const matchesActiveRepo=Boolean(repo && activeRoot && sameNormalizedRepoRoot(overrideRoot,activeRoot));
  return {
    root:overrideRoot,
    requirement:matchesActiveRepo?(repo?.requirement() || undefined):undefined,
    matchesActiveRepo
  };
}

function buildMarkdownLinkContext(repo?:RepoStore,repoRootOverride?:string):MarkdownLinkContext{
  const scoped=resolveScopedRepo(repo,repoRootOverride);
  if(!repo)return scoped.root?{repoRoot:scoped.root}:{};
  const worktreeDirs:string[]=[];
  const seen=new Set<string>();
  const pushDir=(dir:string|null|undefined)=>{
    if(!dir || seen.has(dir))return;
    seen.add(dir);
    worktreeDirs.push(dir);
  };
  if(scoped.matchesActiveRepo){
    pushDir(repo.selectedRequirement()?.dir);
    for(const task of repo.sessionTasks())pushDir(task.dir);
  }
  const allSnapshots=repo.snapshots();
  const snap=scoped.root
    ? (allSnapshots[scoped.root]??Object.entries(allSnapshots).find(([key])=>sameNormalizedRepoRoot(key,scoped.root!))?.[1])
    : (scoped.matchesActiveRepo?repo.snapshot():null);
  if(snap){
    for(const ws of snap.spaces)pushDir(ws.dir);
  }
  return {repoRoot:scoped.root,worktreeDirs};
}

function toPreviewScope(scoped:{root?:string;requirement?:string}):MessagePreviewScope|undefined{
  if(!scoped.root && scoped.requirement===undefined)return undefined;
  return {
    ...(scoped.root?{root:scoped.root}:{}),
    ...(scoped.requirement!==undefined?{requirement:scoped.requirement}:{})
  };
}

export function resolveCachedPreviewThumbnail(
  repo:RepoStore|undefined,
  path:string,
  scope?:MessagePreviewScope
):string|undefined{
  if(isInlineImageDataUrl(path))return path;
  if(!repo)return undefined;
  if(isRelativePathLike(path)){
    if(typeof repo.messagePreview==='function'){
      return repo.messagePreview(path,scope);
    }
    return repo.messagePreviews()[messagePreviewCacheKey(
      path,
      resolveMessagePreviewScope(scope,repo.activeRepo?.()??'',repo.requirement?.()??'')
    )];
  }
  const canonical=canonicalAttachmentPath(path);
  return repo.messagePreviews()[path]
    ?? repo.messagePreviews()[canonical]
    ?? repo.imagePreviews()[path]
    ?? repo.imagePreviews()[canonical]
    ?? repo.boardAttachments.previews()[canonical];
}

function remoteHostname(url:string):string{
  try{return new URL(url).hostname;}
  catch{return '';}
}

async function copyPathWithToast(
  text:string,
  successPrefix:string,
  fallbackPrefix:string,
  tone:'default'|'warning'='default'
){
  try{
    await Clipboard.writeText(text);
    pushToast(successPrefix+text,tone);
  }catch{
    pushToast(fallbackPrefix+text,'warning');
  }
}

async function openLocalPathTarget(
  targetPath:string,
  displayPath:string,
  repo:RepoStore|undefined,
  repoRootOverride?:string
){
  if(!repo || repo.mobile || repo.isRemotePeer){
    await copyPathWithToast(displayPath,'仅支持在主机桌面端打开，已复制路径：','仅支持在主机桌面端打开：','warning');
    return;
  }
  const scoped=resolveScopedRepo(repo,repoRootOverride);
  try{
    const res=await repo.request<{mode:'opened'|'revealed';path?:string}>('/open-local-path',{
      path:targetPath,
      ...(scoped.root?{root:scoped.root}:{}),
      ...(scoped.requirement?{requirement:scoped.requirement}:{})
    });
    if(res?.mode==='revealed'){
      pushToast('已在文件管理器中定位：'+(res.path || displayPath),'default');
    }
  }catch(e){
    pushToast('无法打开本地路径：'+formatAccessError(e),'danger');
  }
}

type MarkdownInteractionOptions={
  repo?:RepoStore;
  repoRoot?:string;
  onPreview?:OpenPreviewFn;
  onAfterNavigate?:()=>void;
  collectGallery?:()=>PreviewImage[];
};

function openMarkdownImageInLightbox(
  target:Extract<ResolvedMarkdownTarget,{kind:'image'}>,
  options:MarkdownInteractionOptions
):boolean{
  if(!options.onPreview)return false;
  const gallery=options.collectGallery?.()??[];
  const idx=gallery.findIndex(item=>item.path===target.path);
  if(idx>=0){
    options.onPreview(gallery,idx);
    return true;
  }
  const scoped=resolveScopedRepo(options.repo,options.repoRoot);
  const scope=toPreviewScope(scoped);
  options.onPreview([{
    name:target.name,
    path:target.path,
    thumbnail:resolveCachedPreviewThumbnail(options.repo,target.path,scope),
    ...(scoped.root?{root:scoped.root}:{}),
    ...(scoped.requirement?{requirement:scoped.requirement}:{})
  }],0);
  return true;
}

export async function dispatchMarkdownLink(
  rawUrl:string,
  options:MarkdownInteractionOptions
){
  const target=resolveMarkdownTarget(rawUrl,{
    context:buildMarkdownLinkContext(options.repo,options.repoRoot)
  });
  switch(target.kind){
    case 'external':
      await openExternalLink(target.url);
      return;
    case 'anchor':
      return;
    case 'blocked':
    case 'invalid':
      pushToast(target.reason,'warning');
      return;
    case 'image':{
      if(target.source==='remote'){
        await openExternalLink(target.path);
        return;
      }
      if(openMarkdownImageInLightbox(target,options))return;
      if(target.source==='local' || target.source==='relative'){
        await openLocalPathTarget(target.path,target.displayPath,options.repo,options.repoRoot);
        return;
      }
      await copyPathWithToast(target.displayPath,'当前视图暂不支持预览，已复制路径：','当前视图暂不支持预览：','warning');
      return;
    }
    case 'repo-file':{
      const repo=options.repo;
      if(!repo || !repo.activeRepo()){
        await copyPathWithToast(target.displayPath,'已复制文件路径：','文件路径：','default');
        return;
      }
      if(repo.mobile){
        await copyPathWithToast(target.displayPath,'移动端暂不支持源码阅读器，已复制路径：','移动端暂不支持源码阅读器：','default');
        return;
      }
      if(options.repoRoot && !sameNormalizedRepoRoot(options.repoRoot,repo.activeRepo())){
        await copyPathWithToast(target.displayPath,'该文件不属于当前激活仓库，已复制路径：','该文件不属于当前激活仓库：','default');
        return;
      }
      const item:RepoInspectorItem={
        kind:'source',
        file:target.file,
        ...(target.line!==undefined?{line:target.line}:{})
      };
      repo.openInspector(item);
      options.onAfterNavigate?.();
      return;
    }
    case 'local-path':
      await openLocalPathTarget(target.path,target.displayPath,options.repo,options.repoRoot);
      return;
  }
}

export async function dispatchMarkdownImage(
  image:TextViewImage,
  options:MarkdownInteractionOptions
){
  const target=resolveMarkdownImage(image,buildMarkdownLinkContext(options.repo,options.repoRoot));
  if(target.kind==='blocked' || target.kind==='invalid'){
    pushToast(target.reason,'warning');
    return;
  }
  if(target.kind!=='image')return;
  if(target.source==='remote'){
    if(!canLoadRemoteImageDirectly() || !options.onPreview){
      await openExternalLink(target.path);
      return;
    }
    openMarkdownImageInLightbox(target,options);
    return;
  }
  if(openMarkdownImageInLightbox(target,options))return;
  if(target.source==='local' || target.source==='relative'){
    await openLocalPathTarget(target.path,target.displayPath,options.repo,options.repoRoot);
    return;
  }
  await copyPathWithToast(target.displayPath,'当前视图暂不支持预览，已复制路径：','当前视图暂不支持预览：','warning');
}

function fitInlineImageSize(
  image:TextViewImage,
  natural:{width:number;height:number}|null,
  small:boolean,
  outgoing:boolean
):{width:number;height:number}{
  const maxW=outgoing?(small?180:240):(small?260:380);
  const maxH=outgoing?(small?140:180):(small?200:280);
  const reqW=typeof image.width==='number' && Number.isFinite(image.width) && image.width>0?image.width:undefined;
  const reqH=typeof image.height==='number' && Number.isFinite(image.height) && image.height>0?image.height:undefined;
  if(reqW && reqH){
    const ratio=Math.min(1,maxW/reqW,maxH/reqH);
    return {
      width:Math.max(32,Math.round(reqW*ratio)),
      height:Math.max(32,Math.round(reqH*ratio))
    };
  }
  if(natural && natural.width>0 && natural.height>0){
    const baseW=reqW??(reqH?natural.width*(reqH/natural.height):natural.width);
    const baseH=reqH??(reqW?natural.height*(reqW/natural.width):natural.height);
    const ratio=Math.min(1,maxW/baseW,maxH/baseH);
    return {
      width:Math.max(48,Math.round(baseW*ratio)),
      height:Math.max(36,Math.round(baseH*ratio))
    };
  }
  return {
    width:reqW?Math.max(48,Math.min(maxW,Math.round(reqW))):(small?200:260),
    height:reqH?Math.max(36,Math.min(maxH,Math.round(reqH))):(small?124:164)
  };
}

function MarkdownInlineImage(p:{
  image:TextViewImage;
  context:TextViewImageContext;
  repo?:RepoStore;
  repoRoot?:string;
  small?:boolean;
  outgoing?:boolean;
}){
  const resolved=computed(()=>resolveMarkdownImage(p.image,buildMarkdownLinkContext(p.repo,p.repoRoot)));
  const previewScopeOpt=computed(()=>toPreviewScope(resolveScopedRepo(p.repo,p.repoRoot)));
  const imgFailed=linkedSignal(()=>{void p.image.src;void p.repoRoot;return false;});
  const naturalSize=linkedSignal<{width:number;height:number}|null>(()=>{void p.image.src;void p.repoRoot;return null;});
  const linked=()=>!!p.context.link?.url;

  effect(()=>{
    const target=resolved();
    const repo=p.repo;
    if(!repo || target.kind!=='image')return;
    if(target.source==='data' || target.source==='remote')return;
    if(repo.disconnected())return;
    const path=target.path;
    const source=target.source;
    const scope=previewScopeOpt();
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled || untracked(repo.disconnected))return;
      if(source==='board-file'){
        if(!untracked(repo.boardAttachments.previews)[path]){
          repo.boardAttachments.loadPreview(path);
        }
      }else if(!untracked(()=>resolveCachedPreviewThumbnail(repo,path,scope))){
        repo.loadMessagePreview(path,scope);
      }
    });
    return ()=>{cancelled=true;};
  });

  const previewSrc=computed(()=>{
    const target=resolved();
    if(target.kind!=='image' || imgFailed())return undefined;
    if(target.source==='data')return target.path;
    if(target.source==='remote')return canLoadRemoteImageDirectly()?target.path:undefined;
    return resolveCachedPreviewThumbnail(p.repo,target.path,previewScopeOpt());
  });

  const loading=computed(()=>{
    const target=resolved();
    const repo=p.repo;
    if(!repo || target.kind!=='image')return false;
    if(target.source==='data' || target.source==='remote')return false;
    const scope=previewScopeOpt();
    if(target.source==='board-file'){
      return repo.boardAttachments.previewLoading(target.path) || repo.messagePreviewLoading(target.path,scope);
    }
    return repo.messagePreviewLoading(target.path,scope);
  });

  const previewError=computed(()=>{
    const target=resolved();
    const repo=p.repo;
    if(!repo || target.kind!=='image')return '';
    if(target.source==='data' || target.source==='remote' || target.source==='board-file')return '';
    return repo.messagePreviewError(target.path,previewScopeOpt());
  });

  const titleText=()=>{
    const alt=p.image.alt?.trim();
    if(alt)return alt;
    const title=p.image.title?.trim();
    if(title)return title;
    const target=resolved();
    if(target.kind==='image')return target.name;
    return p.image.src || '图片';
  };

  const fallbackSubtitle=()=>{
    const target=resolved();
    if(target.kind==='blocked' || target.kind==='invalid')return target.reason;
    if(target.kind!=='image')return '图片预览不可用';
    if(linked())return '图片预览不可用 · 点击打开链接';
    if(target.source==='remote'){
      const host=remoteHostname(target.path);
      const actionHint=canLoadRemoteImageDirectly()?'外部图片 · 点击查看原图或重试':'外部图片 · 点击在浏览器打开';
      return (host?host+' · ':'')+actionHint;
    }
    if(p.repo?.disconnected())return '离线暂不可预览 · 联网后可查看';
    const err=previewError();
    if(err)return err+' · 点击查看原图或重试';
    return p.repo?'图片预览不可用 · 点击查看原图':'图片预览暂不可用';
  };

  const dims=computed(()=>fitInlineImageSize(p.image,naturalSize(),!!p.small,!!p.outgoing));
  const surfaceBg=()=>p.outgoing?color.codeBlockSurface:color.source;
  const borderColor=()=>linked()?color.tintAccentBorder:color.mediaTileBorder;

  const isExternalHint=()=>{
    const target=resolved();
    return linked() || (target.kind==='image' && target.source==='remote' && !canLoadRemoteImageDirectly());
  };

  return <If when={previewSrc()} else={
    <If when={loading()} else={
      <View testID="markdown-image-fallback"
        accessibilityLabel={titleText()+'，'+fallbackSubtitle()}
        class="flex-row items-center gap-2 rounded-[10px] overflow-hidden"
        style={{
          minWidth:168,
          maxWidth:p.small?260:340,
          paddingHorizontal:space.md,
          paddingVertical:space.sm,
          borderWidth:1,
          borderColor:borderColor(),
          backgroundColor:surfaceBg()
        }}>
        <View class="shrink-0">
          <Glyph name="image" size={16} tone="muted"/>
        </View>
        <View class="flex-1 gap-0.5" style={{minWidth:0}}>
          <Text class={`${typeClass.caption} font-medium text-foreground`}
            style={{numberOfLines:1,textOverflow:'ellipsis'}}>
            {titleText()}
          </Text>
          <Text class={`${typeClass.micro} text-muted-foreground`}
            style={{numberOfLines:1,textOverflow:'ellipsis'}}>
            {fallbackSubtitle()}
          </Text>
        </View>
        <View class="shrink-0">
          <Glyph name={isExternalHint()?'chevronRight':'expand'} size={12} tone="muted"/>
        </View>
      </View>
    }>
      <View testID="markdown-image-loading"
        accessibilityLabel={'正在加载图片 '+titleText()}
        class="items-center justify-center gap-2 rounded-[10px] overflow-hidden"
        style={{
          width:p.small?200:240,
          height:p.small?104:124,
          maxWidth:'100%',
          paddingHorizontal:space.md,
          borderWidth:1,
          borderColor:borderColor(),
          backgroundColor:surfaceBg()
        }}>
        <Spinner size={16} tone="muted"/>
        <Text class={`${typeClass.caption} text-muted-foreground text-center`}
          style={{maxWidth:'100%',numberOfLines:1,textOverflow:'ellipsis'}}>
          {titleText()}
        </Text>
      </View>
    </If>
  }>
    {src=><View testID="markdown-image-card"
      accessibilityLabel={titleText()}
      class="rounded-[10px] overflow-hidden"
      style={{
        width:dims().width,
        height:dims().height,
        maxWidth:'100%',
        borderWidth:1,
        borderColor:borderColor(),
        backgroundColor:surfaceBg(),
        boxShadow:softShadow()
      }}>
      <Image
        src={src()}
        onLoad={e=>{
          if(e.size.width>0 && e.size.height>0){
            naturalSize.set({width:e.size.width,height:e.size.height});
          }
        }}
        onError={()=>imgFailed.set(true)}
        style={{width:'100%',height:'100%',objectFit:'contain'}}
      />
    </View>}
  </If>;
}

function collectMarkdownGallery(
  body:string|undefined,
  doc:TextViewDocument|undefined,
  extensions:ReturnType<typeof prepareOutgoingSkills>|null|undefined,
  repo:RepoStore|undefined,
  repoRoot:string|undefined
):PreviewImage[]{
  let parsedDoc=doc;
  if(!parsedDoc && body){
    try{
      parsedDoc=TextView.parse(body,markdownOptions,extensions?.extensions);
    }catch{
      return [];
    }
  }
  if(!parsedDoc)return [];
  const extracted=collectDocumentImages(parsedDoc,{
    context:buildMarkdownLinkContext(repo,repoRoot),
    includeRemote:canLoadRemoteImageDirectly()
  });
  const scoped=resolveScopedRepo(repo,repoRoot);
  const scope=toPreviewScope(scoped);
  return extracted.map(img=>({
    name:img.name,
    path:img.path,
    thumbnail:resolveCachedPreviewThumbnail(repo,img.path,scope),
    ...(scoped.root?{root:scoped.root}:{}),
    ...(scoped.requirement?{requirement:scoped.requirement}:{})
  }));
}

function StreamingCaret(p:{small?:boolean}){
  const opacity=createAnimatedValue(0.88);
  const blinking=computed(()=>!reduceMotion() && isMotionLifecycleActive() && isMotionActive());
  let disposed=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    if(!blinking()){
      let active=true;
      queueMicrotask(()=>{if(active && !disposed)opacity.set(0.85);});
      return ()=>{active=false;};
    }
    let active=true;
    let loop:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      opacity.set(0.92);
      loop=Animated.loop(Animated.sequence([
        Animated.timing(opacity,{toValue:0.28,duration:480,easing:'easeInOut',frameRate:30}),
        Animated.timing(opacity,{toValue:0.92,duration:480,easing:'easeInOut',frameRate:30})
      ]));
      void loop.start();
    });
    return ()=>{
      active=false;
      loop?.stop();
    };
  });
  const height=()=>Math.round((p.small?typeScale.label.fontSize:chatType.body.fontSize)*fontScale());
  return <View testID="streaming-caret" accessible={false} class="bg-primary rounded-full"
    style={{
      width:2.5,
      height:height(),
      marginLeft:2,
      opacity:reduceMotion()?0.85:opacity,
      pointerEvents:'none'
    }}/>;
}

export function ReportBody(p:{
  body?:string;
  document?:TextViewDocument;
  small?:boolean;
  streaming?:boolean;
  finishing?:boolean;
  styles?:TextViewStyles;
  search?:MessageSearch;
  repo?:RepoStore;
  repoRoot?:string;
  onPreview?:OpenPreviewFn;
  onAfterNavigate?:()=>void;
  onPreviewCodeBlock?:(code:TextViewCodeBlock)=>void;
}){
  const markdown=computed(()=>p.body);
  const canPreviewBlock=()=>!!p.onPreviewCodeBlock && !p.streaming;
  const showCaret=computed(()=>!!p.streaming && !p.finishing);
  const plainCodeBlock=()=>usesAndroidPlainCodeBlock();
  const interactionOptions=():MarkdownInteractionOptions=>({
    repo:p.repo,
    repoRoot:p.repoRoot,
    onPreview:p.onPreview,
    onAfterNavigate:p.onAfterNavigate,
    collectGallery:()=>collectMarkdownGallery(untracked(markdown),p.document,null,p.repo,p.repoRoot)
  });
  return <TextView selectable markdown={markdown()} document={p.document} options={p.streaming?streamingOptions:markdownOptions}
    streamingCaret={showCaret()?<StreamingCaret small={p.small}/>:undefined}
    ref={p.search?.bind} searchMatches={p.search?.ranges()}
    styles={p.styles??markdownStyles(p.small)}
    renderCodeBlock={plainCodeBlock()?(block:TextViewCodeBlock)=>
      <AndroidCodeBlock block={block} small={p.small} onPreview={canPreviewBlock()?p.onPreviewCodeBlock:undefined}/>:undefined}
    codeBlockActions={plainCodeBlock()?undefined:canPreviewBlock()?codeBlockActionsWithCanvas:codeBlockActions}
    renderCodeBlockAction={plainCodeBlock()?undefined:canPreviewBlock()?renderCodeBlockActionContent:undefined}
    onCodeBlockAction={plainCodeBlock()?undefined:canPreviewBlock()?(e:TextViewCodeActionEvent)=>{
      if(e.id===CODE_BLOCK_PREVIEW_ACTION_ID)p.onPreviewCodeBlock?.(e.code);
    }:undefined}
    codeBlockScrollbar={platform.desktop} tableScrollbar={platform.desktop}
    renderImage={(image:TextViewImage,context:TextViewImageContext)=>
      <MarkdownInlineImage image={image} context={context} repo={p.repo} repoRoot={p.repoRoot} small={p.small}/>}
    onLinkPress={(e:TextViewLinkPressEvent)=>{void dispatchMarkdownLink(e.url,interactionOptions());}}
    onImagePress={e=>{void dispatchMarkdownImage(e.image,interactionOptions());}}/>;
}

function SendingSpinnerFade(p:{active:boolean;rowKey?:string;onHidden:()=>void}){
  const fade=createMotion();
  let fadeSeq=0;
  let fadeActive=false;
  let closed=false;
  cleanup(()=>{
    closed=true;
    fadeSeq++;
    if(fadeActive){
      fadeActive=false;
      queueMicrotask(()=>fade.stop());
    }
  });
  effect(()=>{
    const active=p.active;
    if(active){
      const seq=++fadeSeq;
      if(fadeActive){
        queueMicrotask(()=>{
          if(closed || seq!==fadeSeq || !fadeActive)return;
          fadeActive=false;
          fade.stop();
          fade.reset();
        });
      }
      return;
    }
    if(reduceMotion()){
      const seq=++fadeSeq;
      queueMicrotask(()=>{
        if(closed || seq!==fadeSeq || untracked(()=>p.active))return;
        if(fadeActive){
          fadeActive=false;
          fade.stop();
          fade.reset();
        }
        p.onHidden();
      });
      return;
    }
    const seq=++fadeSeq;
    queueMicrotask(()=>{
      if(closed || seq!==fadeSeq || untracked(()=>p.active))return;
      fadeActive=true;
      void fade.play({...motions.fadeOut,duration:motion.fast}).then(()=>{
        if(closed || seq!==fadeSeq || untracked(()=>p.active))return;
        fadeActive=false;
        p.onHidden();
        fade.reset();
      },()=>{});
    });
    return ()=>{
      if(seq===fadeSeq)fadeSeq++;
      if(fadeActive){
        fadeActive=false;
        queueMicrotask(()=>fade.stop());
      }
    };
  });
  return <View testID={p.rowKey?'message-sending-spinner-'+p.rowKey:'message-sending-spinner'} class="shrink-0" style={fade.style}>
    <StatusHint label="正在发送消息" trigger={<View class="py-1"><Spinner size={14} tone="muted"/></View>}/>
  </View>;
}

function SendingSpinner(p:{active:boolean;rowKey?:string}){
  let lastKey=untracked(()=>p.rowKey);
  let lastMounted=untracked(()=>p.active);
  const mounted=linkedSignal<boolean>(()=>{
    const rk=p.rowKey;
    const active=p.active;
    if(rk!==lastKey){
      lastKey=rk;
      lastMounted=active;
      return active;
    }
    if(active){
      lastMounted=true;
      return true;
    }
    if(reduceMotion()){
      lastMounted=false;
      return false;
    }
    return lastMounted;
  });
  return <If when={mounted()}>
    <SendingSpinnerFade active={p.active} rowKey={p.rowKey} onHidden={()=>{
      if(!untracked(()=>p.active)){lastMounted=false;mounted.set(false);}
    }}/>
  </If>;
}

type MessageSearch={bind:(ref:TextViewRef)=>void;ranges:()=>ReturnType<typeof matchRanges>|undefined};

export function Message(p:{rowKey?:string;searchTokens?:string[];role:string;avatarLabel?:string;badge?:string;body:string;streaming?:boolean;finishing?:boolean;outgoing?:boolean;skills?:ChatSkill[];task?:boolean;wide?:boolean;mobile?:boolean;time?:string;duration?:string;sending?:boolean;meta?:string;attachments?:(onLongPress?:()=>void)=>ReturnType<typeof View>|null;footerEnd?:()=>JSX.Element|null;onReuse?:()=>void;reuseDisabled?:boolean;hoverActions?:boolean;enter?:boolean;onEntered?:()=>void;initialSkill?:string;expandedSkill?:string;onSkillChange?:(name:string)=>void;repo?:RepoStore;repoRoot?:string;onPreview?:OpenPreviewFn;onAfterNavigate?:()=>void;canvases?:CanvasSummary[];activeCanvasId?:string;onOpenCanvas?:(canvasId:string)=>void;onOpenCanvasStage?:(canvasId:string)=>void;onPreviewCodeBlock?:(code:TextViewCodeBlock)=>void}){
  const openCanvasStage=()=>p.onOpenCanvasStage??(p.repo?(canvasId:string)=>{p.repo!.enterCanvasStage(canvasId);}:undefined);
  const activeStageCanvasId=()=>p.repo?.mainView()==='canvas'?(p.repo.stageCanvasId()??''):'';
  const localExpandedSkill=linkedSignal(()=>{
    void p.rowKey;
    return untracked(()=>p.initialSkill??'');
  });
  const expandedSkill=()=>p.expandedSkill!==undefined?p.expandedSkill:localExpandedSkill();
  const copied=linkedSignal(()=>{void p.rowKey;return false;});
  const copying=linkedSignal(()=>{void p.rowKey;return false;});
  const bubbleMenuOpen=linkedSignal(()=>{void p.rowKey;return false;});
  const enterOpacity=createAnimatedValue(1);
  const enterLift=createAnimatedValue(0);
  const copyPop=createAnimatedValue(1);
  let copyTimer:ReturnType<typeof setTimeout>|undefined;
  let closed=false;
  cleanup(()=>{closed=true;if(copyTimer)clearTimeout(copyTimer);});

  let boundRowKey=untracked(()=>p.rowKey);
  effect(()=>{
    const rk=p.rowKey;
    if(rk===boundRowKey)return;
    boundRowKey=rk;
    if(copyTimer){clearTimeout(copyTimer);copyTimer=undefined;}
  });

  let animatedKey:string|symbol|undefined;
  let enterDirty=false;
  const fallbackEnterKey=Symbol('enter');
  effect(()=>{
    const rk=p.rowKey??fallbackEnterKey;
    const shouldEnter=!!p.enter;
    if(!shouldEnter || animatedKey===rk)return;
    animatedKey=rk;
    p.onEntered?.();
    if(reduceMotion()){
      if(enterDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || closed)return;
          enterDirty=false;
          enterOpacity.set(1);
          enterLift.set(0);
        });
        return ()=>{active=false;};
      }
      return;
    }
    const outgoing=untracked(()=>!!p.outgoing);
    let active=true;
    let started=false;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || closed)return;
      started=true;
      enterDirty=true;
      enterOpacity.set(0);
      enterLift.set(outgoing?6:4);
      anim=Animated.parallel([
        Animated.timing(enterOpacity,{toValue:1,duration:160,easing:'easeOut'}),
        Animated.timing(enterLift,{toValue:0,duration:180,easing:'easeOut'})
      ]);
      void anim.start();
    });
    return ()=>{
      active=false;
      anim?.stop();
      if(started){
        enterDirty=false;
        queueMicrotask(()=>{
          if(!closed){enterOpacity.set(1);enterLift.set(0);}
        });
      }
    };
  });
  let wasCopied=untracked(copied);
  effect(()=>{
    const nowCopied=copied();
    const justCopied=nowCopied && !wasCopied;
    wasCopied=nowCopied;
    if(!justCopied || reduceMotion())return;
    let active=true;
    let started=false;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || closed)return;
      started=true;
      copyPop.set(0.72);
      anim=Animated.spring(copyPop,{toValue:1,...spring.tactile});
      void anim.start();
    });
    return ()=>{
      active=false;
      anim?.stop();
      if(started)queueMicrotask(()=>{if(!closed)copyPop.set(1);});
    };
  });
  const keepActionsVisible=()=>!p.hoverActions || copying() || copied();

  async function copyBody(){
    if(copying())return;
    const keyAtStart=untracked(()=>p.rowKey);
    copying.set(true);
    try{await Clipboard.writeText(p.body);}
    catch(e){pushToast('复制失败：'+formatAccessError(e),'danger');return;}
    finally{if(untracked(()=>p.rowKey)===keyAtStart)copying.set(false);}
    if(closed || untracked(()=>p.rowKey)!==keyAtStart)return;
    copied.set(true);
    hapticNotify('success');
    if(copyTimer)clearTimeout(copyTimer);
    copyTimer=setTimeout(()=>{copyTimer=undefined;if(untracked(()=>p.rowKey)===keyAtStart)copied.set(false);},1600);
  }
  const leadingOutgoing=computed(()=>{
    if(!p.outgoing || !p.skills?.length || !p.body.startsWith('$')){
      return {skills:[] as ChatSkill[],body:p.body};
    }
    const split=splitLeadingSkills(p.body+' ',p.skills);
    if(!split.skills.length)return {skills:[] as ChatSkill[],body:p.body};
    return {
      skills:split.skills,
      body:p.body.slice(Math.min(split.prefix.length,p.body.length))
    };
  });
  const leadingSkills=()=>leadingOutgoing().skills;
  const outgoingText=()=>leadingOutgoing().body;
  const outgoingSkills=computed(()=>{
    const text=outgoingText();
    return p.outgoing && p.skills?.length && text.includes('$')?prepareOutgoingSkills(text,p.skills):null;
  });
  const hasOutgoingSkills=computed(()=>leadingSkills().length>0 || !!outgoingSkills());
  let textRef:TextViewRef|undefined;
  const search:MessageSearch={
    bind:ref=>{
      textRef=ref;
      const first=untracked(search.ranges)?.[0];
      if(first)ref.revealRange(first);
    },
    ranges:computed(()=>{
      if(!p.searchTokens?.length)return;
      const skills=p.outgoing?outgoingSkills():undefined;
      const markdown=p.outgoing?skills?.markdown??outgoingText():p.body;
      const doc=TextView.parse(markdown,markdownOptions,skills?.extensions);
      return matchRanges(TextView.plainText(doc),p.searchTokens);
    })
  };
  effect(()=>{
    const first=search.ranges()?.[0];
    if(first)textRef?.revealRange(first);
  });
  const activeSkill=computed(()=>{
    const name=expandedSkill();
    if(!name || !p.skills?.length)return undefined;
    return p.skills.find(skill=>skill.name===name);
  });
  type DetailSkillState={rowKey?:string;skill?:ChatSkill};
  const detailSkillState=computed<DetailSkillState>((previous:DetailSkillState|undefined)=>{
    const rk=p.rowKey;
    const current=activeSkill();
    if(current)return {rowKey:rk,skill:current};
    return previous && previous.rowKey===rk?previous:{rowKey:rk,skill:undefined};
  });
  const detailSkill=()=>detailSkillState().skill;
  function toggleSkill(name:string){
    const next=expandedSkill()===name?'':name;
    if(p.expandedSkill===undefined)localExpandedSkill.set(next);
    p.onSkillChange?.(next);
  }

  const reuseTouchDim=()=>!p.wide && mobileTouchSize()?36:undefined;
  const reuseHitSlop=()=>{
    const touch=mobileTouchSize();
    if(!touch)return {top:2,bottom:2,left:1,right:1};
    const dim=reuseTouchDim()??24;
    const y=Math.min(6,Math.max(4,Math.ceil((touch-dim)/2)));
    return {top:y,bottom:y,left:1,right:1};
  };
  const reuseDisabled=()=>!!p.reuseDisabled;
  function pressReuse(){
    if(reuseDisabled())return;
    p.onReuse?.();
  }
  function openBubbleMenu(){
    if(bubbleMenuOpen())return;
    triggerImpactHaptic();
    bubbleMenuOpen.set(true);
  }
  function closeBubbleMenu(){
    bubbleMenuOpen.set(false);
  }
  function selectBubbleCopy(){
    triggerSelectionHaptic();
    closeBubbleMenu();
    void copyBody();
  }
  function selectBubbleReuse(){
    if(reuseDisabled())return;
    triggerSelectionHaptic();
    closeBubbleMenu();
    pressReuse();
  }

  function actionBar(){
    return <View class="shrink-0 flex-row items-center gap-1"
      classList={{'opacity-0 group-hover:opacity-100 group-focus-within:opacity-100':!keepActionsVisible()}}
      style={{
        minHeight:reuseTouchDim()??24,
        ...(reduceMotion()?{}:{transitionProperty:'opacity',transitionDuration:motion.instant,transitionTimingFunction:easeOutCurve})}}>
      <View style={reduceMotion()?undefined:{transform:[{scale:copyPop}]}}>
        <CompactIconButton wide={p.wide} icon={copied()?'check':'copy'} busy={copying()} label={copying()?'正在复制':copied()?'已复制':'复制内容'}
          tone={copied() && !copying()?'success':'muted'} text={copied() && !copying()?'已复制':undefined} onPress={copyBody}/>
      </View>
      <If when={!!p.onReuse}>
        <Button disabled={reuseDisabled()} accessibilityLabel="放入输入框编辑" tooltip={tooltip('填入草稿')} hitSlop={reuseHitSlop()}
          onPress={pressReuse}
          class={'flex-row items-center justify-center gap-1 px-2 py-1 rounded-md hover:bg-muted active:bg-accent disabled:opacity-45 '+focusRingClass}
          activeStyle={reuseDisabled()?undefined:pressScale(true)}
          style={{minHeight:reuseTouchDim()??24,minWidth:reuseTouchDim(),...pressTransition(true)}}>
          <Glyph name="reuse" tone="muted"/>
        </Button>
      </If>
    </View>;
  }
  const displayRole=()=>p.role||(p.task?'子任务':'协调员');
  const headerTime=()=>{
    const time=p.time?.trim();
    const duration=p.duration?.trim();
    if(time && duration)return `${time} · 用时 ${duration}`;
    if(time)return time;
    if(duration)return `用时 ${duration}`;
    return '';
  };
  const tid=(name:string)=>p.rowKey?name+'-'+p.rowKey:name;
  function outgoingBody(){
    const compactBadge=()=>!!p.mobile || !p.wide;
    const hasBody=()=>outgoingText().length>0;
    const plainCodeBlock=()=>usesAndroidPlainCodeBlock();
    return <View style={{minWidth:0,maxWidth:'100%'}}>
      <If when={leadingSkills().length>0}>
        <View style={{marginBottom:hasBody()?space.sm:0}}>
          <SkillBadgeStrip id={p.rowKey} skills={leadingSkills()} expandedName={expandedSkill()} compact={compactBadge()} onToggle={toggleSkill}/>
        </View>
      </If>
      <If when={hasBody()}>
        <TextView testID={tid('message-outgoing-text')} selectable={!p.mobile} markdown={outgoingSkills()?.markdown??outgoingText()} options={markdownOptions} styles={markdownStyles(false,true)}
          ref={search.bind} searchMatches={search.ranges()}
          renderCodeBlock={plainCodeBlock()?(block:TextViewCodeBlock)=>
            <AndroidCodeBlock block={block} outgoing onPreview={p.onPreviewCodeBlock}/>:undefined}
          codeBlockActions={plainCodeBlock()?undefined:p.onPreviewCodeBlock?codeBlockActionsWithCanvas:codeBlockActions}
          renderCodeBlockAction={plainCodeBlock()?undefined:p.onPreviewCodeBlock?renderCodeBlockActionContent:undefined}
          onCodeBlockAction={plainCodeBlock()?undefined:p.onPreviewCodeBlock?(e:TextViewCodeActionEvent)=>{
            if(e.id===CODE_BLOCK_PREVIEW_ACTION_ID)p.onPreviewCodeBlock?.(e.code);
          }:undefined}
          codeBlockScrollbar={platform.desktop} tableScrollbar={platform.desktop}
          renderImage={(image:TextViewImage,context:TextViewImageContext)=>
            <MarkdownInlineImage image={image} context={context} repo={p.repo} repoRoot={p.repoRoot} outgoing/>}
          onLinkPress={(e:TextViewLinkPressEvent)=>{
            void dispatchMarkdownLink(e.url,{
              repo:p.repo,
              repoRoot:p.repoRoot,
              onPreview:p.onPreview,
              onAfterNavigate:p.onAfterNavigate,
              collectGallery:()=>collectMarkdownGallery(outgoingSkills()?.markdown??outgoingText(),undefined,outgoingSkills(),p.repo,p.repoRoot)
            });
          }}
          onImagePress={e=>{
            void dispatchMarkdownImage(e.image,{
              repo:p.repo,
              repoRoot:p.repoRoot,
              onPreview:p.onPreview,
              onAfterNavigate:p.onAfterNavigate,
              collectGallery:()=>collectMarkdownGallery(outgoingSkills()?.markdown??outgoingText(),undefined,outgoingSkills(),p.repo,p.repoRoot)
            });
          }}
          extensions={outgoingSkills()?.extensions}
          renderCustom={node=>{
            const raw=node.text??'';
            const hit=outgoingSkills()?.byToken.get(raw);
            if(!hit)return <Text class="text-foreground" style={chatType.body}>{raw}</Text>;
            const expanded=()=>expandedSkill()===hit.skill.name;
            return <Text class="text-foreground" style={chatType.body}>
              <InlineSkillBadge skill={hit.skill} expanded={expanded()} size={chatType.body.fontSize}
                onPress={()=>toggleSkill(hit.skill.name)}/>
            </Text>;
          }}/>
      </If>
      <If when={hasOutgoingSkills()}>
        <Collapsible open={!!activeSkill()} reveal revealSpring={spring.fluid} content={
          <If when={detailSkill()}>
            {skill=><View class="pt-2">
              <SkillDetailCard id={p.rowKey} skill={skill()} compact={compactBadge()}/>
            </View>}
          </If>
        }/>
      </If>
    </View>;
  }

  return <If when={p.outgoing} else={
    <View class="group self-stretch gap-1" style={{maxWidth:'100%',minWidth:0,...(reduceMotion()?{}:{opacity:enterOpacity,transform:[{translateY:enterLift}]})}}>
      <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
        <View style={{flexShrink:1,minWidth:0,maxWidth:p.meta?'52%':'78%'}}>
          <Text class="text-foreground"
            style={{...chatType.role,fontWeight:p.wide?chatType.role.fontWeight:700,numberOfLines:1,textOverflow:'ellipsis'}}>
            {displayRole()}
          </Text>
        </View>
        <If when={p.badge}>
          {badge=><View class="shrink-0 px-2 rounded"
            classList={{'bg-task-avatar/80':!!p.task,'bg-lead-avatar/80':!p.task}}>
            <Text class={`${typeClass.micro} font-medium`}
              classList={{'text-task-ink':!!p.task,'text-lead-ink':!p.task}}
              style={tabular}>{badge()}</Text>
          </View>}
        </If>
        <If when={headerTime()}>{text=><Text testID={tid('message-header-time')} class="text-muted-foreground" style={{...chatType.meta,...tabular,maxWidth:'100%'}}>{text()}</Text>}</If>
        <View class="flex-1" style={{minWidth:0}}>
          <If when={p.meta}>{meta=><Text class={captionClass} style={{numberOfLines:1,textOverflow:'ellipsis'}}>{meta()}</Text>}</If>
        </View>
      </View>
      <ReportBody body={p.body} streaming={p.streaming} finishing={p.finishing} search={search} repo={p.repo} repoRoot={p.repoRoot} onPreview={p.onPreview} onAfterNavigate={p.onAfterNavigate} onPreviewCodeBlock={p.streaming?undefined:p.onPreviewCodeBlock}/>
      {p.attachments?.()}
      <If when={!!p.canvases?.length && (!!p.onOpenCanvas || !!openCanvasStage())}>
        <MessageCanvasCards canvases={p.canvases!} activeCanvasId={p.activeCanvasId} activeStageCanvasId={activeStageCanvasId()} mobile={p.mobile} onOpenCanvas={p.onOpenCanvas} onOpenCanvasStage={openCanvasStage()}/>
      </If>
      <If when={!p.streaming || !!p.footerEnd}>
        <View testID={tid('message-incoming-footer')} class="self-stretch flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
          <If when={!p.streaming}>{actionBar()}</If>
          <If when={!!p.footerEnd}>
            <View class="shrink-0">{p.footerEnd?.()}</View>
          </If>
        </View>
      </If>
    </View>
  }>
    <View class="group self-stretch gap-1 items-end" style={{maxWidth:'100%',minWidth:0,...(reduceMotion()?{}:{opacity:enterOpacity,transform:[{translateY:enterLift}]})}}>
      <View class="self-stretch flex-row items-center justify-end gap-2" style={{maxWidth:'100%',minWidth:0}}>
        <SendingSpinner active={!!p.sending} rowKey={p.rowKey}/>
        <View style={{flexShrink:1,maxWidth:'76%',minWidth:0}}>
          <If when={!!p.mobile} else={
            <View style={{maxWidth:'100%',minWidth:0}}>
              <If when={!!p.body}>
                <View testID={tid('message-outgoing-bubble')} class={`bg-user-bubble rounded-2xl ${layoutSpace.rowPad}`} style={{alignSelf:'flex-end',borderBottomRightRadius:5,maxWidth:'100%',minWidth:0,...userBubbleSurface()}}>
                  {outgoingBody()}
                </View>
              </If>
              {p.attachments?.()}
            </View>
          }>
            <AppPopover
              open={bubbleMenuOpen()}
              onOpenChange={e=>{
                if(e.reason==='triggerPress')return;
                bubbleMenuOpen.set(e.open);
              }}
              placement="top"
              align="end"
              offset={space.sm}
              margin={space.md}
              padding={space.xs}
              popupStyle={{borderRadius:radius.popup}}
              style={{maxWidth:'100%',minWidth:0}}
              trigger={
                <View style={{maxWidth:'100%',minWidth:0}}>
                  <View
                    testID={tid('message-outgoing-bubble')}
                    onLongPress={openBubbleMenu}
                    class="bg-user-bubble rounded-2xl px-4 py-2"
                    style={{borderBottomRightRadius:5,maxWidth:'100%',minWidth:0,...userBubbleSurface()}}>
                    <If when={!!p.body}>{outgoingBody()}</If>
                    {p.attachments?.(openBubbleMenu)}
                  </View>
                </View>
              }>
              <View testID={tid('message-bubble-menu')} class="flex-row items-center gap-1">
                <If when={!!p.body || !p.onReuse}>
                  <Button
                    disabled={copying()}
                    accessibilityLabel={copying()?'正在复制':'复制内容'}
                    onPress={selectBubbleCopy}
                    class={`flex-row items-center justify-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} rounded-lg hover:bg-muted active:bg-accent disabled:opacity-45 ${focusRingClass}`}
                    activeStyle={copying()?undefined:pressScale()}
                    style={{minHeight:mobileTouchSize()??40,borderRadius:radius.md,...pressTransition()}}>
                    <Glyph name={copied()?'check':'copy'} size={15} tone={copied()?'success':'default'}/>
                    <Text class={`${typeClass.label} text-foreground`}>
                      {copying()?'正在复制':'复制'}
                    </Text>
                  </Button>
                </If>
                <If when={!!p.onReuse}>
                  <>
                    <If when={!!p.body}>
                      <View accessible={false} class="bg-border/75" style={{width:1,height:16}}/>
                    </If>
                    <Button
                      disabled={reuseDisabled()}
                      accessibilityLabel="放入输入框编辑"
                      onPress={selectBubbleReuse}
                      class={`flex-row items-center justify-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} rounded-lg hover:bg-muted active:bg-accent disabled:opacity-45 ${focusRingClass}`}
                      activeStyle={reuseDisabled()?undefined:pressScale()}
                      style={{minHeight:mobileTouchSize()??40,borderRadius:radius.md,...pressTransition()}}>
                      <Glyph name="reuse" size={15} tone={reuseDisabled()?'muted':'default'}/>
                      <Text class={typeClass.label} classList={{'text-muted-foreground':reuseDisabled(),'text-foreground':!reuseDisabled()}}>
                        填入草稿
                      </Text>
                    </Button>
                  </>
                </If>
              </View>
            </AppPopover>
          </If>
        </View>
      </View>
      <If when={!!p.canvases?.length && (!!p.onOpenCanvas || !!openCanvasStage())}>
        <View style={{width:'100%',maxWidth:p.mobile?'100%':'76%',minWidth:0}}>
          <MessageCanvasCards canvases={p.canvases!} activeCanvasId={p.activeCanvasId} activeStageCanvasId={activeStageCanvasId()} mobile={p.mobile} onOpenCanvas={p.onOpenCanvas} onOpenCanvasStage={openCanvasStage()}/>
        </View>
      </If>
      <If when={!p.mobile || !!p.meta || !!p.time || !!p.footerEnd}>
        <View testID={tid('message-outgoing-footer')} class="flex-row flex-wrap items-center justify-end gap-2" style={{maxWidth:'100%',minWidth:0,minHeight:p.mobile?16:24}}>
          <If when={!p.mobile}>{actionBar()}</If>
          <If when={p.meta}>{meta=><Text class="text-muted-foreground" style={{...chatType.meta,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{meta()}</Text>}</If>
          <If when={p.time}>{time=><Text testID={tid('message-outgoing-time')} class="shrink-0 text-muted-foreground" style={metaTabular}>{time()}</Text>}</If>
          <If when={!!p.footerEnd}>
            <View class="shrink-0">{p.footerEnd?.()}</View>
          </If>
        </View>
      </If>
    </View>
  </If>;
}
