import {effect,signal} from 'nsh';
import {expect,test} from 'nsh/test';
import {TextEngine,type ApkDownloadProgress,type ApkRelease} from 'workbench-mobile-native';
import {codedError} from '../shared/request';
import {
  compareApkVersions,
  createApkUpdate,
  formatApkBytes,
  formatApkDownloadProgress,
  isAllowedReleaseUrl,
  isNewerApkVersion,
  shouldPromptApkUpdate,
  type ApkUpdateOptions
} from './apkUpdate';

const SAMPLE_RELEASE:ApkRelease={
  version:'0.0.3',
  build:61,
  url:'https://github.com/Arturia552/avaloon/releases/download/android-v0.0.3+61/Avalonz.apk',
  notes:'- 修复同步体验\n- 查看 [发布说明](https://github.com/Arturia552/avaloon/releases)'
};

async function flush(turns=6){
  for(let i=0;i<turns;i++){
    await new Promise<void>(resolve=>{setTimeout(resolve,0);});
  }
}

type Gate<T=void>={
  promise:Promise<T>;
  resolve:(value:T)=>void;
  reject:(error:unknown)=>void;
};

function gate<T=void>():Gate<T>{
  let resolve!:(value:T)=>void;
  let reject!:(error:unknown)=>void;
  const promise=new Promise<T>((res,rej)=>{
    resolve=res;
    reject=rej;
  });
  return {promise,resolve,reject};
}

function createMemoryStorage(initial?:Record<string,string>,options?:{failSet?:boolean}){
  const map=new Map<string,string>(Object.entries(initial??{}));
  let failSet=!!options?.failSet;
  return {
    map,
    setFailSet(next:boolean){failSet=next;},
    storage:{
      async getItem(key:string){
        return map.get(key)??null;
      },
      async setItem(key:string,value:string){
        if(failSet)throw Error('存储不可用');
        map.set(key,value);
      }
    }
  };
}

function mountApkUpdate(options:ApkUpdateOptions){
  const alive=signal(true);
  let ctrl!:ReturnType<typeof createApkUpdate>;
  effect(()=>{
    if(alive())ctrl=createApkUpdate(options);
  });
  return {
    ctrl,
    dispose:()=>{alive.set(false);}
  };
}

test('version comparison and prompt eligibility follow SemVer ordering and reject invalid inputs',async()=>{
  expect(compareApkVersions('0.0.3','0.0.2',TextEngine.compareVersions)).toBe(1);
  expect(compareApkVersions('0.0.2','0.0.10',TextEngine.compareVersions)).toBe(-1);
  expect(compareApkVersions('0.0.2','0.0.2',TextEngine.compareVersions)).toBe(0);
  expect(compareApkVersions('1.0.0','1.0.0-rc.1',TextEngine.compareVersions)).toBe(1);
  expect(compareApkVersions('1.0.0-beta.11','1.0.0-beta.2',TextEngine.compareVersions)).toBe(1);
  expect(compareApkVersions('v1.0.0','1.0.0',TextEngine.compareVersions)).toBeNull();
  expect(compareApkVersions('','1.0.0',TextEngine.compareVersions)).toBeNull();

  expect(isNewerApkVersion('0.0.10','0.0.2')).toBe(true);
  expect(isNewerApkVersion('0.0.2','0.0.2')).toBe(false);
  expect(isNewerApkVersion('0.0.1','0.0.2')).toBe(false);
  expect(isNewerApkVersion('invalid','0.0.2')).toBe(false);

  expect(shouldPromptApkUpdate('0.0.3',null)).toBe(true);
  expect(shouldPromptApkUpdate('0.0.3','0.0.3')).toBe(false);
  expect(shouldPromptApkUpdate('0.0.3','0.0.4')).toBe(false);
  expect(shouldPromptApkUpdate('0.0.4','0.0.3')).toBe(true);
  expect(shouldPromptApkUpdate('0.0.3','corrupt-version')).toBe(true);

  const mem=createMemoryStorage();
  const invalid=mountApkUpdate({
    currentVersion:'not-semver',
    autoCheck:false,
    storage:mem.storage,
    checkUpdate:async()=>SAMPLE_RELEASE
  });
  try{
    await invalid.ctrl.check('settings');
    expect(invalid.ctrl.error()).toBe('无法读取当前版本');
    expect(invalid.ctrl.release()).toBeNull();
    expect(invalid.ctrl.statusDot()).toBeUndefined();
  }finally{
    invalid.dispose();
  }

  let remote:ApkRelease|null=null;
  const checkHost=mountApkUpdate({
    currentVersion:'0.0.10',
    autoCheck:false,
    storage:mem.storage,
    checkUpdate:async()=>remote
  });
  try{
    await checkHost.ctrl.check('settings');
    expect(checkHost.ctrl.message()).toBe('暂无正式版本');
    expect(checkHost.ctrl.release()).toBeNull();

    remote={...SAMPLE_RELEASE,version:'0.0.2'};
    await checkHost.ctrl.check('settings');
    expect(checkHost.ctrl.message()).toBe('已是最新版本');
    expect(checkHost.ctrl.release()).toBeNull();

    remote={...SAMPLE_RELEASE,version:'0.0.10'};
    await checkHost.ctrl.check('settings');
    expect(checkHost.ctrl.message()).toBe('已是最新版本');
    expect(checkHost.ctrl.release()).toBeNull();

    remote={...SAMPLE_RELEASE,version:'0.0.11'};
    await checkHost.ctrl.check('settings');
    expect(checkHost.ctrl.release()?.version).toBe('0.0.11');
    expect(checkHost.ctrl.message()).toBe('');
    expect(checkHost.ctrl.prompt()).toBe(false);
    expect(checkHost.ctrl.statusDot()).toEqual({tone:'success',activity:'static'});
  }finally{
    checkHost.dispose();
  }
});

test('byte formatting, progress summaries, and safe release link validation cover boundaries',()=>{
  expect(formatApkBytes(0)).toBe('0 B');
  expect(formatApkBytes(-128)).toBe('0 B');
  expect(formatApkBytes(Number.NaN)).toBe('0 B');
  expect(formatApkBytes(Number.POSITIVE_INFINITY)).toBe('0 B');
  expect(formatApkBytes(512)).toBe('512 B');
  expect(formatApkBytes(1023)).toBe('1023 B');
  expect(formatApkBytes(1024)).toBe('1.0 KB');
  expect(formatApkBytes(1536)).toBe('1.5 KB');
  expect(formatApkBytes(10*1024)).toBe('10 KB');
  expect(formatApkBytes(512*1024)).toBe('512 KB');
  expect(formatApkBytes(1023*1024)).toBe('1023 KB');
  expect(formatApkBytes(1024*1024-1)).toBe('1.0 MB');
  expect(formatApkBytes(1024*1024)).toBe('1.0 MB');
  expect(formatApkBytes(Math.round(12.34*1024*1024))).toBe('12.3 MB');
  expect(formatApkBytes(120*1024*1024)).toBe('120 MB');
  expect(formatApkBytes(1024*1024*1024)).toBe('1.00 GB');

  expect(formatApkDownloadProgress(5*1024*1024,20*1024*1024)).toBe('已下载 5.0 MB / 20.0 MB');
  expect(formatApkDownloadProgress(512*1024,null)).toBe('已下载 512 KB');
  expect(formatApkDownloadProgress(0,null)).toBe('正在下载安装包');

  expect(isAllowedReleaseUrl('https://github.com/Arturia552/avaloon/releases')).toBe(true);
  expect(isAllowedReleaseUrl('http://example.com/notes')).toBe(true);
  expect(isAllowedReleaseUrl('  https://example.com/a?x=1  ')).toBe(true);
  expect(isAllowedReleaseUrl('javascript:alert(1)')).toBe(false);
  expect(isAllowedReleaseUrl('file:///etc/passwd')).toBe(false);
  expect(isAllowedReleaseUrl('workbench://pair?pc=1')).toBe(false);
  expect(isAllowedReleaseUrl('https://')).toBe(false);
  expect(isAllowedReleaseUrl('')).toBe(false);
});

test('cancelDownload aborts active transfer, resets progress, and isolates stale rejections from retry',async()=>{
  const mem=createMemoryStorage();
  const attempts:Array<{
    onProgress?:(progress:ApkDownloadProgress)=>void;
    signal?:AbortSignal;
    aborted:boolean;
    finish:Gate<void>;
  }>=[];
  let installCalls=0;

  const mounted=mountApkUpdate({
    currentVersion:'0.0.2',
    autoCheck:false,
    storage:mem.storage,
    checkUpdate:async()=>SAMPLE_RELEASE,
    downloadApk:async(_url,onProgress,abortSignal)=>{
      const entry={
        onProgress:onProgress??undefined,
        signal:abortSignal??undefined,
        aborted:false,
        finish:gate()
      };
      abortSignal?.addEventListener('abort',()=>{entry.aborted=true;},{once:true});
      attempts.push(entry);
      await entry.finish.promise;
    },
    installApk:async()=>{installCalls++;}
  });

  try{
    await mounted.ctrl.check('settings');
    expect(mounted.ctrl.cancelDownload()).toBe(false);

    const firstDownload=mounted.ctrl.download();
    expect(mounted.ctrl.phase()).toBe('downloading');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'primary',activity:'running',pulse:true});
    expect(attempts.length).toBe(1);

    attempts[0].onProgress?.({received:5*1024*1024,total:20*1024*1024});
    expect(mounted.ctrl.received()).toBe(5*1024*1024);
    expect(mounted.ctrl.total()).toBe(20*1024*1024);
    expect(mounted.ctrl.percent()).toBe(25);

    expect(mounted.ctrl.cancelDownload()).toBe(true);
    expect(attempts[0].aborted).toBe(true);
    expect(mounted.ctrl.phase()).toBe('idle');
    expect(mounted.ctrl.received()).toBe(0);
    expect(mounted.ctrl.total()).toBeNull();
    expect(mounted.ctrl.percent()).toBeUndefined();
    expect(mounted.ctrl.error()).toBe('');
    expect(mounted.ctrl.message()).toBe('已取消下载');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'success',activity:'static'});
    expect(mounted.ctrl.cancelDownload()).toBe(false);

    // Late progress from cancelled transfer is ignored.
    attempts[0].onProgress?.({received:10*1024*1024,total:20*1024*1024});
    expect(mounted.ctrl.received()).toBe(0);

    // Start retry before first attempt rejects; stale abort rejection must not clobber retry.
    const secondDownload=mounted.ctrl.download();
    expect(attempts.length).toBe(2);
    expect(mounted.ctrl.phase()).toBe('downloading');
    attempts[1].onProgress?.({received:10*1024*1024,total:20*1024*1024});
    expect(mounted.ctrl.percent()).toBe(50);

    const abortErr=codedError('请求已取消','ABORT_ERR');
    abortErr.name='AbortError';
    attempts[0].finish.reject(abortErr);
    await firstDownload;
    expect(mounted.ctrl.phase()).toBe('downloading');
    expect(mounted.ctrl.percent()).toBe(50);
    expect(mounted.ctrl.error()).toBe('');
    expect(installCalls).toBe(0);

    attempts[1].finish.resolve();
    await secondDownload;
    expect(installCalls).toBe(1);
    expect(mounted.ctrl.phase()).toBe('idle');
    expect(mounted.ctrl.message()).toBe('请在系统中确认安装');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'warning',activity:'waiting',pulse:true});
  }finally{
    for(const item of attempts)item.finish.resolve();
    mounted.dispose();
  }
});

test('dismiss persists dismissed version, suppresses same-version startup prompt, re-prompts on newer version, and rolls back on storage error',async()=>{
  const mem=createMemoryStorage();
  const first=mountApkUpdate({
    currentVersion:'0.0.2',
    autoCheck:true,
    storage:mem.storage,
    checkUpdate:async()=>SAMPLE_RELEASE
  });
  try{
    await flush();
    expect(first.ctrl.release()?.version).toBe('0.0.3');
    expect(first.ctrl.prompt()).toBe(true);

    const dismissPromise=first.ctrl.dismiss();
    expect(first.ctrl.prompt()).toBe(false);
    await dismissPromise;
    expect(mem.map.get('android-update-dismissed-version')).toBe('0.0.3');
  }finally{
    first.dispose();
  }

  const sameVersion=mountApkUpdate({
    currentVersion:'0.0.2',
    autoCheck:true,
    storage:mem.storage,
    checkUpdate:async()=>SAMPLE_RELEASE
  });
  try{
    await flush();
    expect(sameVersion.ctrl.release()?.version).toBe('0.0.3');
    expect(sameVersion.ctrl.prompt()).toBe(false);
    expect(sameVersion.ctrl.statusDot()).toEqual({tone:'success',activity:'static'});
  }finally{
    sameVersion.dispose();
  }

  const newerVersion=mountApkUpdate({
    currentVersion:'0.0.2',
    autoCheck:true,
    storage:mem.storage,
    checkUpdate:async()=>({...SAMPLE_RELEASE,version:'0.0.4',build:62})
  });
  try{
    await flush();
    expect(newerVersion.ctrl.release()?.version).toBe('0.0.4');
    expect(newerVersion.ctrl.prompt()).toBe(true);

    mem.setFailSet(true);
    await newerVersion.ctrl.dismiss();
    expect(newerVersion.ctrl.prompt()).toBe(true);
    expect(newerVersion.ctrl.error()).toBe('存储不可用');
  }finally{
    newerVersion.dispose();
  }
});

test('statusDot semantics transition across checking, available, downloading, installing, confirm-waiting, and cached reinstall',async()=>{
  const mem=createMemoryStorage();
  const checkGate=gate<ApkRelease|null>();
  const downloadGate=gate<void>();
  const installGates:Array<Gate<void>>=[];
  let downloadCalls=0;
  let nextCheck:Promise<ApkRelease|null>=checkGate.promise;

  const mounted=mountApkUpdate({
    currentVersion:'0.0.2',
    autoCheck:false,
    storage:mem.storage,
    checkUpdate:()=>nextCheck,
    downloadApk:async()=>{
      downloadCalls++;
      await downloadGate.promise;
    },
    installApk:async()=>{
      const g=gate();
      installGates.push(g);
      await g.promise;
    }
  });

  try{
    expect(mounted.ctrl.statusDot()).toBeUndefined();

    const checking=mounted.ctrl.check('settings');
    expect(mounted.ctrl.phase()).toBe('checking');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'primary',activity:'running',pulse:true});

    checkGate.resolve(SAMPLE_RELEASE);
    await checking;
    expect(mounted.ctrl.phase()).toBe('idle');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'success',activity:'static'});

    const firstInstall=mounted.ctrl.download();
    expect(mounted.ctrl.phase()).toBe('downloading');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'primary',activity:'running',pulse:true});
    expect(downloadCalls).toBe(1);

    downloadGate.resolve();
    await flush();
    expect(mounted.ctrl.phase()).toBe('installing');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'warning',activity:'waiting',pulse:true});
    expect(installGates.length).toBe(1);

    installGates[0].resolve();
    await firstInstall;
    expect(mounted.ctrl.phase()).toBe('idle');
    expect(mounted.ctrl.message()).toBe('请在系统中确认安装');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'warning',activity:'waiting',pulse:true});

    // Reopening installer for already-downloaded APK skips download and enters waiting install state directly.
    const reinstall=mounted.ctrl.download();
    expect(downloadCalls).toBe(1);
    expect(mounted.ctrl.phase()).toBe('installing');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'warning',activity:'waiting',pulse:true});
    expect(installGates.length).toBe(2);

    installGates[1].reject(Error('无法拉起安装器'));
    await reinstall;
    expect(mounted.ctrl.phase()).toBe('idle');
    expect(mounted.ctrl.error()).toBe('无法拉起安装器');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'success',activity:'static'});

    // Subsequent check returning no release clears statusDot.
    nextCheck=Promise.resolve(null);
    await mounted.ctrl.check('settings');
    expect(mounted.ctrl.release()).toBeNull();
    expect(mounted.ctrl.message()).toBe('暂无正式版本');
    expect(mounted.ctrl.statusDot()).toBeUndefined();
  }finally{
    checkGate.resolve(null);
    downloadGate.resolve();
    for(const g of installGates)g.resolve();
    mounted.dispose();
  }
});

test('non-abort download failure surfaces error while preserving available statusDot for retry',async()=>{
  const mem=createMemoryStorage();
  let calls=0;
  let installCalls=0;
  const mounted=mountApkUpdate({
    currentVersion:'0.0.2',
    autoCheck:false,
    storage:mem.storage,
    checkUpdate:async()=>SAMPLE_RELEASE,
    downloadApk:async()=>{
      calls++;
      if(calls===1)throw Error('网络连接中断');
    },
    installApk:async()=>{installCalls++;}
  });
  try{
    await mounted.ctrl.check('settings');
    await mounted.ctrl.download();
    expect(mounted.ctrl.phase()).toBe('idle');
    expect(mounted.ctrl.error()).toBe('网络连接中断');
    expect(mounted.ctrl.message()).toBe('');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'success',activity:'static'});
    expect(installCalls).toBe(0);

    await mounted.ctrl.download();
    expect(mounted.ctrl.error()).toBe('');
    expect(mounted.ctrl.message()).toBe('请在系统中确认安装');
    expect(mounted.ctrl.statusDot()).toEqual({tone:'warning',activity:'waiting',pulse:true});
    expect(installCalls).toBe(1);
  }finally{
    mounted.dispose();
  }
});
