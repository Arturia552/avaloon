import {batch,cleanup,computed,effect,openUrl,platform,reduceMotion,signal,Text,untracked,View} from 'nsh';
import {
  GITHUB_ROUTES,
  type GitHubAuthConfigRequest,
  type GitHubAuthSource,
  type GitHubAuthStatus,
  type GitHubAuthStatusRequest
} from '../../shared/git';
import {formatResetCountdown,quotaSeverity} from '../../shared/quota';
import {errorCode,formatAccessError,isAbortError,type RequestFn} from '../../shared/request';
import {
  Action,AppInput,AppProgress,Collapsible,Link,SkeletonBlock,StatusDot,
  captionClass,codeFont,color,confirmAlert,createDelayedReveal,dialogStyles,focusRingClass,hapticNotify,headingClass,
  isMobilePlatform,layoutSpace,mobileMinimalCardSurface,mobileTouchSize,pressScale,pressTransition,
  pushToast,spring,tabular,typeClass,type SemanticTone
} from '../../shared/ui';

export type GitHubAuthCardProps={
  request:RequestFn;
  targetKey?:string|(()=>string);
  remote?:boolean;
  remoteMachineName?:string;
  hideMachineBadge?:boolean;
  compact?:boolean;
  offline?:boolean|(()=>boolean);
  refreshSeq?:()=>number;
};

const sectionClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;
const titleClass=`${typeClass.label} font-semibold text-muted-foreground`;

function authSourceLabel(source:GitHubAuthSource):string{
  switch(source){
    case 'pat':return '显式 PAT';
    case 'gh_cli':return '本机 gh CLI';
    default:return '匿名公开访问';
  }
}

function ghCliStatusText(st:GitHubAuthStatus):string{
  if(!st.ghAvailable)return '未检测到';
  if(st.ghLoggedIn)return st.source==='pat'?'已登录（当前优先 PAT）':'已登录';
  return '已安装，未登录';
}

function formatGitHubError(err:unknown,fallback:string):string{
  const code=errorCode(err);
  if(code==='ERR_OFFLINE_UNCACHED' || code==='ERR_SESSION_CLOSED'){
    return '目标机器已离线，重连后可管理 GitHub 凭据';
  }
  return formatAccessError(err,fallback);
}

function isHttpUrl(raw?:string):boolean{
  if(!raw)return false;
  return /^https?:\/\//i.test(raw.trim());
}

async function openExternalProfile(raw:string){
  const target=raw.trim();
  if(!isHttpUrl(target))return;
  try{
    const result=await openUrl(target);
    if(result && result.opened===false){
      pushToast('无法打开浏览器链接','danger');
    }
  }catch(e){
    pushToast('打开链接失败：'+formatAccessError(e),'danger');
  }
}

export function GitHubAuthCard(p:GitHubAuthCardProps){
  const resolvedTargetKey=computed(()=>
    typeof p.targetKey==='function'?p.targetKey():(p.targetKey??'local')
  );
  const isOffline=computed(()=>
    typeof p.offline==='function'?Boolean(p.offline()):Boolean(p.offline)
  );
  const minimal=()=>Boolean(p.remote || isMobilePlatform());
  const touch=()=>Boolean(p.remote || !platform.desktop);
  const machineName=()=>p.remoteMachineName?.trim() || '';
  const targetScopeText=()=>machineName() || (p.remote?'该 PC':'本机');

  const status=signal<GitHubAuthStatus|null>(null);
  const loading=signal(false);
  const loadError=signal('');
  const actionError=signal('');
  const mutating=signal<''|'save'|'clear'>('');
  const confirming=signal(false);
  const patInput=signal('');
  const patEditorOpen=signal(false);
  const nowMs=signal(Date.now());

  let closed=false;
  let fetchSeq=0;
  let mutationSeq=0;
  let fetchAbort:AbortController|null=null;
  let initialized=false;
  let lastScopeKey='';
  let lastScopeRequest:RequestFn|null=null;
  let wasOffline=false;
  let lastRefreshSeq=untracked(()=>p.refreshSeq?.()??0);

  cleanup(()=>{
    closed=true;
    fetchAbort?.abort();
    fetchAbort=null;
    patInput.set('');
  });

  async function loadStatus(forceRefresh:boolean){
    if(closed || untracked(isOffline))return;
    const req=untracked(()=>p.request);
    const key=untracked(resolvedTargetKey);
    fetchAbort?.abort();
    const controller=new AbortController();
    fetchAbort=controller;
    const seq=++fetchSeq;
    batch(()=>{
      loading.set(true);
      loadError.set('');
      if(forceRefresh)actionError.set('');
    });
    try{
      const body:GitHubAuthStatusRequest=forceRefresh?{forceRefresh:true}:{};
      const next=await req<GitHubAuthStatus>(GITHUB_ROUTES.authStatus,body,{signal:controller.signal});
      if(closed || seq!==fetchSeq || untracked(resolvedTargetKey)!==key || untracked(()=>p.request)!==req)return;
      batch(()=>{
        status.set(next);
        loadError.set('');
        nowMs.set(Date.now());
      });
    }catch(e){
      if(closed || seq!==fetchSeq || isAbortError(e))return;
      if(untracked(resolvedTargetKey)!==key || untracked(()=>p.request)!==req)return;
      loadError.set(formatGitHubError(e,'无法获取 GitHub 凭据状态'));
    }finally{
      if(fetchAbort===controller)fetchAbort=null;
      if(!closed && seq===fetchSeq){
        loading.set(false);
      }
    }
  }

  effect(()=>{
    const req=p.request;
    const key=resolvedTargetKey();
    const offline=isOffline();
    const refSeq=p.refreshSeq?.()??0;

    if(!initialized){
      initialized=true;
      lastScopeKey=key;
      lastScopeRequest=req;
      wasOffline=offline;
      lastRefreshSeq=refSeq;
      if(!offline){
        queueMicrotask(()=>{
          if(closed || untracked(resolvedTargetKey)!==key || untracked(()=>p.request)!==req || untracked(isOffline))return;
          void loadStatus(false);
        });
      }
      return;
    }

    const scopeChanged=key!==lastScopeKey || req!==lastScopeRequest;
    const reconnected=wasOffline && !offline;
    const wentOffline=!wasOffline && offline;
    const refreshChanged=refSeq!==lastRefreshSeq;

    lastScopeKey=key;
    lastScopeRequest=req;
    wasOffline=offline;
    lastRefreshSeq=refSeq;

    if(scopeChanged){
      fetchAbort?.abort();
      fetchAbort=null;
      fetchSeq++;
      mutationSeq++;
      queueMicrotask(()=>{
        if(closed || untracked(resolvedTargetKey)!==key || untracked(()=>p.request)!==req)return;
        batch(()=>{
          status.set(null);
          loadError.set('');
          actionError.set('');
          patInput.set('');
          patEditorOpen.set(false);
          mutating.set('');
          loading.set(false);
        });
        if(!untracked(isOffline))void loadStatus(false);
      });
      return;
    }

    if(wentOffline){
      fetchAbort?.abort();
      fetchAbort=null;
      fetchSeq++;
      queueMicrotask(()=>{
        if(!closed)loading.set(false);
      });
      return;
    }

    if(reconnected){
      queueMicrotask(()=>{
        if(closed || untracked(resolvedTargetKey)!==key || untracked(()=>p.request)!==req || untracked(isOffline))return;
        void loadStatus(false);
      });
      return;
    }

    if(refreshChanged && !offline){
      queueMicrotask(()=>{
        if(closed || untracked(resolvedTargetKey)!==key || untracked(()=>p.request)!==req || untracked(isOffline) || untracked(mutating))return;
        void loadStatus(true);
      });
    }
  });

  effect(()=>{
    const resetAt=status()?.rateLimit?.resetAt??0;
    if(!resetAt || resetAt<=0)return;
    const timer=setInterval(()=>{
      if(!closed)nowMs.set(Date.now());
    },60_000);
    return ()=>clearInterval(timer);
  });

  async function handleSavePat(){
    if(closed || untracked(isOffline) || untracked(mutating))return;
    const pat=untracked(patInput).trim();
    if(!pat)return;
    const req=untracked(()=>p.request);
    const key=untracked(resolvedTargetKey);
    fetchAbort?.abort();
    fetchAbort=null;
    fetchSeq++;
    const op=++mutationSeq;
    batch(()=>{
      loading.set(false);
      mutating.set('save');
      actionError.set('');
    });
    try{
      const body:GitHubAuthConfigRequest={pat};
      const next=await req<GitHubAuthStatus>(GITHUB_ROUTES.authConfig,body);
      if(closed || op!==mutationSeq || untracked(resolvedTargetKey)!==key || untracked(()=>p.request)!==req)return;
      batch(()=>{
        status.set(next);
        patInput.set('');
        if(!next.error)patEditorOpen.set(false);
        loadError.set('');
        actionError.set('');
        nowMs.set(Date.now());
      });
      if(next.error){
        hapticNotify('warning');
      }else{
        hapticNotify('success');
        const login=next.user?.login?.trim();
        pushToast(login?`已保存并校验 GitHub PAT（@${login}）`:'已保存并校验 GitHub PAT','success');
      }
    }catch(e){
      if(closed || op!==mutationSeq || isAbortError(e))return;
      if(untracked(resolvedTargetKey)!==key || untracked(()=>p.request)!==req)return;
      hapticNotify('error');
      actionError.set(formatGitHubError(e,'保存并校验 GitHub PAT 失败'));
    }finally{
      if(!closed && op===mutationSeq){
        mutating.set('');
      }
    }
  }

  async function handleClearPat(){
    if(closed || untracked(isOffline) || untracked(mutating) || untracked(confirming))return;
    const cur=untracked(status);
    if(!cur?.hasPat)return;
    const req=untracked(()=>p.request);
    const key=untracked(resolvedTargetKey);
    const fallbackText=cur.ghLoggedIn?'并改用本机 gh CLI 凭据。':'并改用匿名公开访问。';
    confirming.set(true);
    let answer:Awaited<ReturnType<typeof confirmAlert>>|undefined;
    try{
      answer=await confirmAlert({
        title:'清除 GitHub PAT？',
        description:`将移除${targetScopeText()}已保存的 PAT，${fallbackText}`,
        closeOnEscape:true,
        closeOnBackdropPress:true,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:'clear',label:'清除 PAT',role:'destructive'}
        ]
      });
    }catch(e){
      if(!closed)actionError.set(formatGitHubError(e,'清除 GitHub PAT 失败'));
      return;
    }finally{
      if(!closed)confirming.set(false);
    }
    if(closed || answer?.action!=='clear')return;
    if(untracked(isOffline) || untracked(mutating))return;
    if(untracked(resolvedTargetKey)!==key || untracked(()=>p.request)!==req)return;

    fetchAbort?.abort();
    fetchAbort=null;
    fetchSeq++;
    const op=++mutationSeq;
    batch(()=>{
      loading.set(false);
      mutating.set('clear');
      actionError.set('');
    });
    try{
      const body:GitHubAuthConfigRequest={pat:null};
      const next=await req<GitHubAuthStatus>(GITHUB_ROUTES.authConfig,body);
      if(closed || op!==mutationSeq || untracked(resolvedTargetKey)!==key || untracked(()=>p.request)!==req)return;
      batch(()=>{
        status.set(next);
        patInput.set('');
        patEditorOpen.set(false);
        loadError.set('');
        actionError.set('');
        nowMs.set(Date.now());
      });
      hapticNotify('success');
      pushToast('已清除 GitHub PAT','success');
    }catch(e){
      if(closed || op!==mutationSeq || isAbortError(e))return;
      if(untracked(resolvedTargetKey)!==key || untracked(()=>p.request)!==req)return;
      hapticNotify('error');
      actionError.set(formatGitHubError(e,'清除 GitHub PAT 失败'));
    }finally{
      if(!closed && op===mutationSeq){
        mutating.set('');
      }
    }
  }

  const description=()=>minimal()?undefined:dialogStyles.description;
  const offlineHintText=()=>{
    const name=machineName();
    if(!p.remote && name)return `与 ${name} 连接已断开，重连后可管理凭据`;
    return '当前离线，重连后可管理 GitHub 凭据';
  };

  const statusTone=computed<SemanticTone>(()=>{
    const st=status();
    if(!st)return 'muted';
    if(st.error)return 'danger';
    if(st.authenticated)return 'success';
    return 'muted';
  });

  const statusBadgeText=computed(()=>{
    const st=status();
    if(!st)return '';
    if(st.error)return '状态异常';
    if(st.authenticated)return '已认证';
    return '公开访问';
  });

  const userDisplayText=computed(()=>{
    const st=status();
    if(!st)return '';
    const login=st.user?.login?.trim();
    if(login){
      const name=st.user?.name?.trim();
      return name && name.toLowerCase()!==login.toLowerCase()?`${name} (@${login})`:`@${login}`;
    }
    return st.authenticated?'已认证':'未登录';
  });

  const rateLimitView=computed(()=>{
    const rl=status()?.rateLimit;
    if(!rl)return null;
    const limit=Math.max(0,Math.trunc(rl.limit));
    const remaining=Math.max(0,Math.trunc(rl.remaining));
    const percent=limit>0?Math.max(0,Math.min(100,Math.round((remaining/limit)*100))):0;
    const severity=quotaSeverity(percent);
    const resetText=rl.resetAt>0?formatResetCountdown(rl.resetAt,nowMs()):'';
    return {limit,remaining,percent,severity,resetText};
  });

  const canSave=()=>!isOffline() && !mutating() && !!patInput().trim();
  const canClear=()=>!isOffline() && !mutating() && !confirming() && !!status()?.hasPat;
  const showInitialSkeleton=createDelayedReveal(()=>!isOffline() && !status() && loading() && !loadError());
  const hasTopContent=()=>isOffline() || !!status() || showInitialSkeleton() || !!loadError();
  const linkHitSlop=()=>{
    if(!touch())return {top:6,bottom:6,left:4,right:4};
    const target=mobileTouchSize()??44;
    const y=Math.max(6,Math.ceil((target-20)/2));
    return {top:y,bottom:y,left:4,right:4};
  };

  function renderDangerBanner(testID:string,message:()=>string,onRetry?:()=>void){
    return <View testID={testID}
      class={minimal()
        ? `${layoutSpace.rowPad} flex-row items-center justify-between ${layoutSpace.inlineGap}`
        : `rounded-lg bg-destructive/10 ${layoutSpace.rowPad} flex-row items-center justify-between ${layoutSpace.inlineGap}`}
      style={minimal()
        ? mobileMinimalCardSurface({tone:'danger',radius:14})
        : {borderWidth:1,borderColor:color.tintDangerBorder}}>
      <View class={`flex-1 flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
        <View class="shrink-0"><StatusDot tone="danger"/></View>
        <Text accessibilityLiveRegion="polite"
          class={`flex-1 ${minimal()?typeClass.label:typeClass.caption} text-destructive`}
          style={{minWidth:0}}>
          {message()}
        </Text>
      </View>
      <If when={!!onRetry && !isOffline()}>
        <View class="shrink-0">
          <Action size={touch()?'md':'sm'} variant="ghost" centered touch={touch()} label="重试"
            busy={loading()} busyLabel="刷新中"
            disabled={isOffline() || !!mutating()}
            onPress={()=>onRetry?.()}/>
        </View>
      </If>
    </View>;
  }

  function closePatEditor(){
    if(untracked(mutating))return;
    batch(()=>{
      patEditorOpen.set(false);
      patInput.set('');
      actionError.set('');
    });
  }

  return <View testID="github-auth-card" class={layoutSpace.inlineGap}>
    <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap} px-1`}>
      <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0,flexShrink:1}}>
        <Text role="header" accessibilityLevel={3} class={titleClass}>GitHub 凭据</Text>
        <If when={!p.hideMachineBadge && !!machineName()}>
          <View class="px-2 py-1 rounded-md bg-muted/75 shrink-0" style={{maxWidth:160}}>
            <Text class={`${typeClass.micro} font-medium text-muted-foreground`}
              style={{numberOfLines:1,textOverflow:'ellipsis'}}>
              {machineName()}
            </Text>
          </View>
        </If>
      </View>
      <If when={!!status() || !!loadError()}>
        <Action variant="ghost" size={touch()?'md':'sm'} centered touch={touch()} leadingIcon="refresh"
          busy={loading() && !mutating()} busyLabel="刷新中"
          disabled={isOffline() || !!mutating()}
          label="刷新状态"
          hint="刷新认证状态与 API 限额"
          onPress={()=>void loadStatus(true)}/>
      </If>
    </View>

    <View class={minimal()?`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`:sectionClass}
      style={minimal()?mobileMinimalCardSurface():undefined}>
      <If when={isOffline()}>
        <View testID="github-auth-offline"
          class={minimal()
            ? `flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad}`
            : `flex-row items-center ${layoutSpace.inlineGap} rounded-lg bg-sidebar/55 border border-border/70 ${layoutSpace.rowPad}`}
          style={minimal()?mobileMinimalCardSurface({tone:'muted',radius:14,shadow:false}):undefined}>
          <View class="shrink-0"><StatusDot tone="muted"/></View>
          <Text accessibilityLiveRegion="polite" class={`flex-1 ${captionClass}`} style={{minWidth:0}}>{offlineHintText()}</Text>
        </View>
      </If>

      <If when={showInitialSkeleton()}>
        <View testID="github-auth-loading" accessibilityLabel="正在读取 GitHub 凭据状态" accessibilityLiveRegion="polite" class={layoutSpace.cardGap}>
          <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
            <SkeletonBlock width={104} height={18}/>
            <SkeletonBlock width={52} height={14}/>
          </View>
          <View class={`${layoutSpace.cardGap} pt-3 border-t border-border/60`}>
            <View class={`flex-row items-center justify-between ${layoutSpace.cardGap}`}>
              <SkeletonBlock width={72} height={14}/>
              <SkeletonBlock width={112} height={16}/>
            </View>
            <View class={`flex-row items-center justify-between ${layoutSpace.cardGap} pt-3 border-t border-border/60`}>
              <SkeletonBlock width={52} height={14}/>
              <SkeletonBlock width={84} height={16}/>
            </View>
            <View class={`${layoutSpace.inlineGap} pt-3 border-t border-border/60`}>
              <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
                <SkeletonBlock width={80} height={14}/>
                <SkeletonBlock width={74} height={14}/>
              </View>
              <SkeletonBlock height={4} radius={2}/>
            </View>
          </View>
        </View>
      </If>

      <If when={isOffline()?'':loadError()}>
        {err=>renderDangerBanner('github-auth-load-error',err,()=>void loadStatus(true))}
      </If>

      <If when={status()}>{st=><View class={layoutSpace.cardGap}>
        <View class={layoutSpace.tightGap}>
          <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
            <View class={`flex-row items-center ${layoutSpace.inlineGap} flex-1`} style={{minWidth:0}}>
              <View class="shrink-0"><StatusDot tone={statusTone()}/></View>
              <Text role="header" accessibilityLevel={4} class={headingClass}
                style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                {authSourceLabel(st().source)}
              </Text>
            </View>
            <If when={st().error} else={
              <Text class={`${typeClass.caption} font-medium text-muted-foreground shrink-0`}>
                {statusBadgeText()}
              </Text>
            }>
              <View class="px-2 py-1 rounded-full bg-destructive/10 shrink-0">
                <Text class={`${typeClass.caption} font-medium text-destructive`}>{statusBadgeText()}</Text>
              </View>
            </If>
          </View>
          <If when={!st().error && st().source==='anonymous'}>
            <Text class={captionClass} style={description()}>
              仅支持公开仓库且限额较低，建议配置只读 PAT 或登录 gh CLI。
            </Text>
          </If>
        </View>

        <If when={st().error}>
          {err=>renderDangerBanner('github-auth-status-error',err)}
        </If>

        <View class={`${layoutSpace.cardGap} pt-3 border-t border-border/60`}>
          <View class={`flex-row items-center justify-between ${layoutSpace.cardGap}`}>
            <Text class={captionClass} style={{...description(),flexShrink:0}}>GitHub 账号</Text>
            <If when={st().user?.login && isHttpUrl(st().user?.htmlUrl)} else={
              <Text class={`${typeClass.label} ${st().user?.login || st().authenticated?'text-foreground':'text-muted-foreground'}`}
                style={{minWidth:0,flexShrink:1,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
                {userDisplayText()}
              </Text>
            }>
              <Link href={st().user!.htmlUrl!} openWith="app"
                accessibilityLabel={'在浏览器中打开 '+userDisplayText()}
                hitSlop={linkHitSlop()}
                class={`group rounded-md px-1 -mx-1 hover:bg-hit/75 active:bg-hit ${focusRingClass}`}
                activeStyle={pressScale()}
                style={{minWidth:0,flexShrink:1,...pressTransition()}}
                onOpen={e=>{void openExternalProfile(e.href);}}>
                <Text class={`${typeClass.label} text-link group-hover:text-link-hover`}
                  style={{minWidth:0,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
                  {userDisplayText()}
                </Text>
              </Link>
            </If>
          </View>

          <View class={`flex-row items-center justify-between ${layoutSpace.cardGap} pt-3 border-t border-border/60`}>
            <Text class={captionClass} style={{...description(),flexShrink:0}}>gh CLI</Text>
            <Text class={`${typeClass.label} ${st().ghLoggedIn?'text-foreground':'text-muted-foreground'}`}
              style={{minWidth:0,flexShrink:1,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
              {ghCliStatusText(st())}
            </Text>
          </View>

          <View class={`${layoutSpace.inlineGap} pt-3 border-t border-border/60`}>
            <If when={rateLimitView()} else={
              <View class={`flex-row items-center justify-between ${layoutSpace.cardGap}`}>
                <Text class={captionClass} style={{...description(),flexShrink:0}}>API 剩余限额</Text>
                <Text class={`${typeClass.label} text-muted-foreground`} style={{textAlign:'right'}}>暂无数据</Text>
              </View>
            }>{rl=><>
              <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
                <Text class={captionClass} style={{...description(),flexShrink:0}}>API 剩余限额</Text>
                <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0,flexShrink:1}}>
                  <If when={rl().resetText}>
                    {text=><Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {text()}
                    </Text>}
                  </If>
                  <Text
                    class={`${typeClass.caption} font-semibold ${rl().severity==='danger'?'text-destructive':rl().severity==='warning'?'text-warning':'text-foreground'}`}
                    style={{...tabular,flexShrink:0}}>
                    {`${rl().remaining} / ${rl().limit}`}
                  </Text>
                </View>
              </View>
              <If when={rl().limit>0}>
                <AppProgress class="w-full" value={rl().percent} tone={rl().severity}
                  accessibilityLabel={`GitHub API 剩余限额 ${rl().remaining} / ${rl().limit}`}/>
              </If>
            </>}</If>
          </View>
        </View>
      </View>}</If>

      <View class={hasTopContent()?`${layoutSpace.inlineGap} pt-3 border-t border-border/60`:layoutSpace.inlineGap}>
        <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
          <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{minWidth:0,flexShrink:1}}>
            <Text class={`${typeClass.label} font-medium text-foreground`}>Personal Access Token</Text>
            <If when={status()?.hasPat} else={
              <If when={!!status()}>
                <Text class={`${typeClass.micro} text-muted-foreground`}>未配置</Text>
              </If>
            }>
              <View class="px-2 py-1 rounded-md bg-muted/75 shrink-0">
                <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>已保存</Text>
              </View>
            </If>
          </View>

          <If when={!patEditorOpen()}>
            <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{flexShrink:0}}>
              <If when={status()?.hasPat}>
                <Action
                  variant="danger-text"
                  size={touch()?'md':'sm'}
                  compact={!minimal()}
                  centered
                  touch={touch()}
                  disabled={!canClear()}
                  busy={mutating()==='clear'}
                  busyLabel="清除中"
                  label="清除 PAT"
                  hint="清除已保存的 PAT"
                  onPress={()=>void handleClearPat()}/>
              </If>
              <Action
                variant={status() && !status()!.authenticated?'tonal':'secondary'}
                size={touch()?'md':'sm'}
                compact={!minimal()}
                centered
                touch={touch()}
                disabled={isOffline() || !!mutating()}
                label={status()?.hasPat?'更换 PAT':'配置 PAT'}
                onPress={()=>{
                  actionError.set('');
                  patEditorOpen.set(true);
                }}/>
            </View>
          </If>
        </View>

        <If when={!patEditorOpen() && !!actionError()}>
          {renderDangerBanner('github-auth-action-error',()=>actionError())}
        </If>

        <Collapsible open={patEditorOpen()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
          <View class={`${layoutSpace.inlineGap} pt-1`}>
            <Text class={captionClass} style={description()}>
              仅用于 github.com 只读查询，保存在本地且不回显；未配置时回退至 gh CLI。
            </Text>

            <AppInput
              testID="github-pat-input"
              masked
              keyboardType="ascii-capable"
              autoCapitalize="none"
              autoCorrect={false}
              spellCheck={false}
              disabled={isOffline() || !!mutating()}
              accessibilityLabel="GitHub Personal Access Token"
              placeholder={status()?.hasPat?'输入新 PAT 以替换':'粘贴只读 PAT（ghp_ / github_pat_）'}
              value={patInput()}
              onChange={e=>{
                patInput.set(e.value);
                if(untracked(actionError))actionError.set('');
              }}
              submitBehavior="submit"
              onSubmit={()=>void handleSavePat()}
              style={{
                fontFamily:codeFont.fontFamily,
                ...(minimal()?{minHeight:mobileTouchSize()??44}:{})
              }}/>

            <If when={actionError()}>
              {err=>renderDangerBanner('github-auth-action-error',err)}
            </If>

            <View style={dialogStyles.actions}>
              <Action
                variant="ghost"
                size={minimal()?'md':'sm'}
                compact={!!p.compact && !minimal()}
                centered
                touch={touch()}
                disabled={!!mutating()}
                label="取消"
                onPress={closePatEditor}/>
              <Action
                variant="primary"
                size={minimal()?'md':'sm'}
                compact={!!p.compact && !minimal()}
                centered
                touch={touch()}
                disabled={!canSave()}
                busy={mutating()==='save'}
                busyLabel="校验中"
                label="保存并校验"
                hint="保存 PAT 并校验"
                onPress={()=>void handleSavePat()}/>
            </View>
          </View>
        }/>
      </View>
    </View>
  </View>;
}
