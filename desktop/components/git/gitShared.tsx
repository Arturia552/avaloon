import {Animated,cleanup,computed,createAnimatedValue,effect,linkedSignal,platform,reduceMotion,resource,signal,Text,untracked,View,type CompositeAnimation,type ViewStyle} from 'nsh';
import {Button,DiffView,type DiffHunk,type DiffLineRange,type DiffViewRef} from 'nsh/base';
import type {GitChangeStatus} from '../../../shared/git';
import {formatAccessError} from '../../../shared/request';
import {
  Action,AppProgress,AppSwitch,CompactIconButton,Glyph,IconButton,StatusDot,
  captionClass,codeFont,color,focusRingClass,formatMessageTime,hapticImpact,layoutSpace,
  mobileGlassCardSurface,mobileGlassIslandSurface,mobileMinimalCardSurface,mobileTouchSize,
  pushToast,radius,softShadow,space,spring,supportsDesktopBackdropBlur,tabular,textScale,typeClass,
  type SemanticTone
} from '../../../shared/ui';
import {createDiffViewIndex,lineSpan,selectedLineCodeReference} from '../../store/diffReference';
import type {RepoStore} from '../../store/repoStore';
import {splitPathParts} from '../inspectorShared';
import {diffContentBottomInset,diffSelectLineOnPress} from '../RepoInspectorDiff';

export function gitCardClass(mobileGlass?:boolean,compact?:boolean):string{
  const pad=compact || !platform.desktop?layoutSpace.cardPadMobile:layoutSpace.cardPadDesktop;
  if(mobileGlass)return `rounded-xl ${pad}`;
  if(!platform.desktop)return pad;
  return `rounded-[10px] border border-border bg-card ${pad}`;
}

export function gitCardStyle(mobileGlass?:boolean,tone:'default'|'muted'|'danger'='default'):ViewStyle|undefined{
  if(mobileGlass){
    return mobileGlassCardSurface({tone,variant:tone==='muted'?'clear':'regular'});
  }
  if(!platform.desktop){
    return mobileMinimalCardSurface({tone,radius:20});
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
  if(mobileGlass)return `rounded-xl ${layoutSpace.rowPad}`;
  if(!platform.desktop)return layoutSpace.rowPad;
  return `rounded-lg border border-border/70 bg-sidebar/50 ${layoutSpace.rowPad}`;
}

export function gitSubCardStyle(mobileGlass?:boolean):ViewStyle|undefined{
  if(mobileGlass)return mobileGlassCardSurface({tone:'muted',variant:'clear'});
  if(!platform.desktop)return mobileMinimalCardSurface({tone:'muted',radius:14});
  return undefined;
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
  testID?:string;
}){
  const surface=():ViewStyle=>{
    if(p.tone==='danger')return {backgroundColor:color.tintDanger,borderWidth:1,borderColor:color.tintDangerBorder};
    if(p.tone==='warning')return {backgroundColor:color.tintWarning,borderWidth:1,borderColor:color.tintWarningBorder};
    if(p.tone==='primary')return {backgroundColor:color.tintAccentSubtle,borderWidth:1,borderColor:color.tintAccentBorder};
    return {backgroundColor:color.surfaceSubtle,borderWidth:1,borderColor:color.surfaceHairline};
  };
  const dotTone=():SemanticTone=>p.tone;
  const textCls=()=>p.tone==='danger'?'text-destructive':p.tone==='warning'?'text-foreground/90':'text-foreground';
  return <View testID={p.testID}
    class={`flex-row items-center justify-between gap-2 rounded-[10px] ${layoutSpace.rowPad}`}
    style={{minWidth:0,...surface()}}>
    <View class="flex-1 flex-row items-start gap-2" style={{minWidth:0}}>
      <View style={{flexShrink:0,marginTop:space.xs}}><StatusDot tone={dotTone()}/></View>
      <Text class={`flex-1 ${typeClass.caption} ${textCls()}`} style={{minWidth:0,userSelect:'text'}}>
        {p.text}
      </Text>
    </View>
    <If when={!!p.actionLabel && !!p.onAction}>
      <View class="shrink-0">
        <Action size="sm" compact variant="secondary" touch={p.compact}
          label={p.actionLabel!} onPress={p.onAction}/>
      </View>
    </If>
  </View>;
}

export function GitStatPair(p:{added:number;removed:number;binary?:boolean;compact?:boolean}){
  const minW=()=>Math.round((p.compact?24:28)*textScale());
  return <If when={!!p.binary && p.added===0 && p.removed===0} else={
    <View class="shrink-0 flex-row items-center gap-2">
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
        Animated.timing(barOpacity,{toValue:1,duration:150,easing:'easeOut'}),
        Animated.spring(barLift,{toValue:0,...spring.snappy}),
        Animated.spring(barScale,{toValue:1,...spring.snappy})
      ]);
      void anim.start();
    });
    return ()=>{active=false;anim?.stop();};
  });

  return <View class="flex-1 relative gap-2" style={{minWidth:0,minHeight:0}}>
    <If when={!!p.patch}>
      <View class="flex-row flex-wrap items-center justify-between gap-2" style={{flexShrink:0,minWidth:0}}>
        <AppSwitch compact accessibilityLabel="忽略空白差异" checked={ignoreWhitespace()} disabled={referencing()!==null}
          onChange={e=>{
            view()?.setSelectedLines(null);
            selection.set(null);
            ignoreWhitespace.set(e.checked);
          }}>
          <Text class={captionClass}>忽略空白</Text>
        </AppSwitch>
        <View class="shrink-0 flex-row items-center gap-1">
          <If when={!!p.path && !!p.onOpenFullFile}>
            <Action size="sm" compact variant="ghost" touch={p.compact} leadingIcon="fileCode"
              label="查看全文" onPress={()=>p.onOpenFullFile?.(p.path!)}/>
          </If>
          <CompactIconButton wide={!p.compact} icon="chevronUp" label="上一处改动" onPress={()=>void view()?.previousHunk()}/>
          <CompactIconButton wide={!p.compact} icon="chevronDown" label="下一处改动" onPress={()=>void view()?.nextHunk()}/>
        </View>
      </View>
    </If>

    <If when={!!p.truncated}>
      <GitNoticeBanner tone="warning" compact={p.compact}
        text="差异内容较长，已截断显示；可点选单个文件查看完整差异。"/>
    </If>

    <If when={!!p.loading && !p.patch}>
      <View class="p-4 gap-2">
        <Text class={captionClass}>正在加载差异...</Text>
        <AppProgress class="w-full" indeterminate accessibilityLabel="正在加载差异"/>
      </View>
    </If>

    <If when={!!p.error && !p.loading}>
      <GitNoticeBanner tone="danger" compact={p.compact} text={p.error!}
        actionLabel={p.onRetry?'重试':undefined} onAction={p.onRetry}/>
    </If>

    <If when={!p.loading && !p.error && !p.patch}>
      <View class={`flex-1 items-center justify-center p-6 rounded-[10px] border border-border/70 bg-sidebar/35`}>
        <Text class={captionClass}>{p.emptyText??'该文件暂无文本差异'}</Text>
      </View>
    </If>

    <If when={!!p.patch}>
      <View class={'flex-1 overflow-hidden bg-card border border-border '+(p.mobileGlass?'rounded-t-xl':'rounded-[10px]')}
        style={{minWidth:0,minHeight:0,...(p.mobileGlass?{borderBottomWidth:0}:{})}}>
        <DiffView class="flex-1" patch={p.patch} ignoreWhitespace={ignoreWhitespace()} layout="unified"
          inline="wordAlt" lineHeight={r.mobile?24:22}
          contentInset={{bottom:bottomInset()}}
          selectLineOnPress={diffSelectLineOnPress(r.mobile)}
          ref={v=>{
            latestView=v;
            queueMicrotask(()=>{if(!disposed && latestView===v && untracked(view)!==v)view.set(v);});
          }}
          onLineSelectionChange={e=>selection.set(e.range)}
          renderFileHeader={f=>{
            const parts=splitPathParts(f.path);
            const touchHeight=r.mobile?(mobileTouchSize()??44):undefined;
            return <View class="flex-1 flex-row items-center justify-between gap-2 px-3 bg-sidebar/55 border-b border-border/70"
              style={{minHeight:touchHeight??28,paddingVertical:space.xs,minWidth:0}}>
              <Button accessibilityLabel={(f.collapsed?'展开':'折叠')+'文件 '+f.path} expanded={!f.collapsed}
                onPress={()=>view()?.toggleFile(f.path)}
                class={'flex-1 flex-row items-center gap-2 '+focusRingClass}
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
              <View class="shrink-0 flex-row items-center gap-2">
                <GitStatPair added={f.added} removed={f.deleted} binary={f.binary} compact={r.mobile}/>
                <If when={!!p.onOpenFullFile}>
                  <IconButton size="sm" compact touch={r.mobile} icon="fileCode" iconSize={13}
                    label={'查看全文 '+f.path} hint="查看全文"
                    onPress={()=>p.onOpenFullFile?.(f.path)}/>
                </If>
              </View>
            </View>;
          }}
          renderHunkActions={h=><If when={!r.readOnly()}>
            <IconButton round elevated={!r.mobile} size="sm" compact touch={r.mobile} icon="quote" iconSize={13} tone="default"
              disabled={referencing()!==null} busy={referencing()===h.index}
              label="引用此修改块" hint="引用到对话"
              onPress={()=>void reference(h)}/>
          </If>}/>
      </View>
    </If>

    <If when={selectionInfo() && !r.readOnly()}>
      {info=><View testID="git-diff-selection-bar"
        class="absolute items-center"
        style={{
          left:p.compact?space.sm:space.md,
          right:p.compact?space.sm:space.md,
          bottom:p.mobileGlass?Math.max(space.lg,(p.bottomInset?.()??0)+space.sm):space.md,
          pointerEvents:'box-none',
          zIndex:15
        }}>
        <View class={'flex-row items-center justify-between gap-2'+(p.mobileGlass?'':' bg-popover/95')}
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
                  boxShadow:softShadow()
                }),
            ...(reduceMotion()?{}:{opacity:barOpacity,transform:[{translateY:barLift},{scale:barScale}]})
          }}>
          <Text class={`flex-1 ${typeClass.caption} text-foreground font-medium`}
            style={{...tabular,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {info().summary}
          </Text>
          <View class="shrink-0 flex-row items-center gap-1">
            <Action variant="primary" size="sm" centered touch={p.compact}
              label="引用所选行" disabled={referencing()!==null}
              busy={referencing()===-1} busyLabel="引用中"
              onPress={()=>void reference()}/>
            <Action variant="ghost" size="sm" centered touch={p.compact}
              icon="close" label="清除选择"
              disabled={referencing()!==null}
              onPress={()=>{view()?.setSelectedLines(null);selection.set(null);}}/>
          </View>
        </View>
      </View>}
    </If>
  </View>;
}
