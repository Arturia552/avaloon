import {cleanup,computed,effect,linkedSignal,openUrl,platform,signal,Text,untracked,View} from 'nsh';
import type {TextViewLinkPressEvent,TextViewRef} from 'nsh/base';
import {findUtf16Matches} from '../../../shared/canvas';
import {formatAccessError} from '../../../shared/request';
import {
  Action,AppInput,AppScroll,Glyph,IconButton,TextView,
  captionClass,chatType,color,controlMetrics,mobileControlMetrics,mobileTouchSize,mono,pushToast,radius,space,tabular,typeClass,typeScale,
  type TextViewStyles
} from '../../../shared/ui';

const MARKDOWN_OPTIONS={math:true,html:false} as const;
const CODE_BLOCK_ACTIONS=[{id:'copy'}];

export type MarkdownCanvasViewProps={
  content:string;
  compact?:boolean;
  bottomInset?:number;
};

function buildMarkdownStyles(compact:boolean):TextViewStyles{
  const base=compact?typeScale.label:chatType.body;
  const heading=compact?typeScale.heading:typeScale.title;
  return {
    root:{...base,color:color.ink},
    paragraph:{...base,color:color.ink,marginTop:0,marginBottom:space.sm},
    heading:{...base,fontWeight:600,color:color.ink,marginTop:space.md,marginBottom:space.xs},
    heading1:{...typeScale.display,fontWeight:600,color:color.ink,marginTop:space.sm,marginBottom:space.sm},
    heading2:{...heading,fontWeight:600,color:color.ink,marginTop:space.md,marginBottom:space.xs},
    heading3:{...typeScale.heading,fontWeight:600,color:color.ink,marginTop:space.sm,marginBottom:space.xs},
    codeBlock:{backgroundColor:color.source,borderRadius:radius.control,padding:space.md},
    codeBlockCode:{...mono,color:color.ink,lineHeight:typeScale.heading.lineHeight},
    code:{...mono,color:color.ink,backgroundColor:color.source,borderRadius:space.xs,paddingHorizontal:space.xs}
  };
}

function isAllowedHttpUrl(raw:string):boolean{
  if(!/^https?:\/\//i.test(raw))return false;
  try{
    const parsed=new URL(raw);
    return (parsed.protocol==='http:' || parsed.protocol==='https:') && !!parsed.hostname;
  }catch{
    return false;
  }
}

export function MarkdownCanvasView(p:MarkdownCanvasViewProps){
  const searchOpen=signal(false);
  const query=signal('');
  let textRef:TextViewRef|null=null;
  let disposed=false;
  cleanup(()=>{disposed=true;textRef=null;});

  const parsedDoc=computed(()=>TextView.parse(p.content,MARKDOWN_OPTIONS));
  const plainText=computed(()=>TextView.plainText(parsedDoc()));
  const trimmedQuery=computed(()=>query().trim());
  const matches=computed(()=>{
    const q=trimmedQuery();
    if(!q)return [];
    return findUtf16Matches(plainText(),q);
  });
  const currentIndex=linkedSignal<number>(()=>{
    const list=matches();
    return list.length>0?0:-1;
  });

  effect(()=>{
    const idx=currentIndex();
    const list=untracked(matches);
    if(disposed || idx<0 || idx>=list.length)return;
    const range=list[idx];
    queueMicrotask(()=>{
      if(!disposed && textRef)textRef.revealRange(range);
    });
  });

  function stepMatch(delta:number){
    const list=matches();
    if(!list.length)return;
    const next=(currentIndex()+delta+list.length)%list.length;
    currentIndex.set(next);
  }

  async function onLinkPress(e:TextViewLinkPressEvent){
    const target=e.url.trim();
    if(!target || target.startsWith('#'))return;
    if(!isAllowedHttpUrl(target)){
      pushToast('仅支持打开 HTTP/HTTPS 外部链接','warning');
      return;
    }
    try{
      const res=await openUrl(target);
      if(res && res.opened===false)pushToast('无法打开外部链接','warning');
    }catch(err){
      pushToast('打开链接失败：'+formatAccessError(err),'danger');
    }
  }

  const styles=computed(()=>buildMarkdownStyles(!!p.compact));

  return <View testID="canvas-markdown-view" class="flex-1" style={{minWidth:0,minHeight:0}}>
    <View class="flex-row flex-wrap items-center justify-between gap-2 px-3 py-0.5 border-b border-border/60 bg-card/70" style={{minHeight:mobileTouchSize()??32,minWidth:0}}>
      <If when={searchOpen()} else={
        <Text class={captionClass} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>Markdown 文档</Text>
      }>
        <View class="flex-row flex-wrap items-center gap-1" style={{minWidth:0,flexGrow:1,flexShrink:1,flexBasis:200}}>
          <View class="shrink-0">
            <Glyph name="search" size={13} tone="muted" animate={false}/>
          </View>
          <AppInput autoFocus variant="plain" submitBehavior="submit" value={query()} placeholder="在文档中查找..."
            accessibilityLabel="在画布文档中查找"
            class={`flex-1 ${typeClass.caption} text-foreground`}
            style={{minWidth:64,minHeight:platform.desktop?controlMetrics.sm.minHeight:mobileControlMetrics.md.minHeight}}
            onChange={e=>query.set(e.value)}
            onSubmit={()=>stepMatch(1)}/>
          <If when={!!trimmedQuery()}>
            <Text class={`shrink-0 ${captionClass}`} style={tabular}>
              {matches().length?`${currentIndex()+1}/${matches().length}`:'0/0'}
            </Text>
            <IconButton size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop} icon="chevronUp" label="上一处匹配" disabled={!matches().length} onPress={()=>stepMatch(-1)}/>
            <IconButton size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop} icon="chevronDown" label="下一处匹配" disabled={!matches().length} onPress={()=>stepMatch(1)}/>
          </If>
        </View>
      </If>
      <Action size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop} variant="ghost"
        leadingIcon={searchOpen()?'close':'search'}
        label={searchOpen()?'关闭查找':'查找'}
        onPress={()=>{
          const next=!searchOpen();
          searchOpen.set(next);
          if(!next)query.set('');
        }}/>
    </View>

    <AppScroll class="flex-1" style={{minWidth:0,minHeight:0}}
      contentStyle={{
        padding:p.compact?space.md:space.lg,
        paddingBottom:(p.compact?space.md:space.lg)+(p.bottomInset??0)
      }}>
      <TextView
        ref={node=>{textRef=node;}}
        document={parsedDoc()}
        selectable
        links="report"
        codeBlockActions={CODE_BLOCK_ACTIONS}
        codeBlockScrollbar={platform.desktop}
        tableScrollbar={platform.desktop}
        searchMatches={matches()}
        currentSearchMatch={currentIndex()>=0?currentIndex():null}
        styles={styles()}
        onLinkPress={e=>void onLinkPress(e)}/>
    </AppScroll>
  </View>;
}
