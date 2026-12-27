import {cleanup,Clipboard,computed,platform,Scroll,signal,Text,View} from 'nsh';
import type {TextViewCodeBlock} from 'nsh/base';
import {Action} from './Button';
import {captionClass,codeFont,color,hapticSelection,mono,radius,space,tabular,typeClass,typeScale} from './tokens';
import {pushToast} from './Toast';

const COLLAPSE_LINE_TRIGGER=36;
const COLLAPSE_CHAR_TRIGGER=3000;
const COLLAPSE_PREVIEW_LINES=24;
const CHUNK_LINE_TRIGGER=120;
const CHUNK_LINE_SIZE=80;
const COPY_RESET_MS=1600;

/**
 * NSH Android's TextBox.measureInk iterates every Spanned transition and calls
 * Layout.getPrimaryHorizontal -> SpanSet.init, causing O(S^2) main-thread ANRs
 * and heavy GC churn when async syntect highlighting attaches thousands of color
 * spans to a single code block. Render plain un-spanned Text on Android instead.
 */
export function usesAndroidPlainCodeBlock():boolean{
  return platform.os==='android';
}

export interface AndroidCodeBlockProps{
  block:TextViewCodeBlock;
  small?:boolean;
  outgoing?:boolean;
  bordered?:boolean;
  onPreview?:(block:TextViewCodeBlock)=>void;
}

export function AndroidCodeBlock(p:AndroidCodeBlockProps){
  const expanded=signal(false);
  const copied=signal(false);
  let copyTimer:ReturnType<typeof setTimeout>|undefined;
  let disposed=false;
  cleanup(()=>{
    disposed=true;
    if(copyTimer!==undefined){
      clearTimeout(copyTimer);
      copyTimer=undefined;
    }
  });

  const rawCode=computed(()=>p.block.code??'');
  const lines=computed(()=>rawCode().split(/\r?\n/));
  const language=computed(()=>(p.block.language??'').trim() || 'code');
  const isCollapsible=computed(()=>lines().length>COLLAPSE_LINE_TRIGGER || rawCode().length>COLLAPSE_CHAR_TRIGGER);
  const isCollapsed=computed(()=>isCollapsible() && !expanded());

  const chunks=computed<string[]>(()=>{
    const allLines=lines();
    if(isCollapsed()){
      const preview=allLines.slice(0,COLLAPSE_PREVIEW_LINES).join('\n');
      if(preview.length>COLLAPSE_CHAR_TRIGGER){
        return [preview.slice(0,COLLAPSE_CHAR_TRIGGER)+'\n...'];
      }
      return [preview];
    }
    if(allLines.length>CHUNK_LINE_TRIGGER){
      const out:string[]=[];
      for(let i=0;i<allLines.length;i+=CHUNK_LINE_SIZE){
        out.push(allLines.slice(i,i+CHUNK_LINE_SIZE).join('\n'));
      }
      return out;
    }
    return [rawCode()];
  });

  const containerStyle=()=>({
    backgroundColor:p.outgoing?color.codeBlockSurface:color.source,
    borderRadius:radius.control,
    borderWidth:p.outgoing || p.bordered?1:0,
    ...(p.outgoing?{borderColor:color.codeBlockBorder}:p.bordered?{borderColor:color.line}:{}),
    padding:p.outgoing || p.small?space.sm:space.md,
    minWidth:0
  });

  const codeTextStyle=()=>p.small
    ? {...codeFont,...typeScale.caption,color:color.ink}
    : {...mono,color:color.ink,lineHeight:typeScale.heading.lineHeight};

  const expandLabel=()=>{
    if(expanded())return '收起';
    const count=lines().length;
    return count>1?`展开全部（共 ${count} 行）`:`展开全部（共 ${rawCode().length} 字符）`;
  };

  async function copyCode(){
    try{
      await Clipboard.writeText(rawCode());
      hapticSelection();
      if(disposed)return;
      copied.set(true);
      if(copyTimer!==undefined)clearTimeout(copyTimer);
      copyTimer=setTimeout(()=>{
        copyTimer=undefined;
        if(!disposed)copied.set(false);
      },COPY_RESET_MS);
    }catch{
      pushToast('复制失败','danger');
    }
  }

  function renderCodeLines(){
    return <Each of={chunks()} key="index">
      {chunk=><Text style={codeTextStyle()}>{chunk()}</Text>}
    </Each>;
  }

  return <View testID="android-code-block" class="gap-2" style={containerStyle()}>
    <View class="flex-row items-center justify-between gap-2 pb-1.5 border-b border-border/50" style={{minWidth:0}}>
      <View class="flex-row items-center gap-1.5" style={{minWidth:0,flexShrink:1}}>
        <Text class={captionClass} style={{...codeFont,fontSize:typeScale.micro.fontSize,lineHeight:typeScale.micro.lineHeight,numberOfLines:1}}>
          {language()}
        </Text>
        <If when={lines().length>1}>
          <Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>
            {`${lines().length} 行`}
          </Text>
        </If>
      </View>
      <View class="flex-row items-center gap-1 shrink-0">
        <If when={!!p.onPreview}>
          <Action size="sm" compact variant="ghost" leadingIcon="panelRight" label="在画布中预览"
            onPress={()=>p.onPreview?.(p.block)}/>
        </If>
        <Action size="sm" compact variant="ghost" leadingIcon={copied()?'check':'copy'}
          label={copied()?'已复制':'复制'} onPress={()=>void copyCode()}/>
      </View>
    </View>

    <If when={!!p.block.wrap} else={
      <Scroll horizontal scrollbar={false} style={{minWidth:0}}>
        <View style={{flexDirection:'column',alignSelf:'flex-start'}}>
          {renderCodeLines()}
        </View>
      </Scroll>
    }>
      <View style={{minWidth:0}}>
        {renderCodeLines()}
      </View>
    </If>

    <If when={isCollapsible()}>
      <View class="pt-1.5 border-t border-border/50 flex-row items-center">
        <Action size="sm" compact variant="ghost"
          leadingIcon={expanded()?'chevronUp':'chevronDown'}
          label={expandLabel()}
          onPress={()=>{hapticSelection();expanded.set(!expanded());}}/>
      </View>
    </If>
  </View>;
}
