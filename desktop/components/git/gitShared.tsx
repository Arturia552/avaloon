import {Animated,cleanup,computed,createAnimatedValue,effect,linkedSignal,platform,reduceMotion,resource,signal,Text,untracked,View,type CompositeAnimation,type ViewStyle} from 'nsh';
import {Button,type DiffHunk,type DiffViewRef} from 'nsh/base';
import type {GitChangeStatus} from '../../../shared/git';
import {formatAccessError} from '../../../shared/request';
import {
  Action,AppSwitch,CompactIconButton,DiffView,EmptyState,Glyph,IconButton,SkeletonBlock,StatusDot,
  captionClass,codeFont,color,createDelayedReveal,elevatedShadow,focusRingClass,formatMessageTime,hapticImpact,
  layoutSpace,mobileGlassIslandSurface,mobileMinimalCardSurface,mobileControlMetrics,motion,
  pushToast,radius,space,spring,supportsDesktopBackdropBlur,tabular,textScale,typeClass,
  type DiffLineRange,type SemanticTone
} from '../../../shared/ui';
import {createDiffViewIndex,lineSpan,selectedLineCodeReference} from '../../store/diffReference';
import type {RepoStore} from '../../store/repoStore';
import {splitPathParts} from '../inspectorShared';
import {diffContentBottomInset,diffSelectLineOnPress} from '../RepoInspectorDiff';

export function gitCardClass(mobileGlass?:boolean,_compact?:boolean):string{
  if(mobileGlass || !platform.desktop)return layoutSpace.cardPadMobile;
  return `rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop}`;
}

export function gitCardStyle(mobileGlass?:boolean,tone:'default'|'muted'|'danger'='default'):ViewStyle|undefined{
  if(mobileGlass || !platform.desktop){
    return mobileMinimalCardSurface({tone,radius:tone==='danger'?16:20});
  }
  if(tone==='danger'){
    return {backgroundColor:color.tintDanger,borderColor:color.tintDangerBorder};
  }
  if(tone==='muted'){
    return {backgroundColor:color.surfaceSubtle};
  }
  return undefined;
}

export function gitSubCardClass(mobileGlass?:boolean):string{
  if(mobileGlass || !platform.desktop)return layoutSpace.rowPad;
  return `rounded-lg border border-border/70 bg-sidebar/55 ${layoutSpace.rowPad}`;
}

export function gitSubCardStyle(mobileGlass?:boolean):ViewStyle|undefined{
  if(mobileGlass || !platform.desktop){
    return mobileMinimalCardSurface({level:'inset'});
  }
  return undefined;
}

export function gitListCardClass(mobileGlass?:boolean,active?:boolean,interactive?:boolean):string{
  if(mobileGlass || !platform.desktop)return layoutSpace.cardPadMobile;
  const hover=!active && interactive?' hover:bg-muted/60':'';
  return `rounded-[10px] border ${layoutSpace.cardPadDesktop} `
    +(active?'bg-card border-ring/60':'bg-card border-border/75'+hover);
}

export function gitListCardStyle(mobileGlass?:boolean,active?:boolean):ViewStyle|undefined{
  if(!mobileGlass && platform.desktop)return undefined;
  if(active){
    return {
      ...mobileMinimalCardSurface({level:'row'}),
      borderWidth:1,
      borderColor:color.tintAccentBorderStrong
    };
  }
  return mobileMinimalCardSurface({level:'row'});
}

const DIFF_SKELETON_WIDTHS:readonly `${number}%`[]=['44%','78%','64%','88%','52%','72%','38%','82%'];

export function GitDiffSkeleton(p:{mobileGlass?:boolean;testID?:string}){
  return <View testID={p.testID}
    class={`flex-1 overflow-hidden ${gitCardClass(p.mobileGlass)} ${layoutSpace.cardGap}`}
    style={{minWidth:0,minHeight:0,...gitCardStyle(p.mobileGlass)}}>
    <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap} pb-2 border-b border-border/60`}>
      <SkeletonBlock width="46%" height={14}/>
      <SkeletonBlock width={68} height={14}/>
    </View>
    <View class={layoutSpace.inlineGap} style={{minWidth:0}}>
      <Each of={DIFF_SKELETON_WIDTHS} key={(_,idx)=>idx}>{w=><View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
        <SkeletonBlock width={28} height={12}/>
        <SkeletonBlock width={w()} height={13}/>
      </View>}</Each>
    </View>
  </View>;
}

export function gitChangeBadge(status:GitChangeStatus):{label:string;short:string;bg:string;text:string}{
  switch(status){
    case 'A':return {label:'新增',short:'A',bg:'bg-success/12',text:'text-success'};
    case 'D':return {label:'删除',short:'D',bg:'bg-destructive/12',text:'text-destructive'};
    case 'R':return {label:'重命名',short:'R',bg:'bg-primary/12',text:'text-primary'};
    case 'C':return {label:'复制',short:'C',bg:'bg-primary/12',text:'text-primary'};
    case 'U':return {label:'冲突',short:'U',bg:'bg-destructive/12',text:'text-destructive'};
    case '?':return {label:'未跟踪',short:'?',bg:'bg-muted/80',text:'text-muted-foreground'};
    default:return {label:'修改',short:'M',bg:'bg-warning/12',text:'text-warning'};
  }
}

export function formatIsoTime(iso?:string,timeZone?:string):string{
  if(!iso)return '';
  const ms=Date.parse(iso);
  if(!Number.isFinite(ms))return iso;
  return formatMessageTime(ms,undefined,timeZone);
}

export function quoteTextToChat(repo:RepoStore,quoteText:string,compact?:boolean):boolean{
  const text=quoteText.trim();
  if(!text || repo.readOnly())return false;
  const prev=repo.draftValue();
  const next=!prev.trim()
    ? text
    : prev.includes(text)
      ? prev
      : prev+'\n\n'+text;
  repo.setDraftValue(next,true);
  hapticImpact('light');
  pushToast('已引用到对话输入框','success');
  if(compact)repo.closeInspector();
  repo.focusComposer();
  return true;
}

export function GitNoticeBanner(p:{
  tone:'warning'|'danger'|'muted'|'primary';
  text:string;
  actionLabel?:string;
  onAction?:()=>void;
  compact?:boolean;
  mobileGlass?:boolean;
  testID?:string;
}){
  const mobileBanner=()=>!!p.mobileGlass || !platform.desktop;
  const surface=():ViewStyle=>{
    if(mobileBanner()){
      if(p.tone==='danger')return mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16});
      if(p.tone==='muted')return mobileMinimalCardSurface({level:'inset',radius:16});
      if(p.tone==='warning')return {borderRadius:16,backgroundColor:color.tintWarning,borderWidth:1,borderColor:color.tintWarningBorder};
      return {borderRadius:16,backgroundColor:color.tintAccentSubtle,borderWidth:1,borderColor:color.tintAccentBorder};
    }
    if(p.tone==='danger')return {backgroundColor:color.tintDanger,borderWidth:1,borderColor:color.tintDangerBorder};
    if(p.tone==='warning')return {backgroundColor:color.tintWarning,borderWidth:1,borderColor:color.tintWarningBorder};
    if(p.tone==='primary')return {backgroundColor:color.tintAccentSubtle,borderWidth:1,borderColor:color.tintAccentBorder};
    return {backgroundColor:color.surfaceSubtle,borderWidth:1,borderColor:color.surfaceHairline};
  };
  const dotTone=():SemanticTone=>p.tone;
  const textCls=()=>p.tone==='danger'?'text-destructive':p.tone==='warning'?'text-foreground/90':'text-foreground';
  return <View testID={p.testID}
    class={`flex-row items-center justify-between ${layoutSpace.inlineGap} ${mobileBanner()?'':'rounded-[10px] '}${layoutSpace.rowPad}`}
    style={{minWidth:0,...surface()}}>
    <View class={`flex-1 flex-row items-start ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
      <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone={dotTone()}/></View>
      <Text accessibilityLiveRegion={p.tone==='danger'?'polite':undefined}
        class={`flex-1 ${typeClass.caption} ${textCls()}`} style={{minWidth:0,userSelect:'text'}}>
        {p.text}
      </Text>
    </View>
    <If when={!!p.actionLabel && !!p.onAction}>
      <View class="shrink-0">
        <Action size={mobileBanner()?'md':'sm'} compact={!mobileBanner()} variant="secondary" touch={mobileBanner()}
          label={p.actionLabel!} onPress={p.onAction}/>
      </View>
    </If>
  </View>;
}

export function GitStatPair(p:{added:number;removed:number;binary?:boolean;compact?:boolean}){
  const minW=()=>Math.round((p.compact?24:28)*textScale());
  return <If when={!!p.binary && p.added===0 && p.removed===0} else={
    <View class={`shrink-0 flex-row items-center ${layoutSpace.inlineGap}`}>
      <If when={p.added>0}>
        <Text class={`${typeClass.caption} text-success font-medium`}
          style={{...tabular,minWidth:minW(),textAlign:'right'}}>
          {'+'+p.added}
        </Text>
      </If>
      <If when={p.removed>0}>
        <Text class={`${typeClass.caption} text-destructive font-medium`}
          style={{...tabular,minWidth:minW(),textAlign:'right'}}>
          {'-'+p.removed}
        </Text>
      </If>
    </View>
  }>
    <Text class={captionClass}>二进制</Text>
  </If>;
}

export function GitDiffViewer(p:{
  repo:RepoStore;
  patch:string;
  path?:string;
  loading?:boolean;
  error?:string;
  truncated?:boolean;
  emptyText?:string;
  compact?:boolean;
  mobileGlass?:boolean;
  bottomInset?:()=>number;
  onRetry?:()=>void;
  onOpenFullFile?:(path:string)=>void;
}){
  const r=p.repo;
  const ignoreWhitespace=signal(false);
  const view=signal<DiffViewRef|undefined>(undefined);
  let latestView:DiffViewRef|undefined;
  let disposed=false;
  cleanup(()=>{disposed=true;});

  const selection=linkedSignal<DiffLineRange|null>(()=>{
    void p.patch;
    void p.path;
    return null;
  });

  const scope=computed(()=>{
    const current=view();
    const text=p.patch;
    const path=p.path??'';
    if(!current || !text)return null;
    ignoreWhitespace();
    return createDiffViewIndex(current,text,path);
  });

  effect(()=>{
    const doc=scope();
    return ()=>doc?.dispose();
  });

  const selectedSource=resource(
    ()=>{
      const doc=scope();
      const range=selection();
      return doc && range?{doc,range:{side:range.side,start:range.start,end:range.end}}:false as const;
    },
    async(q,{signal:abort})=>{
      const list=await q.doc.files();
      if(abort.aborted || q.doc!==scope())return null;
      const source=await q.doc.source(q.range,list);
      return {q,source,list};
    }
  );

  const selectionInfo=computed(()=>{
    const doc=scope();
    const range=selection();
    const value=selectedSource();
    if(!doc || !range || !value || value.q.doc!==doc
      || value.q.range.side!==range.side
      || value.q.range.start!==range.start
      || value.q.range.end!==range.end)return null;
    const count=range.end-range.start+1;
    const {source,list}=value;
    const contiguous=source && source.endLine-source.startLine+1===count;
    const ref=contiguous?null:doc.index(list).lineCodeReference(range);
    const path=source?.path??ref?.path;
    const fullLabel=ref?.label??(source?lineSpan(source.path,source.startLine,source.endLine):'');
    const suffix=path?' · '+splitPathParts(path).name+fullLabel.slice(path.length):'';
    return {summary:'已选 '+count+' 行'+suffix,source,ref,contiguous,side:range.side};
  });

  const referencing=signal<number|null>(null);

  async function reference(hunk?:DiffHunk){
    const doc=scope();
    if(disposed || !doc || referencing()!==null || r.readOnly())return;
    referencing.set(hunk?.index??-1);
    const range=selection();
    const key=r.draftKey();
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
      if(p.compact)r.closeInspector();
      r.focusComposer();
    }catch(e){
      if(!disposed)pushToast(formatAccessError(e,'引用代码失败'),'danger');
    }finally{
      if(!disposed)referencing.set(null);
    }
  }

  const hasSelection=computed(()=>!!selection());
  const isTouch=()=>r.mobile || !platform.desktop;
  const mobileCard=()=>!!p.mobileGlass || !platform.desktop;
  const showDiffSkeleton=createDelayedReveal(()=>!!p.loading && !p.patch);
  const bottomInset=computed(()=>diffContentBottomInset(!!p.mobileGlass,p.bottomInset?.()??0,hasSelection()));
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

  return <View class={`flex-1 relative ${layoutSpace.inlineGap}`} style={{minWidth:0,minHeight:0}}>
    <If when={!!p.patch}>
      <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`} style={{flexShrink:0,minWidth:0}}>
        <AppSwitch compact accessibilityLabel="忽略空白差异" checked={ignoreWhitespace()} disabled={referencing()!==null}
          onChange={e=>{
            view()?.setSelectedLines(null);
            selection.set(null);
            ignoreWhitespace.set(e.checked);
          }}>
          <Text class={captionClass}>忽略空白</Text>
        </AppSwitch>
        <View class={`shrink-0 flex-row items-center ${layoutSpace.tightGap}`}>
          <CompactIconButton size={isTouch()?'sm':'md'} icon="chevronUp" label="上一处改动" onPress={()=>void view()?.previousHunk()}/>
          <CompactIconButton size={isTouch()?'sm':'md'} icon="chevronDown" label="下一处改动" onPress={()=>void view()?.nextHunk()}/>
        </View>
      </View>
    </If>

    <If when={!!p.truncated}>
      <GitNoticeBanner tone="warning" compact={p.compact} mobileGlass={p.mobileGlass}
        text="差异较长已截断，可选择单个文件查看完整差异。"/>
    </If>

    <If when={showDiffSkeleton()}>
      <GitDiffSkeleton mobileGlass={p.mobileGlass} testID="git-diff-loading"/>
    </If>

    <If when={!!p.error && !p.loading}>
      <GitNoticeBanner tone="danger" compact={p.compact} mobileGlass={p.mobileGlass} text={p.error!}
        actionLabel={p.onRetry?'重试':undefined} onAction={p.onRetry}/>
    </If>

    <If when={!p.loading && !p.error && !p.patch}>
      <View class={`flex-1 items-center justify-center ${gitCardClass(p.mobileGlass)}`}
        style={gitCardStyle(p.mobileGlass,'muted')}>
        <EmptyState compact icon="fileDiff" title={p.emptyText??'暂无文本差异'}/>
      </View>
    </If>

    <If when={!!p.patch}>
      <View class={'flex-1 overflow-hidden '+(mobileCard()?'':'bg-card border border-border rounded-[10px]')}
        style={mobileCard()
          ? {...mobileMinimalCardSurface({radius:20}),borderBottomLeftRadius:0,borderBottomRightRadius:0,borderBottomWidth:0,minWidth:0,minHeight:0}
          : {minWidth:0,minHeight:0}}>
        <DiffView class="flex-1" patch={p.patch} ignoreWhitespace={ignoreWhitespace()} layout="unified"
          inline="wordAlt" softWrap={r.mobile} lineHeight={r.mobile?mobileControlMetrics.sm.minHeight:22}
          contentInset={{bottom:bottomInset()}}
          selectLineOnPress={diffSelectLineOnPress(r.mobile)}
          ref={v=>{
            latestView=v;
            queueMicrotask(()=>{if(!disposed && latestView===v && untracked(view)!==v)view.set(v);});
          }}
          onLineSelectionChange={e=>selection.set(e.range)}
          renderFileHeader={f=>{
            const parts=splitPathParts(f.path);
            const touchHeight=r.mobile?mobileControlMetrics.sm.minHeight:undefined;
            return <View class={`flex-1 flex-row items-center justify-between ${layoutSpace.inlineGap} px-3 bg-sidebar/55 border-b border-border/70`}
              style={{minHeight:touchHeight??28,minWidth:0}}>
              <Button accessibilityLabel={(f.collapsed?'展开':'折叠')+'文件 '+f.path} expanded={!f.collapsed}
                onPress={()=>view()?.toggleFile(f.path)}
                class={`flex-1 flex-row items-center ${layoutSpace.inlineGap} `+focusRingClass}
                style={{minWidth:0,minHeight:touchHeight}}>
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
              <View class={`shrink-0 flex-row items-center ${layoutSpace.inlineGap}`}>
                <GitStatPair added={f.added} removed={f.deleted} binary={f.binary} compact={r.mobile}/>
                <If when={!!p.onOpenFullFile}>
                  <IconButton size="sm" compact={!isTouch()} touch={isTouch()} icon="fileCode" iconSize={13}
                    label={'查看全文 '+f.path} hint="查看全文"
                    onPress={()=>p.onOpenFullFile?.(f.path)}/>
                </If>
              </View>
            </View>;
          }}
          renderHunkActions={h=><If when={!r.readOnly()}>
            <IconButton round elevated={!r.mobile} size="sm" compact={!isTouch()} touch={isTouch()} icon="quote" iconSize={13} tone="default"
              disabled={referencing()!==null} busy={referencing()===h.index}
              label="引用此修改块" hint="引用到对话"
              onPress={()=>void reference(h)}/>
          </If>}/>
      </View>
    </If>

    <If when={!r.readOnly() ? selectionInfo() : null}>
      {info=><View testID="git-diff-selection-bar"
        class="absolute items-center"
        style={{
          left:p.compact?space.sm:space.md,
          right:p.compact?space.sm:space.md,
          bottom:p.mobileGlass?Math.max(space.lg,(p.bottomInset?.()??0)+space.sm):space.md,
          pointerEvents:'box-none',
          zIndex:15
        }}>
        <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`+(p.mobileGlass?'':' bg-popover/95')}
          style={{
            width:p.compact?'100%':undefined,
            maxWidth:p.compact?'100%':460,
            minWidth:p.compact?0:260,
            paddingLeft:space.md,
            paddingRight:space.sm,
            paddingVertical:p.compact?space.xs:space.sm,
            borderRadius:radius.popup,
            ...(p.mobileGlass
              ? mobileGlassIslandSurface({elevated:true})
              : {
                  ...(supportsDesktopBackdropBlur()?{backdropFilter:'blur(8px)'}:{}),
                  borderWidth:1,
                  borderColor:color.surfaceHairline,
                  boxShadow:elevatedShadow()
                }),
            ...(reduceMotion()?{}:{opacity:barOpacity,transform:[{translateY:barLift},{scale:barScale}]})
          }}>
          <Text class={`flex-1 ${typeClass.caption} text-foreground font-medium`}
            style={{...tabular,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {info().summary}
          </Text>
          <View class={`shrink-0 flex-row items-center ${layoutSpace.tightGap}`}>
            <Action variant="primary" size={isTouch()?'md':'sm'} centered touch={isTouch()}
              label="引用所选行" disabled={referencing()!==null}
              busy={referencing()===-1} busyLabel="引用中"
              onPress={()=>void reference()}/>
            <IconButton size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()}
              icon="close" label="清除选择"
              disabled={referencing()!==null}
              onPress={()=>{view()?.setSelectedLines(null);selection.set(null);}}/>
          </View>
        </View>
      </View>}
    </If>
  </View>;
}
