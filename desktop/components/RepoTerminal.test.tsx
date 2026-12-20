import {effect,signal} from 'nsh';
import {expect,test} from 'nsh/test';
import {TerminalClientEngine,TerminalKeyEncoder} from 'workbench-native';
import {registerNativeEngines} from '../../shared/nativeEngines';
import type {RequestFn,RequestOptions} from '../../shared/request';
import {
  encodeBracketedPaste,
  encodeCtrlKey,
  encodeTerminalKey,
  TERMINAL_ROUTES,
  type TerminalAttachRequest,
  type TerminalAttachResponse,
  type TerminalDetachRequest,
  type TerminalInputRequest,
  type TerminalRestartRequest,
  type TerminalStreamEvent
} from '../../shared/terminal';
import {type RepoStore} from '../store/repoStore';
import {
  createRepoTerminalController,
  sliceUtf8FromByteOffset,
  trimUtf8Tail,
  utf8ByteLength,
  type TerminalRefLike
} from './RepoTerminal';

const flush=async(turns=4)=>{
  for(let i=0;i<turns;i++){
    await new Promise<void>(resolve=>{setTimeout(resolve,0);});
  }
};

function gate(){
  let release!:()=>void;
  const wait=new Promise<void>(resolve=>{release=resolve;});
  return {wait,release};
}

function createFakeTerminal(){
  const ops:Array<{kind:'reset'}|{kind:'write';data:string}>=[];
  let clearInputCount=0;
  let focusCount=0;
  const ref:TerminalRefLike={
    write(data:string){ops.push({kind:'write',data});},
    reset(){ops.push({kind:'reset'});},
    focus(){focusCount++;},
    clearInput(){clearInputCount++;}
  };
  return {
    ref,
    ops,
    resets:()=>ops.filter(op=>op.kind==='reset').length,
    writes:()=>ops.filter((op):op is {kind:'write';data:string}=>op.kind==='write').map(op=>op.data),
    screenText:()=>{
      let text='';
      for(const op of ops){
        if(op.kind==='reset')text='';
        else text+=op.data;
      }
      return text;
    },
    clearInputCount:()=>clearInputCount,
    focusCount:()=>focusCount
  };
}

type RecordedCall={route:string;body:Record<string,unknown>};

function createMockRepo(options:{
  mobile?:boolean;
  peerId?:string;
  disconnected?:()=>boolean;
  onRequest:(route:string,body:Record<string,unknown>)=>unknown|Promise<unknown>;
}){
  const calls:RecordedCall[]=[];
  const terminalListeners=new Set<(event:TerminalStreamEvent)=>void>();
  const topicListeners=new Set<(topic:string)=>void>();

  const request:RequestFn=async <T,>(route:string,body:object,reqOptions?:RequestOptions)=>{
    const record=body as Record<string,unknown>;
    calls.push({route,body:record});
    const result=await options.onRequest(route,record);
    reqOptions?.signal?.throwIfAborted();
    return result as T;
  };
  request.subscribeTerminal=listener=>{
    terminalListeners.add(listener);
    return ()=>{terminalListeners.delete(listener);};
  };
  request.subscribe=listener=>{
    topicListeners.add(listener);
    return ()=>{topicListeners.delete(listener);};
  };

  const repo={
    request,
    mobile:!!options.mobile,
    peerId:options.peerId??'',
    disconnected:options.disconnected??(()=>false)
  } as unknown as RepoStore;

  return {
    repo,
    calls,
    emitTerminal:(event:TerminalStreamEvent)=>{
      for(const listener of terminalListeners)listener(event);
    },
    emitTopic:(topic:string)=>{
      for(const listener of topicListeners)listener(topic);
    }
  };
}

function makeAttachResponse(overrides:Partial<TerminalAttachResponse>&{root:string;clientId?:string}):TerminalAttachResponse{
  const data=overrides.data??'';
  const startOffset=overrides.startOffset??0;
  const cursor=overrides.cursor??(startOffset+utf8ByteLength(data));
  return {
    root:overrides.root,
    generation:overrides.generation??1,
    status:overrides.status??'running',
    exitCode:overrides.exitCode??null,
    shell:overrides.shell??'C:\\Program Files\\PowerShell\\7\\pwsh.exe',
    cols:overrides.cols??80,
    rows:overrides.rows??24,
    activeClientId:overrides.activeClientId!==undefined?overrides.activeClientId:(overrides.clientId??'client-1'),
    ...(overrides.interacted!==undefined?{interacted:overrides.interacted}:{}),
    reset:overrides.reset??true,
    startOffset,
    cursor,
    data
  };
}

test('late attach and restart release host registrations after hiding, switching repos or unmounting',async()=>{
  for(const operation of ['attach','restart'] as const){
    for(const leave of ['hide','switch','unmount'] as const){
      const root=signal('/repo/a');
      const active=signal(true);
      const mounted=signal(true);
      const registration=gate();
      const owners=new Map<string,string>();
      const mock=createMockRepo({
        onRequest:async(route,body)=>{
          const {root,clientId}=body as TerminalDetachRequest;
          if(route===TERMINAL_ROUTES.detach){
            if(owners.get(root)===clientId)owners.delete(root);
            return {ok:true};
          }
          if(route!==TERMINAL_ROUTES.attach && route!==TERMINAL_ROUTES.restart)throw Error('unexpected route '+route);
          if(route===TERMINAL_ROUTES[operation] && root==='/repo/a')await registration.wait;
          owners.set(root,clientId);
          return makeAttachResponse({root,clientId,data:root});
        }
      });
      let ctrl!:ReturnType<typeof createRepoTerminalController>;
      effect(()=>{
        if(mounted())ctrl=createRepoTerminalController({repo:mock.repo,root,active,onCloseView:()=>{}});
      });
      try{
        await flush();
        const restart=operation==='restart'?ctrl.restart():undefined;
        await flush();
        expect(mock.calls.at(-1)?.route).toBe(TERMINAL_ROUTES[operation]);
        if(leave==='hide')active.set(false);
        else if(leave==='switch')root.set('/repo/b');
        else mounted.set(false);
        await flush();
        if(leave==='switch')expect(owners.get('/repo/b')).toBe(ctrl.clientId);

        registration.release();
        if(restart)expect(await restart).toBe(false);
        await flush();
        expect(owners.has('/repo/a')).toBe(false);
        if(leave==='switch'){
          expect(ctrl.attached()).toBe(true);
          expect(owners.get('/repo/b')).toBe(ctrl.clientId);
        }else if(leave==='hide'){
          expect(ctrl.attached()).toBe(false);
          expect(ctrl.restarting()).toBe(false);
        }
      }finally{
        registration.release();
        mounted.set(false);
      }
    }
  }
});

test('disconnect and reconnect automatically re-attach with delta resume, overflow reset, and gap recovery',async()=>{
  const disconnected=signal(false);
  let attachCalls=0;
  let resolveInitialAttach!:((value:TerminalAttachResponse)=>void);

  const mock=createMockRepo({
    mobile:true,
    disconnected,
    onRequest:(route,body)=>{
      if(route===TERMINAL_ROUTES.attach){
        const req=body as unknown as TerminalAttachRequest;
        attachCalls++;
        if(attachCalls===1){
          return new Promise<TerminalAttachResponse>(resolve=>{resolveInitialAttach=resolve;});
        }
        if(attachCalls===2){
          expect(req.generation).toBe(1);
          expect(req.cursor).toBe(10);
          return makeAttachResponse({root:req.root,clientId:req.clientId,generation:1,reset:false,startOffset:10,data:'-delta'});
        }
        if(attachCalls===3){
          expect(req.generation).toBe(1);
          expect(req.cursor).toBe(16);
          return makeAttachResponse({root:req.root,clientId:req.clientId,generation:1,reset:true,startOffset:700_000,data:'redrawn'});
        }
        // Gap recovery attach
        expect(req.generation).toBe(1);
        expect(req.cursor).toBe(700_007);
        return makeAttachResponse({root:req.root,clientId:req.clientId,generation:1,reset:false,startOffset:700_007,data:'-gap-filled'});
      }
      if(route===TERMINAL_ROUTES.detach)return {ok:true};
      throw Error('unexpected route '+route);
    }
  });

  const term=createFakeTerminal();
  const alive=signal(true);
  let ctrl!:ReturnType<typeof createRepoTerminalController>;
  effect(()=>{
    if(!alive())return;
    ctrl=createRepoTerminalController({
      repo:mock.repo,
      root:()=>'/repo/net',
      active:()=>true,
      clientId:'mobile-1',
      resizeDebounceMs:0,
      onCloseView:()=>{}
    });
    ctrl.bindTerminal(term.ref);
  });

  try{
    await flush();
    expect(ctrl.attaching()).toBe(true);

    // Output arriving while /terminal/attach is in flight is buffered and applied cleanly after attach resolves
    mock.emitTerminal({kind:'output',root:'/repo/net',generation:1,startOffset:5,cursor:10,data:'world'});
    resolveInitialAttach(makeAttachResponse({root:'/repo/net',clientId:'mobile-1',generation:1,reset:true,startOffset:0,data:'hello'}));
    await flush();
    expect(term.resets()).toBe(1);
    expect(term.screenText()).toBe('helloworld');
    expect(ctrl.cursor()).toBe(10);

    // Short disconnect -> reconnect resumes without reset()
    disconnected.set(true);
    await flush();
    expect(ctrl.attached()).toBe(false);
    expect(mock.calls.some(c=>c.route===TERMINAL_ROUTES.detach)).toBe(false);
    expect(term.screenText()).toBe('helloworld');

    disconnected.set(false);
    await flush();
    expect(ctrl.attached()).toBe(true);
    expect(term.resets()).toBe(1);
    expect(term.screenText()).toBe('helloworld-delta');
    expect(ctrl.cursor()).toBe(16);

    // Long disconnect -> overflow reset + safe replay
    disconnected.set(true);
    await flush();
    disconnected.set(false);
    await flush();
    expect(term.resets()).toBe(2);
    expect(term.screenText()).toBe('redrawn');
    expect(ctrl.cursor()).toBe(700_007);

    // Out-of-order gap event triggers automatic re-attach without corrupting screen
    mock.emitTerminal({kind:'output',root:'/repo/net',generation:1,startOffset:700_020,cursor:700_025,data:'LATER'});
    await flush();
    expect(attachCalls).toBe(4);
    expect(term.resets()).toBe(2);
    expect(term.screenText()).toBe('redrawn-gap-filled');
  }finally{
    alive.set(false);
  }
});

test('input queue sends first key at 0ms, coalesces in-flight keys, chunks 64 KiB on UTF-8 boundaries, and drops pending keys on switch, restart or disconnect',async()=>{
  const root=signal('/repo/a');
  const disconnected=signal(false);
  const inputCalls:TerminalInputRequest[]=[];
  const interactedChanges:Array<{root:string;interacted:boolean}>=[];
  let activeGate:ReturnType<typeof gate>|null=null;
  let generation=1;

  const mock=createMockRepo({
    disconnected,
    onRequest:async(route,body)=>{
      if(route===TERMINAL_ROUTES.attach){
        const req=body as unknown as TerminalAttachRequest;
        return makeAttachResponse({root:req.root,clientId:req.clientId,generation,interacted:false,data:'$ '});
      }
      if(route===TERMINAL_ROUTES.restart){
        const req=body as unknown as TerminalRestartRequest;
        generation++;
        return makeAttachResponse({root:req.root,clientId:req.clientId,generation,interacted:false,data:'fresh$ '});
      }
      if(route===TERMINAL_ROUTES.input){
        const req=body as unknown as TerminalInputRequest;
        inputCalls.push(req);
        const currentGate=activeGate;
        if(currentGate){
          activeGate=null;
          await currentGate.wait;
        }
        return {ok:true};
      }
      if(route===TERMINAL_ROUTES.detach)return {ok:true};
      throw Error('unexpected route '+route);
    }
  });

  const term=createFakeTerminal();
  const alive=signal(true);
  let ctrl!:ReturnType<typeof createRepoTerminalController>;
  effect(()=>{
    if(!alive())return;
    ctrl=createRepoTerminalController({
      repo:mock.repo,
      root,
      active:()=>true,
      clientId:'desktop-coalesce',
      resizeDebounceMs:0,
      onInteractedChange:(targetRoot,value)=>{interactedChanges.push({root:targetRoot,interacted:value});},
      onCloseView:()=>{}
    });
    ctrl.bindTerminal(term.ref);
  });

  try{
    await flush();
    expect(ctrl.interacted()).toBe(false);
    expect(interactedChanges).toEqual([{root:'/repo/a',interacted:false}]);

    // First keypress dispatches synchronously (0ms) without waiting for a microtask or timer
    const firstGate=gate();
    activeGate=firstGate;
    ctrl.handleData('a');
    expect(inputCalls.length).toBe(1);
    expect(inputCalls[0].data).toBe('a');

    // Keys typed while first request is in-flight coalesce into a single follow-up request
    ctrl.handleData('b');
    ctrl.handleData('c');
    ctrl.handleData('d');
    expect(inputCalls.length).toBe(1);

    firstGate.release();
    await flush();
    expect(inputCalls.map(c=>c.data)).toEqual(['a','bcd']);
    expect(ctrl.interacted()).toBe(true);
    expect(interactedChanges.at(-1)).toEqual({root:'/repo/a',interacted:true});

    // Payloads larger than 64 KiB split on UTF-8 character/surrogate boundaries
    const chunkStart=inputCalls.length;
    const prefix='x'.repeat(64*1024-2);
    ctrl.handleData(prefix+'中🚀');
    await flush();
    const sentChunks=inputCalls.slice(chunkStart).map(c=>c.data);
    expect(sentChunks).toEqual([prefix,'中🚀']);
    expect(utf8ByteLength(sentChunks[0])).toBe(64*1024-2);

    // Switching repos clears pending buffered input so stale keys never leak
    const switchGate=gate();
    activeGate=switchGate;
    ctrl.handleData('1');
    ctrl.handleData('drop-on-switch');
    expect(inputCalls.at(-1)?.data).toBe('1');
    root.set('/repo/b');
    await flush();
    switchGate.release();
    await flush();
    expect(inputCalls.some(c=>c.data.includes('drop-on-switch'))).toBe(false);
    expect(ctrl.interacted()).toBe(false);
    // /repo/a interacted status is NOT falsely cleared on switch
    expect(interactedChanges.filter(e=>e.root==='/repo/a')).toEqual([
      {root:'/repo/a',interacted:false},
      {root:'/repo/a',interacted:true}
    ]);

    // Restarting clears pending buffered input and resets interacted state
    ctrl.handleData('k');
    await flush();
    expect(ctrl.interacted()).toBe(true);
    const restartGate=gate();
    activeGate=restartGate;
    ctrl.handleData('2');
    ctrl.handleData('drop-on-restart');
    expect(await ctrl.restart()).toBe(true);
    restartGate.release();
    await flush();
    expect(inputCalls.some(c=>c.data.includes('drop-on-restart'))).toBe(false);
    expect(ctrl.interacted()).toBe(false);

    // State event updates interacted flag from host
    mock.emitTerminal({
      kind:'state',root:'/repo/b',generation:2,status:'running',exitCode:null,
      shell:'pwsh',cols:80,rows:24,activeClientId:'desktop-coalesce',interacted:true
    });
    expect(ctrl.interacted()).toBe(true);
    expect(interactedChanges.at(-1)).toEqual({root:'/repo/b',interacted:true});

    // Disconnecting clears pending buffered input so queued keys do not replay after reconnect
    const disconnectGate=gate();
    activeGate=disconnectGate;
    ctrl.handleData('3');
    ctrl.handleData('drop-on-disconnect');
    disconnected.set(true);
    await flush();
    disconnectGate.release();
    disconnected.set(false);
    await flush();
    expect(inputCalls.some(c=>c.data.includes('drop-on-disconnect'))).toBe(false);
  }finally{
    activeGate?.release();
    alive.set(false);
  }
});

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

test('native TerminalClientEngine matches JS fallback across 512 KiB ring buffer, overlap resync, frame batching, and INPUT_WINDOW=4',async()=>{
  async function runScenario(){
    const root=signal('/repo/a');
    const active=signal(true);
    const alive=signal(true);
    const inputCalls:TerminalInputRequest[]=[];
    const inputGates:ReturnType<typeof gate>[]=[];
    const toasts:string[]=[];
    let resumeCalls=0;

    const mock=createMockRepo({
      onRequest:async(route,body)=>{
        if(route===TERMINAL_ROUTES.attach){
          const req=body as unknown as TerminalAttachRequest;
          if(req.root==='/repo/a' && req.cursor===undefined){
            return {
              ...makeAttachResponse({root:req.root,clientId:req.clientId,generation:1,reset:true,startOffset:0,data:'hello'}),
              inputStream:'stream-1'
            };
          }
          if(req.root==='/repo/b'){
            return {
              ...makeAttachResponse({root:req.root,clientId:req.clientId,generation:1,reset:true,startOffset:0,data:'repo-b$ '}),
              inputStream:'stream-b'
            };
          }
          return {
            ...makeAttachResponse({
              root:req.root,
              clientId:req.clientId,
              generation:1,
              reset:false,
              startOffset:req.cursor??0,
              data:' +restored'
            }),
            inputStream:'stream-1'
          };
        }
        if(route===TERMINAL_ROUTES.resume){
          const req=body as unknown as TerminalAttachRequest;
          resumeCalls++;
          return {
            ...makeAttachResponse({
              root:req.root,
              clientId:req.clientId,
              generation:req.generation??1,
              reset:false,
              startOffset:Math.max(0,(req.cursor??0)-4),
              cursor:(req.cursor??0)+2,
              data:'🚀ok'
            }),
            inputStream:'stream-1'
          };
        }
        if(route===TERMINAL_ROUTES.input){
          const req=body as unknown as TerminalInputRequest;
          inputCalls.push(req);
          const g=gate();
          inputGates.push(g);
          await g.wait;
          return {ok:true};
        }
        if(route===TERMINAL_ROUTES.detach)return {ok:true};
        throw Error('unexpected route '+route);
      }
    });

    const term=createFakeTerminal();
    let ctrl!:ReturnType<typeof createRepoTerminalController>;
    effect(()=>{
      if(!alive())return;
      ctrl=createRepoTerminalController({
        repo:mock.repo,
        root,
        active,
        clientId:'desktop-parity',
        resizeDebounceMs:0,
        batchOutput:true,
        onToast:message=>{toasts.push(message);},
        onCloseView:()=>{}
      });
      ctrl.bindTerminal(term.ref);
    });

    try{
      await flush();
      ctrl.handleTitleChange('  vim  ');

      // Coalesce contiguous + duplicate + partial UTF-8 overlap within one frame batch.
      mock.emitTerminal({kind:'output',root:'/repo/a',generation:1,startOffset:5,cursor:11,data:' world'});
      mock.emitTerminal({kind:'output',root:'/repo/a',generation:1,startOffset:5,cursor:11,data:' world'});
      mock.emitTerminal({kind:'output',root:'/repo/a',generation:1,startOffset:8,cursor:17,data:'rld世界'});
      await flush(6);
      const afterBatchScreen=term.screenText();
      const afterBatchCursor=ctrl.cursor();

      // Overflow the 512 KiB ring buffer across a 4-byte UTF-8 boundary at the eviction point.
      const fill='a中🚀'+'x'.repeat(512*1024-8)+'尾🚀';
      const fillBytes=utf8ByteLength(fill);
      mock.emitTerminal({
        kind:'output',
        root:'/repo/a',
        generation:1,
        startOffset:17,
        cursor:17+fillBytes,
        data:fill
      });
      await flush(6);
      const cachedOverflow=ctrl.getCachedState('/repo/a');

      // Resync event resumes incrementally without resetting the screen.
      const resetsBeforeResync=term.resets();
      mock.emitTerminal({kind:'resync',root:'/repo/a',generation:1});
      await flush(6);
      const resetsAfterResync=term.resets();
      const afterResyncTail=term.screenText().slice(-12);

      // Root switch /repo/a -> /repo/b -> /repo/a restores cached replay + delta + title.
      root.set('/repo/b');
      await flush(6);
      root.set('/repo/a');
      await flush(6);
      const restoredTitle=ctrl.title();
      const restoredSuffix=term.screenText().slice(-20);

      // Ordered INPUT_WINDOW=4: 4 chunks dispatch immediately while 5th waits for contiguous head ack.
      const chunkPrefix='x'.repeat(64*1024-2);
      ctrl.handleData(chunkPrefix+'中🚀');
      ctrl.handleData('a'.repeat(64*1024));
      ctrl.handleData('b'.repeat(64*1024));
      ctrl.handleData('tail');
      const initialInFlight=inputCalls.length;
      const initialSeqs=inputCalls.map(c=>c.order?.seq);

      // Resolving seq 1 before seq 0 must NOT slide the window yet.
      inputGates[1].release();
      await flush();
      const afterOutOfOrderCount=inputCalls.length;

      // Resolving seq 0 advances both seq 0 and seq 1, dispatching seq 4 immediately.
      inputGates[0].release();
      await flush();
      const afterHeadAckCount=inputCalls.length;
      const fifthPayload=inputCalls[4]?.data;
      const fifthSeq=inputCalls[4]?.order?.seq;

      // 4 MiB queue overflow rejects write and surfaces toast without losing queued window.
      ctrl.handleData('z'.repeat(4*1024*1024+16));
      for(const g of inputGates)g.release();
      await flush();

      return {
        afterBatchScreen,
        afterBatchCursor,
        overflowBytes:cachedOverflow?.replayBytes,
        overflowHead:cachedOverflow?.replayBuffer.slice(0,4),
        overflowTail:cachedOverflow?.replayBuffer.slice(-5),
        resumeCalls,
        resyncDidReset:resetsAfterResync!==resetsBeforeResync,
        afterResyncTail,
        restoredTitle,
        restoredSuffix,
        initialInFlight,
        initialSeqs,
        afterOutOfOrderCount,
        afterHeadAckCount,
        fifthPayload,
        fifthSeq,
        toasts
      };
    }finally{
      for(const g of inputGates)g.release();
      alive.set(false);
    }
  }

  try{
    registerNativeEngines(null);
    const js=await runScenario();
    registerNativeEngines({TerminalClientEngine,TerminalKeyEncoder});
    const native=await runScenario();
    expect(native).toEqual(js);
    expect(native.overflowBytes).toBe(512*1024-1);
    expect(native.overflowHead).toBe('xxxx');
    expect(native.overflowTail).toBe('xx尾🚀');
    expect(native.resyncDidReset).toBe(false);
    expect(native.afterResyncTail.endsWith('尾🚀ok')).toBe(true);
    expect(native.restoredTitle).toBe('vim');
    expect(native.restoredSuffix.endsWith('尾🚀ok +restored')).toBe(true);
    expect(native.initialInFlight).toBe(4);
    expect(native.initialSeqs).toEqual([0,1,2,3]);
    expect(native.afterOutOfOrderCount).toBe(4);
    expect(native.afterHeadAckCount).toBe(5);
    expect(native.fifthPayload).toBe('tail');
    expect(native.fifthSeq).toBe(4);
    expect(native.toasts).toEqual(['终端输入积压超过 4 MiB，本次未发送']);

    const raw=new TerminalClientEngine();
    expect(raw.pendingInputBytes).toBe(0);
    raw.dispose();
    expect(()=>raw.pendingInputBytes).toThrow();
  }finally{
    registerNativeEngines(null);
  }
});
