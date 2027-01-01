import {batch,cleanup,Clipboard,computed,keyboardFrame,safeArea,signal,Text,untracked,View,windowSize} from 'nsh';
import {Button} from 'nsh/base';
import {formatAccessError} from '../../shared/request';
import {encodeBracketedPaste,encodeTerminalKey,TERMINAL_KEYS} from '../../shared/terminal';
import {
  AppScroll,codeFontFamily,confirmAlert,focusRingClass,hapticImpact,hapticSelection,mobileControlMetrics,mobileTouchSize,pressScale,pressTransition,radius,space,textScale,typeScale
} from '../../shared/ui';

export type StickyModifiers={
  ctrl:boolean;
  alt:boolean;
};

export type TerminalShortcutKey='esc'|'tab'|'shiftTab'|'ctrlC'|'ctrlD'|'ctrlL'|'up'|'down'|'left'|'right';

export interface MultilinePasteConfirmInfo{
  text:string;
  lineCount:number;
  preview:string;
}

export function isMultilinePaste(text:string):boolean{
  return /[\r\n]/.test(text);
}

export function summarizeMultilinePaste(text:string):MultilinePasteConfirmInfo{
  const normalized=text.replace(/\r\n/g,'\n').replace(/\r/g,'\n');
  const rawLines=normalized.split('\n');
  const logicalLines=normalized.endsWith('\n')?rawLines.slice(0,-1):rawLines;
  const lineCount=Math.max(1,logicalLines.length);
  let preview=logicalLines.slice(0,3).join('\n');
  const chars=Array.from(preview);
  if(chars.length>140){
    preview=chars.slice(0,140).join('')+'...';
  }else if(logicalLines.length>3){
    preview+='\n...';
  }
  return {text,lineCount,preview};
}

async function defaultConfirmMultilinePaste(info:MultilinePasteConfirmInfo):Promise<boolean>{
  const description='将使用 Bracketed Paste。粘贴后可能立即执行命令。'
    +(info.preview?'\n\n'+info.preview:'');
  const answer=await confirmAlert({
    title:info.lineCount>1?`粘贴 ${info.lineCount} 行到终端？`:'粘贴含换行符的内容到终端？',
    description,
    closeOnEscape:true,
    closeOnBackdropPress:true,
    actions:[
      {id:'cancel',label:'取消',role:'cancel'},
      {id:'paste',label:'确认粘贴',role:'default'}
    ]
  });
  return answer.action==='paste';
}

const DIRECT_SEQUENCE_KEYS=new Map<string,string>([
  ['\x1b[A','ArrowUp'],
  ['\x1bOA','ArrowUp'],
  ['\x1b[B','ArrowDown'],
  ['\x1bOB','ArrowDown'],
  ['\x1b[C','ArrowRight'],
  ['\x1bOC','ArrowRight'],
  ['\x1b[D','ArrowLeft'],
  ['\x1bOD','ArrowLeft'],
  ['\x1b[H','Home'],
  ['\x1bOH','Home'],
  ['\x1b[F','End'],
  ['\x1bOF','End'],
  ['\x1b[3~','Delete'],
  ['\x1b[5~','PageUp'],
  ['\x1b[6~','PageDown']
]);

export function terminalKeyBarBottomInset(mobile:boolean,keyboardHeight:number,safeBottom:number):number{
  return mobile?Math.max(0,safeBottom-Math.max(0,keyboardHeight)):0;
}

export function encodeDirectTerminalInput(
  data:string,
  modifiers:StickyModifiers
):{data:string;consumed:boolean}{
  if(!data || (!modifiers.ctrl && !modifiers.alt)){
    return {data,consumed:false};
  }
  if(data==='\r' || data==='\n'){
    return {data:encodeTerminalKey('Enter',modifiers)??data,consumed:true};
  }
  if(data==='\t'){
    return {data:encodeTerminalKey('Tab',modifiers)??data,consumed:true};
  }
  if(data==='\x1b'){
    return {data:encodeTerminalKey('Escape',modifiers)??data,consumed:true};
  }
  if(data==='\x7f' || data==='\x08'){
    return {data:encodeTerminalKey('Backspace',modifiers)??data,consumed:true};
  }
  const mappedSequence=DIRECT_SEQUENCE_KEYS.get(data);
  if(mappedSequence){
    return {data:encodeTerminalKey(mappedSequence,modifiers)??data,consumed:true};
  }
  const chars=Array.from(data);
  const first=chars[0]??'';
  const rest=chars.slice(1).join('');
  if(modifiers.ctrl){
    const encoded=encodeTerminalKey(first,{ctrl:true,alt:modifiers.alt});
    if(encoded!==null){
      return {data:encoded+rest,consumed:true};
    }
    return {data:(modifiers.alt?'\x1b'+first:first)+rest,consumed:true};
  }
  const encoded=encodeTerminalKey(first,{alt:true});
  return {data:(encoded??('\x1b'+first))+rest,consumed:true};
}

export function encodeTerminalShortcut(
  key:TerminalShortcutKey,
  modifiers:StickyModifiers={ctrl:false,alt:false}
):string{
  switch(key){
    case 'esc':
      return encodeTerminalKey('Escape',modifiers)??TERMINAL_KEYS.ESC;
    case 'tab':
      return encodeTerminalKey('Tab',modifiers)??TERMINAL_KEYS.TAB;
    case 'shiftTab':
      return encodeTerminalKey('Tab',{...modifiers,shift:true})??TERMINAL_KEYS.SHIFT_TAB;
    case 'ctrlC':
      return encodeTerminalKey('c',{ctrl:true,alt:modifiers.alt})??TERMINAL_KEYS.CTRL_C;
    case 'ctrlD':
      return encodeTerminalKey('d',{ctrl:true,alt:modifiers.alt})??TERMINAL_KEYS.CTRL_D;
    case 'ctrlL':
      return encodeTerminalKey('l',{ctrl:true,alt:modifiers.alt})??TERMINAL_KEYS.CTRL_L;
    case 'up':
      return encodeTerminalKey('ArrowUp',modifiers)??TERMINAL_KEYS.UP;
    case 'down':
      return encodeTerminalKey('ArrowDown',modifiers)??TERMINAL_KEYS.DOWN;
    case 'left':
      return encodeTerminalKey('ArrowLeft',modifiers)??TERMINAL_KEYS.LEFT;
    case 'right':
      return encodeTerminalKey('ArrowRight',modifiers)??TERMINAL_KEYS.RIGHT;
  }
}

export interface TerminalKeyBarControllerOptions{
  sendInput:(data:string)=>void;
  clearInput:()=>void;
  onFitScreen?:()=>void;
  readClipboardText?:()=>Promise<string>;
  confirmMultilinePaste?:(info:MultilinePasteConfirmInfo)=>Promise<boolean>;
  bracketedPaste?:()=>boolean;
  onError?:(message:string)=>void;
  disabled?:()=>boolean;
  fitDisabled?:()=>boolean;
}

export function createTerminalKeyBarController(options:TerminalKeyBarControllerOptions){
  const ctrl=signal(false);
  const alt=signal(false);
  const pasting=signal(false);
  let pasteSeq=0;
  let closed=false;
  cleanup(()=>{closed=true;pasteSeq++;});

  function resetModifiers(){
    pasteSeq++;
    batch(()=>{
      ctrl.set(false);
      alt.set(false);
    });
  }

  function toggleCtrl(){
    if(options.disabled?.())return;
    ctrl.set(!untracked(ctrl));
  }

  function toggleAlt(){
    if(options.disabled?.())return;
    alt.set(!untracked(alt));
  }

  function applyDirectInput(data:string):{data:string;modified:boolean}{
    const mods:StickyModifiers={ctrl:untracked(ctrl),alt:untracked(alt)};
    const result=encodeDirectTerminalInput(data,mods);
    if(result.consumed){
      resetModifiers();
      options.clearInput();
    }
    return {data:result.data,modified:result.consumed};
  }

  function pressShortcut(key:TerminalShortcutKey):string|null{
    if(options.disabled?.())return null;
    const mods:StickyModifiers={ctrl:untracked(ctrl),alt:untracked(alt)};
    const encoded=encodeTerminalShortcut(key,mods);
    if(mods.ctrl || mods.alt)resetModifiers();
    options.sendInput(encoded);
    options.clearInput();
    return encoded;
  }

  async function paste():Promise<boolean>{
    if(closed || options.disabled?.() || untracked(pasting))return false;
    const seq=++pasteSeq;
    pasting.set(true);
    try{
      const readText=options.readClipboardText??(()=>Clipboard.readText());
      const raw=await readText();
      if(closed || seq!==pasteSeq || options.disabled?.() || !raw)return false;
      const multiline=isMultilinePaste(raw);
      if(multiline){
        const confirm=options.confirmMultilinePaste??defaultConfirmMultilinePaste;
        const approved=await confirm(summarizeMultilinePaste(raw));
        if(closed || !approved || seq!==pasteSeq || options.disabled?.())return false;
      }
      const useBracketed=options.bracketedPaste?Boolean(options.bracketedPaste()):multiline;
      const encoded=encodeBracketedPaste(raw,useBracketed);
      if(!encoded)return false;
      options.sendInput(encoded);
      options.clearInput();
      return true;
    }catch(error){
      if(!closed)options.onError?.(formatAccessError(error,'读取剪贴板失败'));
      return false;
    }finally{
      if(!closed)pasting.set(false);
    }
  }

  function fitScreen(){
    if(options.fitDisabled?.())return;
    options.onFitScreen?.();
  }

  return {
    ctrl,
    alt,
    pasting,
    toggleCtrl,
    toggleAlt,
    resetModifiers,
    applyDirectInput,
    pressShortcut,
    paste,
    fitScreen
  };
}

export type TerminalKeyBarController=ReturnType<typeof createTerminalKeyBarController>;

export interface TerminalKeyBarProps{
  controller:TerminalKeyBarController;
  disabled:()=>boolean;
  bottomInset:()=>number;
  onToggleKeyboard:()=>void;
}

const KEY_GAP=space.xs;
const KEY_PADDING=space.sm;
const keyWidth=()=>Math.ceil(((mobileTouchSize()??44)-KEY_GAP)*textScale());

function terminalKeyBarTwoRows(width:number,height:number,target:number):boolean{
  const available=width-2*KEY_PADDING+KEY_GAP;
  return available>=7*target && available<14*target && height>=320;
}

interface KeyCapProps{
  testID:string;
  label:string;
  accessibilityLabel?:string;
  selected?:boolean;
  disabled?:boolean;
  busy?:boolean;
  onPress:()=>void;
}

function KeyCap(p:KeyCapProps){
  const target=mobileTouchSize()??44;
  return <Button
    testID={p.testID}
    role="keyboardkey"
    focusable={false}
    accessibilityLabel={p.accessibilityLabel??p.label}
    selected={p.selected}
    disabled={p.disabled || p.busy}
    busy={p.busy}
    hitSlop={{top:space.xs,bottom:space.xs,left:KEY_GAP/2,right:KEY_GAP/2}}
    onPressDown={()=>p.selected!==undefined?hapticSelection():hapticImpact('light')}
    onPress={p.onPress}
    activeStyle={p.disabled || p.busy?undefined:pressScale(true)}
    class={'items-center justify-center '+(p.busy?'':'disabled:opacity-40 ')+focusRingClass}
    classList={{
      'bg-action border-action active:bg-action-active':!!p.selected,
      'bg-card border-border active:bg-accent':!p.selected
    }}
    style={{
      flexGrow:1,flexShrink:0,flexBasis:keyWidth(),minHeight:target-2*space.xs,
      borderRadius:radius.control,borderWidth:1,
      ...pressTransition(true)
    }}>
    <Text
      class={p.selected?'text-action-foreground':'text-foreground'}
      style={{
        fontSize:p.label.length===1?typeScale.title.fontSize:p.label.length>4?mobileControlMetrics.sm.fontSize:mobileControlMetrics.md.fontSize,
        fontWeight:600,fontFamily:codeFontFamily,minWidth:0,maxWidth:'100%',numberOfLines:1,textOverflow:'ellipsis'
      }}>
      {p.label}
    </Text>
  </Button>;
}

export function TerminalKeyBar(p:TerminalKeyBarProps){
  const ctrl=p.controller;
  const target=mobileTouchSize()??44;
  const barWidth=signal(0);
  const keyboardOpen=computed(()=>keyboardFrame().height>0);
  const twoRows=computed(()=>{
    const {width,height}=windowSize();
    const insets=safeArea();
    return terminalKeyBarTwoRows(
      (barWidth() || width)-insets.left-insets.right,
      height-insets.top-Math.max(insets.bottom,keyboardFrame().height),
      keyWidth()+KEY_GAP
    );
  });
  const primaryKeys=()=><>
    <KeyCap testID="terminal-key-esc" label="Esc" disabled={p.disabled()} onPress={()=>ctrl.pressShortcut('esc')}/>
    <KeyCap testID="terminal-key-tab" label="Tab" disabled={p.disabled()} onPress={()=>ctrl.pressShortcut('tab')}/>
    <KeyCap testID="terminal-key-ctrl" label="Ctrl" selected={ctrl.ctrl()} disabled={p.disabled()} onPress={ctrl.toggleCtrl}/>
    <KeyCap testID="terminal-key-alt" label="Alt" selected={ctrl.alt()} disabled={p.disabled()} onPress={ctrl.toggleAlt}/>
    <KeyCap testID="terminal-key-ctrl-c" label="Ctrl+C" disabled={p.disabled()} onPress={()=>ctrl.pressShortcut('ctrlC')}/>
    <KeyCap testID="terminal-key-paste" label="粘贴" disabled={p.disabled()} busy={ctrl.pasting()} onPress={()=>void ctrl.paste()}/>
  </>;
  const navigationKeys=()=><>
    <KeyCap testID="terminal-key-left" label="←" accessibilityLabel="左方向键" disabled={p.disabled()} onPress={()=>ctrl.pressShortcut('left')}/>
    <KeyCap testID="terminal-key-up" label="↑" accessibilityLabel="上方向键" disabled={p.disabled()} onPress={()=>ctrl.pressShortcut('up')}/>
    <KeyCap testID="terminal-key-down" label="↓" accessibilityLabel="下方向键" disabled={p.disabled()} onPress={()=>ctrl.pressShortcut('down')}/>
    <KeyCap testID="terminal-key-right" label="→" accessibilityLabel="右方向键" disabled={p.disabled()} onPress={()=>ctrl.pressShortcut('right')}/>
    <KeyCap testID="terminal-key-shift-tab" label="⇧Tab" accessibilityLabel="Shift+Tab" disabled={p.disabled()} onPress={()=>ctrl.pressShortcut('shiftTab')}/>
    <KeyCap testID="terminal-key-ctrl-l" label="Ctrl+L" disabled={p.disabled()} onPress={()=>ctrl.pressShortcut('ctrlL')}/>
    <KeyCap testID="terminal-key-ctrl-d" label="Ctrl+D" disabled={p.disabled()} onPress={()=>ctrl.pressShortcut('ctrlD')}/>
  </>;
  const keyboardKey=()=><KeyCap testID="terminal-keyboard-toggle"
    label={keyboardOpen()?'收起':'键盘'}
    accessibilityLabel={keyboardOpen()?'收起键盘':'显示键盘'}
    selected={keyboardOpen()} disabled={!keyboardOpen() && p.disabled()}
    onPress={p.onToggleKeyboard}/>;

  return <View
    testID="terminal-key-bar"
    role="toolbar"
    accessibilityLabel="终端快捷按键栏"
    class="bg-sidebar border-t border-border"
    onLayout={e=>{
      const w=e.bounds.size.width;
      if(w>0 && Math.abs(w-untracked(barWidth))>0.5)barWidth.set(w);
    }}
    style={{
      flexShrink:0,
      paddingLeft:safeArea().left,
      paddingRight:safeArea().right,
      paddingBottom:p.bottomInset()
    }}>
    <If when={twoRows()} else={
      <View class="flex-row items-center" style={{gap:KEY_GAP}}>
        <AppScroll horizontal scrollbar={false} keyboardShouldPersistTaps="always" keyboardDismissMode="none"
          style={{flex:1,minWidth:0,minHeight:target}}
          contentStyle={{flexGrow:1,flexDirection:'row',gap:KEY_GAP,paddingLeft:KEY_PADDING,paddingVertical:space.xs}}>
          {primaryKeys()}
          {navigationKeys()}
        </AppScroll>
        <View class="flex-row" style={{width:keyWidth()+KEY_PADDING,paddingRight:KEY_PADDING}}>{keyboardKey()}</View>
      </View>
    }>
      <View style={{gap:space.sm,paddingHorizontal:KEY_PADDING,paddingVertical:space.xs}}>
        <View class="flex-row" style={{gap:KEY_GAP}}>{primaryKeys()}{keyboardKey()}</View>
        <View class="flex-row" style={{gap:KEY_GAP}}>{navigationKeys()}</View>
      </View>
    </If>
  </View>;
}
