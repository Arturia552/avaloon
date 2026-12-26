import {batch,cleanup,computed,effect,keymap,linkedSignal,platform,signal,Text,View} from 'nsh';
import type {EditorRange,EditorRef,EditorSelection} from 'nsh/base';
import {
  Action,AppCodeEditor,StatusDot,
  codeFont,hapticImpact,space,typeClass,typeScale
} from '../../../shared/ui';

export type CodeCanvasViewProps={
  content:string;
  language?:string|null;
  label:string;
  editable?:boolean;
  saving?:boolean;
  canQuote?:boolean;
  bottomInset?:number;
  onSave?:(nextContent:string)=>Promise<boolean>|boolean;
  onQuoteSelection?:(startLine:number,endLine:number,excerpt:string)=>void;
};

function orderedRange(selection?:EditorSelection):EditorRange|null{
  if(!selection)return null;
  const {anchor,head}=selection;
  const order=anchor.line-head.line || anchor.column-head.column;
  if(!order)return null;
  return order<0?{start:anchor,end:head}:{start:head,end:anchor};
}

function formatLineLabel(startLine:number,endLine:number):string{
  return startLine===endLine?`L${startLine}`:`L${startLine}-L${endLine}`;
}

export function CodeCanvasView(p:CodeCanvasViewProps){
  const editing=linkedSignal(()=>{
    void p.label;
    void p.content;
    return false;
  });
  const draft=linkedSignal(()=>p.content);
  const range=signal<EditorRange|null>(null);

  let editorRef:EditorRef|null=null;
  let disposed=false;
  cleanup(()=>{disposed=true;editorRef=null;});

  const currentText=()=>editing()?draft():p.content;
  const dirty=computed(()=>editing() && draft()!==p.content);
  const canEdit=()=>!!p.editable && platform.desktop && !!p.onSave;

  const lineStarts=computed(()=>{
    const text=currentText();
    const offsets=[0];
    for(let i=text.indexOf('\n');i>=0;i=text.indexOf('\n',i+1))offsets.push(i+1);
    return offsets;
  });

  function extractSelection(sel:EditorRange):string{
    const offsets=lineStarts();
    if(sel.end.line>=offsets.length)return '';
    return currentText().slice(offsets[sel.start.line]+sel.start.column,offsets[sel.end.line]+sel.end.column);
  }

  const selectedLines=computed(()=>{
    const cur=range();
    if(!cur)return null;
    return {
      startLine:cur.start.line+1,
      endLine:cur.end.line+(cur.end.column===0?0:1)
    };
  });

  const hasSelectionText=computed(()=>{
    const cur=range();
    return !!cur && extractSelection(cur).length>0;
  });

  function enterEdit(){
    if(!canEdit())return;
    batch(()=>{
      draft.set(p.content);
      editing.set(true);
    });
    queueMicrotask(()=>{if(!disposed)editorRef?.focus();});
  }

  function exitEdit(){
    if(p.saving)return;
    batch(()=>{
      draft.set(p.content);
      editing.set(false);
    });
  }

  async function saveChanges(){
    if(!dirty() || p.saving || !p.onSave)return;
    const ok=await p.onSave(draft());
    if(ok && !disposed){
      editing.set(false);
    }
  }

  function quoteSelection(){
    const cur=range();
    const lines=selectedLines();
    if(!cur || !lines || !p.onQuoteSelection)return;
    const excerpt=extractSelection(cur);
    if(!excerpt.length)return;
    hapticImpact('light');
    p.onQuoteSelection(lines.startLine,lines.endLine,excerpt);
  }

  effect(()=>{
    if(!editing())return;
    return keymap.bind('mod+s',()=>{
      if(dirty() && !p.saving && canEdit())void saveChanges();
    },{when:'always',overFocused:true});
  });

  return <View testID="canvas-code-view" class="flex-1" style={{minWidth:0,minHeight:0}}>
    <View class="flex-row flex-wrap items-center justify-between gap-2 px-3 py-1 border-b border-border/60 bg-card/70" style={{minHeight:32}}>
      <View class="flex-row items-center gap-2" style={{minWidth:0,flexShrink:1}}>
        <Text class="text-muted-foreground" style={{...codeFont,...typeScale.caption,numberOfLines:1}}>
          {p.language || 'text'}
        </Text>
        <If when={dirty()}>
          <View class="flex-row items-center gap-1">
            <StatusDot tone="warning"/>
            <Text class={`${typeClass.micro} font-medium text-warning`}>未保存</Text>
          </View>
        </If>
      </View>

      <View class="flex-row flex-wrap items-center gap-1">
        <If when={!!p.canQuote && !!p.onQuoteSelection && !!selectedLines() && hasSelectionText()}>
          <Action size="sm" variant="tonal" compact leadingIcon="quote"
            label={'引用到对话 '+formatLineLabel(selectedLines()!.startLine,selectedLines()!.endLine)}
            onPress={quoteSelection}/>
        </If>
        <If when={canEdit()}>
          <If when={editing()} else={
            <Action size="sm" variant="secondary" compact leadingIcon="edit" label="编辑" onPress={enterEdit}/>
          }>
            <Action size="sm" variant="ghost" compact label={dirty()?'放弃':'退出编辑'}
              disabled={!!p.saving} onPress={exitEdit}/>
            <Action size="sm" variant="primary" compact label="保存新版"
              hint={'保存为新版本 ('+keymap.label('mod+s')+')'}
              disabled={!dirty() || !!p.saving}
              busy={!!p.saving} busyLabel="正在保存"
              onPress={()=>void saveChanges()}/>
          </If>
        </If>
      </View>
    </View>

    <View class="flex-1 p-2" style={{minWidth:0,minHeight:0,paddingBottom:space.sm+(p.bottomInset??0)}}>
      <AppCodeEditor
        class="flex-1"
        style={{minWidth:0,minHeight:0}}
        accessibilityLabel={p.label}
        value={currentText()}
        language={p.language??undefined}
        readOnly={!editing() || !!p.saving}
        lineNumbers
        softWrap={false}
        ref={node=>{editorRef=node;}}
        onChange={e=>{
          if(!editing())return;
          draft.set(e.value);
        }}
        onSelectionChange={e=>range.set(orderedRange(e.selections.at(-1)))}/>
    </View>
  </View>;
}
