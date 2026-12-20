import {expect,test} from 'nsh/test';
import {TerminalClientEngine,TerminalKeyEncoder} from 'workbench-mobile-native';
import {registerNativeEngines} from '../shared/nativeEngines';
import {codedError,errorCode} from '../shared/request';
import {
  encodeBracketedPaste,
  encodeCtrlKey,
  encodeTerminalKey,
  TERMINAL_ROUTES
} from '../shared/terminal';
import {
  openNativeWorkspaceClient,
  withScopedAbortSignal
} from './remoteClient';
import {createTerminalKeepAliveTracker} from './Workspace';

const TEST_VECTOR={
  pc:'pc-1',
  device_id:'phone-1',
  host_pk:'8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c',
  client_seed:'0202020202020202020202020202020202020202020202020202020202020202',
  c2h:'1a518107e5662a2ee0a4df477088cb7a1e1f32f128f055a4c80fda9cb070770f'
} as const;

test('mobile native TerminalClientEngine keep-alive tracker and TerminalKeyEncoder match JS fallback',()=>{
  const runKeepAlive=()=>{
    const tracker=createTerminalKeepAliveTracker();
    const trace:boolean[]=[];
    const record=()=>trace.push(tracker.active());

    record();
    tracker.onRpcSuccess(TERMINAL_ROUTES.attach,{root:'/repo/a'},{
      root:'/repo/a',generation:1,status:'running',exitCode:null,shell:'bash',
      cols:80,rows:24,activeClientId:'m1',interacted:false,inputStream:'s1',
      reset:true,startOffset:0,cursor:2,data:'$ '
    });
    record();
    const s1=tracker.inputSession({root:'/repo/a',clientId:'m1',data:'a',order:{stream:'s1',seq:0}});
    const wrongStream=tracker.inputSession({root:'/repo/a',clientId:'m1',data:'a',order:{stream:'bad',seq:0}});

    // Same-generation state event preserves session identity and updates active state.
    tracker.onEvent({
      kind:'state',root:'/repo/a',generation:1,status:'running',exitCode:null,shell:'bash',
      cols:80,rows:24,activeClientId:'m1',interacted:true
    });
    record();
    const s1Same=tracker.inputSession({root:'/repo/a',clientId:'m1',data:'b',order:{stream:'s1',seq:1}});

    // Buffered input ack does not activate; restart mints a new session identity and clears active.
    tracker.onRpcSuccess(TERMINAL_ROUTES.restart,{root:'/repo/a'},{
      root:'/repo/a',generation:2,status:'running',exitCode:null,shell:'bash',
      cols:80,rows:24,activeClientId:'m1',inputStream:'s2',
      reset:true,startOffset:0,cursor:2,data:'$ '
    });
    record();
    const s2=tracker.inputSession({root:'/repo/a',clientId:'m1',data:'c',order:{stream:'s2',seq:0}});
    tracker.onRpcSuccess(
      TERMINAL_ROUTES.input,
      {root:'/repo/a',clientId:'m1',data:'c',order:{stream:'s2',seq:0}},
      {ok:true,buffered:true}
    );
    record();
    tracker.onRpcSuccess(
      TERMINAL_ROUTES.input,
      {root:'/repo/a',clientId:'m1',data:'c',order:{stream:'s2',seq:0}},
      {ok:true}
    );
    record();

    // Higher-generation output event evicts prior keep-alive state.
    tracker.onEvent({kind:'output',root:'/repo/a',generation:3,startOffset:0,cursor:2,data:'$ '});
    record();
    const afterEvict=tracker.inputSession({root:'/repo/a',clientId:'m1',data:'d',order:{stream:'s2',seq:1}});

    // Peer events ignored; legacy input activates and clears on resume(null) / clear().
    tracker.onRpcSuccess(TERMINAL_ROUTES.input,{root:'/repo/legacy',clientId:'m1',data:'pwd\r'},{ok:true});
    record();
    tracker.onEvent({kind:'closed',root:'/repo/legacy',generation:1,peerId:'remote'});
    record();
    tracker.onRpcSuccess(TERMINAL_ROUTES.resume,{root:'/repo/legacy'},null);
    record();

    tracker.onRpcSuccess(TERMINAL_ROUTES.input,{root:'/repo/c',clientId:'m1',data:'ls\r'},{ok:true});
    record();
    tracker.clear();
    record();

    return {
      trace,
      hasS1:Boolean(s1),
      wrongStreamUndef:wrongStream===undefined,
      sameIdentity:s1===s1Same,
      newIdentityOnRestart:Boolean(s2) && s2!==s1,
      afterEvictUndef:afterEvict===undefined,
      keys:[
        encodeCtrlKey('c'),
        encodeTerminalKey('ArrowUp',{applicationCursor:true}),
        encodeTerminalKey('F5',{ctrl:true}),
        encodeBracketedPaste('line1\r\n\x1b[201~line2',true)
      ]
    };
  };

  try{
    registerNativeEngines(null);
    const js=runKeepAlive();
    registerNativeEngines({TerminalClientEngine,TerminalKeyEncoder});
    const native=runKeepAlive();
    expect(native).toEqual(js);
    expect(native.hasS1).toBe(true);
    expect(native.wrongStreamUndef).toBe(true);
    expect(native.sameIdentity).toBe(true);
    expect(native.newIdentityOnRestart).toBe(true);
    expect(native.afterEvictUndef).toBe(true);
  }finally{
    registerNativeEngines(null);
  }
});

test('openNativeWorkspaceClient scopes reused AbortSignal per call without accumulating listeners',async()=>{
  const ctrl=new AbortController();
  let added=0;
  let removed=0;
  const listeners=new Set<unknown>();
  const trackedSignal={
    get aborted(){return ctrl.signal.aborted;},
    get reason(){return ctrl.signal.reason;},
    throwIfAborted(){ctrl.signal.throwIfAborted();},
    addEventListener(type:string,listener:unknown,opts?:unknown){
      if(type==='abort' && listener){
        added++;
        listeners.add(listener);
      }
      ctrl.signal.addEventListener(type as 'abort',listener as never,opts as never);
    },
    removeEventListener(type:string,listener:unknown){
      if(type==='abort' && listener && listeners.delete(listener)){
        removed++;
      }
      ctrl.signal.removeEventListener(type as 'abort',listener as never);
    }
  } as unknown as AbortSignal;

  const client=await openNativeWorkspaceClient({
    identity:{id:TEST_VECTOR.device_id,seed:TEST_VECTOR.client_seed},
    binding:{
      pc:TEST_VECTOR.pc,name:'Studio',host_pk:TEST_VECTOR.host_pk,
      tk:TEST_VECTOR.c2h,url:'wss://relay.example/ws'
    },
    context:{
      active:true,online:false,networkKind:'none',
      keepAlive:false,terminalKeepAlive:false
    }
  });
  try{
    const fakeFile={name:'sample.bin',type:'application/octet-stream'} as File;
    for(let i=0;i<20;i++){
      await expect(client.request('/projects',{},{signal:trackedSignal})).rejects.toMatchObject({
        code:'ERR_OFFLINE_UNCACHED'
      });
      await expect(
        client.uploadBinary('/attachments/upload',{name:'sample.bin'},new Uint8Array([1,2,3]),{signal:trackedSignal})
      ).rejects.toMatchObject({code:'ERR_OFFLINE_UNCACHED'});
      expect(await client.uploadFile(fakeFile,'blob:missing',trackedSignal)).toBe(null);
    }
    expect(added).toBe(60);
    expect(removed).toBe(60);
    expect(listeners.size).toBe(0);

    // Mid-flight parent abort propagates to the scoped child signal and cleans up the parent listener.
    let childAborted=false;
    const seen:{signal:AbortSignal|null}={signal:null};
    const inflight=withScopedAbortSignal(trackedSignal,scoped=>{
      seen.signal=scoped;
      return new Promise<void>((_,reject)=>{
        scoped?.addEventListener('abort',()=>{
          childAborted=true;
          const err=codedError('请求已取消','ABORT_ERR');
          err.name='AbortError';
          reject(err);
        },{once:true});
      });
    });
    expect(Boolean(seen.signal)).toBe(true);
    expect(seen.signal?.aborted).toBe(false);
    expect(listeners.size).toBe(1);
    ctrl.abort();
    await expect(inflight).rejects.toMatchObject({name:'AbortError',code:'ABORT_ERR'});
    expect(childAborted).toBe(true);
    expect(seen.signal?.aborted).toBe(true);
    expect(listeners.size).toBe(0);
    expect(removed).toBe(added);

    // Pre-aborted signal fails fast with AbortError without registering new listeners.
    const addedBeforePreAborted=added;
    for(const call of [
      ()=>client.request('/projects',{},{signal:trackedSignal}),
      ()=>client.uploadBinary('/attachments/upload',{name:'sample.bin'},new Uint8Array([1]),{signal:trackedSignal}),
      ()=>client.uploadFile(fakeFile,'blob:missing',trackedSignal)
    ]){
      let caught:unknown;
      try{await call();}catch(err){caught=err;}
      expect(caught instanceof Error && caught.name==='AbortError').toBe(true);
      expect(errorCode(caught)).toBe('ABORT_ERR');
    }
    expect(added).toBe(addedBeforePreAborted);
    expect(listeners.size).toBe(0);
  }finally{
    client.close();
    client.dispose?.();
  }
});
