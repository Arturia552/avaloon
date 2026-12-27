import {expect,test} from 'nsh/test';
import {TerminalClientEngine,TerminalKeyEncoder} from 'workbench-native';
import {registerNativeEngines} from '../../shared/nativeEngines';
import {
  encodeBracketedPaste,
  encodeCtrlKey,
  encodeTerminalKey
} from '../../shared/terminal';
import {
  sliceUtf8FromByteOffset,
  trimUtf8Tail,
  utf8ByteLength
} from './RepoTerminal';

test('native TerminalKeyEncoder matches JS fallback across Ctrl, VT100/xterm keys, bracketed paste, and UTF-8 helpers',()=>{
  const probe=()=>({
    ctrl:[
      'a','z','A','Z','@',' ','2','[','3','\\','4',']','5','^','6','_','/','7','?','8','','ab','中'
    ].map(ch=>encodeCtrlKey(ch)),
    keys:[
      encodeTerminalKey('Shift'),
      encodeTerminalKey('a',{meta:true}),
      encodeTerminalKey('Enter'),
      encodeTerminalKey('Enter',{alt:true}),
      encodeTerminalKey('Tab'),
      encodeTerminalKey('Tab',{shift:true}),
      encodeTerminalKey('Tab',{alt:true}),
      encodeTerminalKey('Escape'),
      encodeTerminalKey('Backspace'),
      encodeTerminalKey('Backspace',{alt:true}),
      encodeTerminalKey('Backspace',{ctrl:true}),
      encodeTerminalKey('Backspace',{ctrl:true,alt:true}),
      encodeTerminalKey('ArrowUp'),
      encodeTerminalKey('ArrowUp',{applicationCursor:true}),
      encodeTerminalKey('ArrowRight',{ctrl:true,shift:true}),
      encodeTerminalKey('Home',{alt:true}),
      encodeTerminalKey('F1'),
      encodeTerminalKey('F4',{ctrl:true}),
      encodeTerminalKey('Delete'),
      encodeTerminalKey('PageUp',{alt:true}),
      encodeTerminalKey('F12',{ctrl:true,alt:true}),
      encodeTerminalKey({key:'c',ctrlKey:true,altKey:true}),
      encodeTerminalKey('🚀'),
      encodeTerminalKey('中',{alt:true}),
      encodeTerminalKey('UnknownMulti')
    ],
    pastes:[
      encodeBracketedPaste('a\r\nb\nc\rd',false),
      encodeBracketedPaste('hi\x1b[200~bad\x1b[201~\r\nend',true)
    ],
    utf8:{
      len:utf8ByteLength('a中🚀b'),
      slice0:sliceUtf8FromByteOffset('a中🚀b',0),
      slice4:sliceUtf8FromByteOffset('a中🚀b',4),
      slice9:sliceUtf8FromByteOffset('a中🚀b',9),
      slice2:sliceUtf8FromByteOffset('a中🚀b',2),
      sliceNeg:sliceUtf8FromByteOffset('a中🚀b',-3),
      trim6:trimUtf8Tail('a中🚀b',6),
      trim4:trimUtf8Tail('a中🚀b',4),
      trim0:trimUtf8Tail('a中🚀b',0)
    }
  });

  try{
    registerNativeEngines(null);
    const js=probe();
    registerNativeEngines({TerminalClientEngine,TerminalKeyEncoder});
    const native=probe();
    expect(native).toEqual(js);
  }finally{
    registerNativeEngines(null);
  }
});
