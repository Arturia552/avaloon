import type {AlertDialogOptions} from 'nsh/base';
import {expect,test} from 'nsh/test';
import {TextEngine} from 'workbench-native';
import {
  getNativeDiffIndex,
  getNativeFederationSnapshotStore,
  getNativeSkillCatalog,
  getNativeSnapshotEngine,
  getNativeTerminalClientEngine,
  getNativeTerminalKeyEncoder,
  getNativeTextEngine,
  registerNativeEngines
} from '../shared/nativeEngines';
import type {RequestFn} from '../shared/request';
import type {SemanticTone} from '../shared/ui';
import {
  buildInstallConfirmOptions,
  createWindowsUpdate,
  summarizeReleaseNotes,
  type Release,
  type UpdateStatusDot,
  type WindowsUpdateStorage
} from './windowsUpdate';

function deferred<T=void>(){
  let resolve!:(value:T)=>void;
  let reject!:(error:unknown)=>void;
  const promise=new Promise<T>((res,rej)=>{
    resolve=res;
    reject=rej;
  });
  return {promise,resolve,reject};
}

async function flush(turns=6){
  for(let i=0;i<turns;i++){
    await new Promise<void>(resolve=>{setTimeout(resolve,0);});
  }
}

async function withTextEngine(run:()=>Promise<void>|void){
  const prev={
    DiffIndex:getNativeDiffIndex(),
    SkillCatalog:getNativeSkillCatalog(),
    TextEngine:getNativeTextEngine(),
    SnapshotEngine:getNativeSnapshotEngine(),
    FederationSnapshotStore:getNativeFederationSnapshotStore(),
    TerminalClientEngine:getNativeTerminalClientEngine(),
    TerminalKeyEncoder:getNativeTerminalKeyEncoder()
  };
  registerNativeEngines({...prev,TextEngine});
  try{
    await run();
  }finally{
    registerNativeEngines(prev);
  }
}

function makeRelease(version:string,overrides?:Partial<Release>):Release{
  return {
    version,
    notes:`- 优化 v${version} 更新交互\n- 修复已知问题`,
    url:`https://example.com/Avalonz-${version}.exe`,
    sha256:`sha256-${version}`,
    signature:`sig-${version}`,
    dismissed:false,
    ...overrides
  };
}

function createMemoryStorage(initial?:Record<string,string>){
  const data=new Map<string,string>(Object.entries(initial??{}));
  let failSet:Error|null=null;
  let failRemove:Error|null=null;
  const storage:WindowsUpdateStorage={
    async getItem(key:string){
      return data.has(key)?data.get(key)!:null;
    },
    async setItem(key:string,value:string){
      if(failSet)throw failSet;
      data.set(key,value);
    },
    async removeItem(key:string){
      if(failRemove)throw failRemove;
      data.delete(key);
    }
  };
  return {
    storage,
    get:(key:string)=>data.get(key)??null,
    setFailSet:(err:Error|null)=>{failSet=err;},
    setFailRemove:(err:Error|null)=>{failRemove=err;}
  };
}

test('buildInstallConfirmOptions builds idle and busy confirmation dialog options',()=>{
  const rel=makeRelease('0.2.42');

  expect(buildInstallConfirmOptions(rel,0,0)).toEqual({
    title:'更新到 v0.2.42？',
    description:'Avalonz 将退出，静默安装后自动重启。',
    closeOnEscape:true,
    closeOnBackdropPress:true,
    actions:[
      {id:'cancel',label:'取消',role:'cancel'},
      {id:'install',label:'更新并重启',role:'default'}
    ]
  });

  const tasksOnly=buildInstallConfirmOptions(rel,2,0);
  expect(tasksOnly.title).toBe('仍要更新到 v0.2.42？');
  expect(tasksOnly.description).toBe('更新将中断运行中的 2 项任务。Avalonz 将退出，静默安装后自动重启。');
  expect(tasksOnly.actions[1]).toEqual({id:'install',label:'仍要更新并重启',role:'destructive'});

  const terminalsOnly=buildInstallConfirmOptions(rel,0,1);
  expect(terminalsOnly.title).toBe('仍要更新到 v0.2.42？');
  expect(terminalsOnly.description).toBe('更新将中断运行中的 1 个终端。Avalonz 将退出，静默安装后自动重启。');
  expect(terminalsOnly.actions[1].role).toBe('destructive');

  const both=buildInstallConfirmOptions(rel,3.9,2.1);
  expect(both.description).toBe('更新将中断运行中的 3 项任务、2 个终端。Avalonz 将退出，静默安装后自动重启。');

  const clamped=buildInstallConfirmOptions(rel,-2,-1);
  expect(clamped.title).toBe('更新到 v0.2.42？');
  expect(clamped.actions[1].role).toBe('default');

  expect(summarizeReleaseNotes('  \n\n第一行\n第二行\n第三行\n第四行\n第五行  ',3,160)).toBe('第一行\n第二行\n第三行…');
  expect(summarizeReleaseNotes('   ')).toBe('');
});

test('createWindowsUpdate transitions state and statusDot across check, prepare, error and ready',async()=>{
  await withTextEngine(async()=>{
    const rel42=makeRelease('0.2.42');
    const mem=createMemoryStorage();
    let checkHandler:()=>Promise<Release|null>=async()=>null;
    let prepareHandler:()=>Promise<void>=async()=>{};
    let prepareCount=0;

    const request:RequestFn=async <T,>(route:string)=>{
      if(route==='/windows-update/check')return await checkHandler() as T;
      if(route==='/windows-update/prepare'){
        prepareCount++;
        await prepareHandler();
        return undefined as T;
      }
      throw new Error('unexpected route '+route);
    };

    const update=createWindowsUpdate(request,{
      current:'0.2.40',
      pollIntervalMs:0,
      storage:mem.storage
    });

    try{
      expect(update.statusDot()).toBeUndefined();
      expect(update.release()).toBeNull();
      expect(update.ready()).toBeNull();
      expect(update.titleBarRelease()).toBeNull();

      // Manual check in-flight -> primary/running, then no update -> undefined.
      const emptyGate=deferred<Release|null>();
      checkHandler=()=>emptyGate.promise;
      const emptyCheck=update.check(true);
      expect(update.manual()).toBe(true);
      expect(update.statusDot()).toEqual({tone:'primary',activity:'running'} satisfies UpdateStatusDot);
      emptyGate.resolve(null);
      await emptyCheck;
      expect(update.manual()).toBe(false);
      expect(update.message()).toBe('暂无更新');
      expect(update.messageTone()).toBe('muted');
      expect(update.statusDot()).toBeUndefined();

      // Manual check failure -> danger/static.
      checkHandler=async()=>{throw new Error('network down');};
      await update.check(true);
      expect(update.manual()).toBe(false);
      expect(update.messageTone()).toBe('danger');
      expect(update.message()).toContain('检查更新失败：');
      expect(update.statusDot()).toEqual({tone:'danger',activity:'static'} satisfies UpdateStatusDot);

      // Manual check finds release -> prepare in-flight (primary/running) -> prepare failure (danger/static).
      const failPrepareGate=deferred<void>();
      checkHandler=async()=>rel42;
      prepareHandler=()=>failPrepareGate.promise;
      const failedPrepareCheck=update.check(true);
      await flush();
      expect(update.manual()).toBe(false);
      expect(update.preparing()).toBe(true);
      expect(update.release()).toEqual(rel42);
      expect(update.ready()).toBeNull();
      expect(update.isReady()).toBe(false);
      expect(update.statusDot()).toEqual({tone:'primary',activity:'running'} satisfies UpdateStatusDot);

      failPrepareGate.reject(new Error('sha mismatch'));
      await failedPrepareCheck;
      expect(update.preparing()).toBe(false);
      expect(update.release()).toEqual(rel42);
      expect(update.ready()).toBeNull();
      expect(update.isReady()).toBe(false);
      expect(update.messageTone()).toBe('danger');
      expect(update.message()).toContain('准备更新失败：');
      expect(update.statusDot()).toEqual({tone:'danger',activity:'static'} satisfies UpdateStatusDot);

      // showDetails clears transient error while retaining non-dismissed release.
      update.showDetails(rel42);
      expect(update.message()).toBe('');
      expect(update.messageTone()).toBe('muted');
      expect(update.statusDot()).toEqual({tone:'success',activity:'static'} satisfies UpdateStatusDot);

      // Retry check succeeds and prepares release -> success/static.
      prepareHandler=async()=>{};
      await update.check(true);
      expect(prepareCount).toBe(2);
      expect(update.preparing()).toBe(false);
      expect(update.ready()).toEqual(rel42);
      expect(update.isReady()).toBe(true);
      expect(update.titleBarRelease()).toEqual(rel42);
      expect(update.statusDot()).toEqual({tone:'success',activity:'static'} satisfies UpdateStatusDot);

      // Re-checking an already prepared release skips duplicate prepare.
      await update.check(true);
      expect(prepareCount).toBe(2);
      expect(update.isReady()).toBe(true);
      expect(update.statusDot()).toEqual({tone:'success',activity:'static'} satisfies UpdateStatusDot);
    }finally{
      update.dispose();
    }
  });
});

test('dismiss and restoreReminder are non-destructive, roll back on storage errors, and yield to newer versions',async()=>{
  await withTextEngine(async()=>{
    const rel42=makeRelease('0.2.42');
    const rel43=makeRelease('0.2.43');
    const mem=createMemoryStorage();
    const toasts:Array<{text:string;tone?:SemanticTone}>=[];
    let nextRelease:Release|null=rel42;

    const request:RequestFn=async <T,>(route:string,body:object)=>{
      if(route==='/windows-update/check'){
        if(!nextRelease)return null as T;
        const {dismissed}=body as {dismissed:string|null};
        const cmp=dismissed!==null?TextEngine.compareVersions(nextRelease.version,dismissed):null;
        const isOld=cmp!==null && cmp<=0;
        return {...nextRelease,dismissed:isOld} as T;
      }
      if(route==='/windows-update/prepare')return undefined as T;
      throw new Error('unexpected route '+route);
    };

    const update=createWindowsUpdate(request,{
      current:'0.2.40',
      pollIntervalMs:0,
      storage:mem.storage,
      notify:(text,tone)=>{toasts.push({text,tone});}
    });

    try{
      await update.check(false);
      expect(update.release()).toEqual(rel42);
      expect(update.ready()).toEqual(rel42);
      expect(update.titleBarRelease()).toEqual(rel42);
      expect(update.isDismissed()).toBe(false);
      expect(update.statusDot()).toEqual({tone:'success',activity:'static'} satisfies UpdateStatusDot);

      // Dismiss hides titlebar reminder and clears statusDot without destroying release/ready.
      await update.dismiss();
      expect(update.dismissedVersion()).toBe('0.2.42');
      expect(mem.get('windows-update/dismissed-version')).toBe('0.2.42');
      expect(update.release()).toEqual(rel42);
      expect(update.ready()).toEqual(rel42);
      expect(update.isReady()).toBe(true);
      expect(update.isDismissed()).toBe(true);
      expect(update.titleBarRelease()).toBeNull();
      expect(update.statusDot()).toBeUndefined();

      // Restore reminder re-exposes titlebar release and success/static dot immediately.
      await update.restoreReminder();
      expect(update.dismissedVersion()).toBeNull();
      expect(mem.get('windows-update/dismissed-version')).toBeNull();
      expect(update.isDismissed()).toBe(false);
      expect(update.titleBarRelease()).toEqual(rel42);
      expect(update.statusDot()).toEqual({tone:'success',activity:'static'} satisfies UpdateStatusDot);

      // Storage write failure on dismiss rolls back dismissedVersion and reports danger/static.
      mem.setFailSet(new Error('disk full'));
      await update.dismiss();
      expect(update.dismissedVersion()).toBeNull();
      expect(update.titleBarRelease()).toEqual(rel42);
      expect(update.messageTone()).toBe('danger');
      expect(update.message()).toContain('无法忽略此版本：');
      expect(update.statusDot()).toEqual({tone:'danger',activity:'static'} satisfies UpdateStatusDot);
      expect(toasts.at(-1)?.tone).toBe('danger');
      mem.setFailSet(null);

      // Dismiss succeeds, then storage remove failure on restoreReminder rolls back.
      await update.dismiss();
      expect(update.dismissedVersion()).toBe('0.2.42');
      expect(update.titleBarRelease()).toBeNull();
      expect(update.statusDot()).toBeUndefined();

      mem.setFailRemove(new Error('permission denied'));
      await update.restoreReminder();
      expect(update.dismissedVersion()).toBe('0.2.42');
      expect(update.titleBarRelease()).toBeNull();
      expect(update.messageTone()).toBe('danger');
      expect(update.message()).toContain('无法恢复标题栏提醒：');
      expect(update.statusDot()).toEqual({tone:'danger',activity:'static'} satisfies UpdateStatusDot);
      expect(toasts.at(-1)?.tone).toBe('danger');
      mem.setFailRemove(null);

      // Manual check of the dismissed version keeps release visible in Settings without re-lighting titlebar/dot.
      await update.check(true);
      expect(update.release()).toEqual(rel42);
      expect(update.ready()).toEqual(rel42);
      expect(update.isDismissed()).toBe(true);
      expect(update.titleBarRelease()).toBeNull();
      expect(update.statusDot()).toBeUndefined();

      // Newer release supersedes dismissed 0.2.42 and re-enables titlebar + statusDot.
      nextRelease=rel43;
      await update.check(false);
      expect(update.release()).toEqual(rel43);
      expect(update.ready()).toEqual(rel43);
      expect(update.isDismissed()).toBe(false);
      expect(update.titleBarRelease()).toEqual(rel43);
      expect(update.statusDot()).toEqual({tone:'success',activity:'static'} satisfies UpdateStatusDot);
    }finally{
      update.dispose();
    }
  });
});

test('requestInstall checks confirmation options, beforeInstall gate, install progress, error and quit',async()=>{
  await withTextEngine(async()=>{
    const rel42=makeRelease('0.2.42');
    const mem=createMemoryStorage();
    const seenOptions:AlertDialogOptions[]=[];
    const toasts:Array<{text:string;tone?:SemanticTone}>=[];
    let confirmAction:string|null='cancel';
    let allowInstall=true;
    let installCalls=0;
    let quitCalls=0;
    let installHandler:()=>Promise<void>=async()=>{};

    const request:RequestFn=async <T,>(route:string)=>{
      if(route==='/windows-update/check')return rel42 as T;
      if(route==='/windows-update/prepare')return undefined as T;
      if(route==='/windows-update/install'){
        installCalls++;
        await installHandler();
        return undefined as T;
      }
      throw new Error('unexpected route '+route);
    };

    const update=createWindowsUpdate(request,{
      current:'0.2.40',
      pollIntervalMs:0,
      activeTasks:()=>2,
      activeTerminals:()=>1,
      beforeInstall:async()=>allowInstall,
      quit:()=>{quitCalls++;},
      storage:mem.storage,
      confirm:async opts=>{
        seenOptions.push(opts);
        return {action:confirmAction};
      },
      notify:(text,tone)=>{toasts.push({text,tone});}
    });

    try{
      await update.check(false);
      expect(update.statusDot()).toEqual({tone:'success',activity:'static'} satisfies UpdateStatusDot);

      // Cancelled confirmation aborts without calling install or quit.
      expect(await update.requestInstall()).toBe(false);
      expect(seenOptions.length).toBe(1);
      expect(seenOptions[0]).toEqual(buildInstallConfirmOptions(rel42,2,1));
      expect(installCalls).toBe(0);
      expect(quitCalls).toBe(0);
      expect(update.installing()).toBe(false);
      expect(update.statusDot()).toEqual({tone:'success',activity:'static'} satisfies UpdateStatusDot);

      // beforeInstall returning false aborts install cleanly.
      confirmAction='install';
      allowInstall=false;
      expect(await update.requestInstall()).toBe(false);
      expect(installCalls).toBe(0);
      expect(quitCalls).toBe(0);

      // Install in-flight shows primary/running, then failure transitions to danger/static.
      allowInstall=true;
      const failInstallGate=deferred<void>();
      installHandler=()=>failInstallGate.promise;
      const failedInstall=update.requestInstall();
      await flush();
      expect(update.installing()).toBe(true);
      expect(update.statusDot()).toEqual({tone:'primary',activity:'running'} satisfies UpdateStatusDot);

      failInstallGate.reject(new Error('spawn failed'));
      expect(await failedInstall).toBe(false);
      expect(installCalls).toBe(1);
      expect(quitCalls).toBe(0);
      expect(update.installing()).toBe(false);
      expect(update.messageTone()).toBe('danger');
      expect(update.message()).toContain('启动更新失败：');
      expect(update.statusDot()).toEqual({tone:'danger',activity:'static'} satisfies UpdateStatusDot);
      expect(toasts.at(-1)?.tone).toBe('danger');

      // Successful install sets exiting message, keeps primary/running dot, and invokes quit.
      installHandler=async()=>{};
      expect(await update.requestInstall()).toBe(true);
      expect(installCalls).toBe(2);
      expect(quitCalls).toBe(1);
      expect(update.installing()).toBe(true);
      expect(update.message()).toBe('正在退出 Avalonz');
      expect(update.messageTone()).toBe('muted');
      expect(update.statusDot()).toEqual({tone:'primary',activity:'running'} satisfies UpdateStatusDot);
    }finally{
      update.dispose();
    }
  });
});
