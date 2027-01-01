import {batch,cleanup,computed,effect,linkedSignal,openUrl,platform,reduceMotion,signal,Text,untracked,View} from 'nsh';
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
  isMobilePlatform,layoutSpace,mobileControlMetrics,mobileMinimalCardSurface,mobileTouchSize,pressTransition,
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
  onSavingChange?:(saving:boolean)=>void;
};

const sectionClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`;

function authSourceLabel(source:GitHubAuthSource):string{
  switch(source){
    case 'pat':return '个人访问令牌 (PAT)';
    case 'gh_cli':return 'gh CLI';
    default:return '匿名公开访问';
  }
}

function ghCliStatusText(st:GitHubAuthStatus):string{
  if(!st.ghAvailable)return '未检测到';
  if(st.ghLoggedIn)return st.source==='pat'?'已登录（当前优先 PAT）':'已登录';
  return '已安装，未登录';
}

function safeMessage(message:string,pat?:string):string{
  const text=pat?message.replaceAll(pat,'[已隐藏]'):message;
  return text.replace(/(?:github_pat_|gh[pousr]_)[a-z0-9_]+/gi,'[已隐藏]');
}

function formatGitHubError(err:unknown,fallback:string,pat?:string):string{
  const code=errorCode(err);
  if(code==='ERR_OFFLINE_UNCACHED' || code==='ERR_SESSION_CLOSED'){
    return '目标机器已离线，重连后可管理 GitHub 凭据';
  }
  return safeMessage(formatAccessError(err,fallback),pat);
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
  const targetScopeText=()=>machineName() || (p.remote || resolvedTargetKey()!=='local'?'该 PC':'本机');

  // 换机时重置凭据和展示内容，断线时仅使进行中的请求和确认失效。
  const target=computed(()=>({key:resolvedTargetKey(),request:p.request}));
  const connection=computed(()=>({target:target(),offline:isOffline()}));
  const status=linkedSignal<GitHubAuthStatus|null>(()=>{void target();return null;});
  const loadError=linkedSignal(()=>{void target();return '';});
  const actionError=linkedSignal(()=>{void target();return '';});
  const patInput=linkedSignal(()=>{void target();return '';});
  const patEditorOpen=linkedSignal(()=>{void target();return false;});
  const detailsOpen=linkedSignal(()=>{void target();return false;});
  const loading=linkedSignal(()=>{void connection();return false;});
  const mutating=linkedSignal<''|'save'|'clear'>(()=>{void connection();return '';});
  const confirming=linkedSignal(()=>{void connection();return false;});
  const nowMs=signal(Date.now());
  const controlsDisabled=()=>isOffline() || !!mutating() || confirming();
  const canSave=()=>!controlsDisabled() && patEditorOpen() && !!patInput().trim();
  const canClear=()=>!controlsDisabled() && !loading() && patEditorOpen() && !!status()?.hasPat;

  let closed=false;
  let fetchAbort:AbortController|null=null;
  let lastRefreshSeq=untracked(()=>p.refreshSeq?.()??0);

  effect(()=>{
    const saving=!!mutating();
    untracked(()=>p.onSavingChange?.(saving));
  });
  cleanup(()=>{
    p.onSavingChange?.(false);
    closed=true;
    fetchAbort?.abort();
    patInput.set('');
  });

  function isCurrent(scope:ReturnType<typeof connection>){
    return !closed && !scope.offline && scope===untracked(connection);
  }

  async function loadStatus(forceRefresh:boolean){
    if(closed || untracked(controlsDisabled))return;
    const scope=untracked(connection);
    fetchAbort?.abort();
    const controller=new AbortController();
    fetchAbort=controller;
    loading.set(true);
    try{
      const body:GitHubAuthStatusRequest=forceRefresh?{forceRefresh:true}:{};
      const next=await scope.target.request<GitHubAuthStatus>(GITHUB_ROUTES.authStatus,body,{signal:controller.signal});
      if(!isCurrent(scope) || fetchAbort!==controller)return;
      batch(()=>{
        status.set(next);
        loadError.set('');
        nowMs.set(Date.now());
      });
    }catch(e){
      if(!isCurrent(scope) || fetchAbort!==controller || isAbortError(e))return;
      loadError.set(formatGitHubError(e,'请重试'));
    }finally{
      if(fetchAbort===controller){
        fetchAbort=null;
        if(isCurrent(scope))loading.set(false);
      }
    }
  }

  effect(()=>{
    const scope=connection();
    const refSeq=p.refreshSeq?.()??0;
    const refreshChanged=refSeq!==lastRefreshSeq;
    lastRefreshSeq=refSeq;
    if(scope.offline)return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(!cancelled && isCurrent(scope))void loadStatus(refreshChanged);
    });
    return ()=>{
      cancelled=true;
      fetchAbort?.abort();
      fetchAbort=null;
    };
  });

  effect(()=>{
    const resetAt=status()?.rateLimit?.resetAt??0;
    if(!resetAt || resetAt<=0)return;
    const timer=setInterval(()=>{
      if(!closed)nowMs.set(Date.now());
    },60_000);
    return ()=>clearInterval(timer);
  });

  async function updatePat(pat:string|null){
    const scope=untracked(connection);
    const saving=pat!==null;
    fetchAbort?.abort();
    fetchAbort=null;
    batch(()=>{
      loading.set(false);
      mutating.set(saving?'save':'clear');
      actionError.set('');
    });
    try{
      const body:GitHubAuthConfigRequest={pat};
      const next=await scope.target.request<GitHubAuthStatus>(GITHUB_ROUTES.authConfig,body);
      if(!isCurrent(scope))return;
      if(saving && next.error){
        actionError.set(safeMessage(next.error,pat));
        hapticNotify('warning');
        return;
      }
      batch(()=>{
        status.set(next);
        patInput.set('');
        patEditorOpen.set(false);
        loadError.set('');
        nowMs.set(Date.now());
      });
      hapticNotify('success');
      const login=next.user?.login?.trim();
      pushToast(saving
        ? '已保存并校验 GitHub PAT'+(login?` (@${login})`:'')
        : '已清除 GitHub PAT','success');
    }catch(e){
      if(!isCurrent(scope) || isAbortError(e))return;
      hapticNotify('error');
      const fallback=saving?'保存并校验 GitHub PAT 失败':'清除 GitHub PAT 失败';
      actionError.set(formatGitHubError(e,fallback,pat??undefined));
    }finally{
      if(isCurrent(scope))mutating.set('');
    }
  }

  async function handleSavePat(){
    if(closed || !untracked(canSave))return;
    await updatePat(untracked(patInput).trim());
  }

  async function handleClearPat(){
    if(closed || !untracked(canClear))return;
    const scope=untracked(connection);
    const fallbackText=untracked(status)?.ghLoggedIn?'改用该机器的 gh CLI 凭据。':'改用匿名访问，仅可查询公开仓库。';
    confirming.set(true);
    let answer:Awaited<ReturnType<typeof confirmAlert>>|undefined;
    try{
      answer=await confirmAlert({
        title:'清除 GitHub PAT？',
        description:`将移除 ${targetScopeText()} 上保存的 PAT，${fallbackText}`,
        closeOnEscape:true,
        closeOnBackdropPress:true,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:'clear',label:'清除 PAT',role:'destructive'}
        ]
      });
    }catch(e){
      if(isCurrent(scope))actionError.set(formatGitHubError(e,'清除 GitHub PAT 失败'));
      return;
    }finally{
      if(isCurrent(scope))confirming.set(false);
    }
    if(answer?.action!=='clear' || !isCurrent(scope) || !untracked(canClear))return;
    await updatePat(null);
  }

  const stale=()=>isOffline() || !!loadError();
  const statusTone=computed<SemanticTone>(()=>{
    const st=status();
    if(!st || stale())return 'muted';
    if(st.error)return 'danger';
    if(st.authenticated)return 'success';
    return 'muted';
  });

  const statusBadgeText=computed(()=>{
    const st=status();
    if(!st)return '';
    const label=st.error?'认证异常':st.authenticated?'已认证':'匿名访问';
    return stale()?`上次状态：${label}`:label;
  });

  const userDisplayText=computed(()=>{
    const st=status();
    if(!st)return '';
    const login=st.user?.login?.trim();
    if(login){
      const name=st.user?.name?.trim();
      return name && name.toLowerCase()!==login.toLowerCase()?`${name} (@${login})`:`@${login}`;
    }
    return '';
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

  const showInitialSkeleton=createDelayedReveal(()=>!isOffline() && !status() && loading() && !loadError());

  function renderDangerBanner(testID:string,message:()=>string){
    return <View testID={testID}
      class={`flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} ${minimal()?'':'rounded-lg bg-destructive/10'}`}
      style={minimal()
        ? mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16})
        : {borderWidth:1,borderColor:color.tintDangerBorder}}>
      <View class="shrink-0"><StatusDot tone="danger"/></View>
      <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>
        {message()}
      </Text>
    </View>;
  }

  function closePatEditor(){
    if(untracked(mutating) || untracked(confirming))return;
    batch(()=>{
      patEditorOpen.set(false);
      patInput.set('');
      actionError.set('');
    });
  }

  return <View testID="github-auth-card" class={minimal()?layoutSpace.tightGap:layoutSpace.inlineGap}>
    <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap} px-1`}>
      <Text role="header" accessibilityLevel={3} class={headingClass}>GitHub 凭据</Text>
      <Action variant="ghost" size="sm" centered touch={touch()} leadingIcon="refresh"
        busy={loading() && (!!status() || !!loadError())} busyLabel="刷新中"
        disabled={controlsDisabled() || loading()}
        label={loadError()?'重试刷新':'刷新状态'}
        hint="刷新认证状态与 API 限额"
        onPress={()=>void loadStatus(true)}/>
    </View>

    <View class={minimal()?`${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`:sectionClass}
      style={minimal()?mobileMinimalCardSurface():undefined}>
      <View class={minimal()?'flex-row flex-wrap items-center justify-between gap-1':layoutSpace.tightGap}>
        <View class="flex-row" style={{minWidth:0}}>
          <Text class={`${minimal()?typeClass.caption:typeClass.label} text-muted-foreground ${p.hideMachineBadge?'':'px-2 py-1 rounded-md bg-muted/75'}`}
            style={{minWidth:0,flexShrink:1}}>
            {minimal()?targetScopeText():`目标机器：${targetScopeText()}`}
          </Text>
        </View>
        <If when={showInitialSkeleton()}>
          <View testID="github-auth-loading" accessibilityLabel="正在读取 GitHub 凭据状态"
            accessibilityLiveRegion="polite" class={`flex-row items-center ${layoutSpace.inlineGap}`}>
            <SkeletonBlock width={60} height={18}/>
            <SkeletonBlock width={104} height={18}/>
          </View>
        </If>
        <If when={status()}>
          <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`}>
            <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0,flexShrink:1}}>
              <View class="shrink-0"><StatusDot tone={statusTone()}/></View>
              <Text class={`${typeClass.label} text-foreground`} style={{flexShrink:1}}>{statusBadgeText()}</Text>
            </View>
            <If when={userDisplayText()}>
              <If when={isHttpUrl(status()?.user?.htmlUrl)} else={
                <Text class={`${typeClass.label} text-foreground`} style={{minWidth:0,flexShrink:1}}>{userDisplayText()}</Text>
              }>
                <Link href={status()?.user?.htmlUrl} openWith="app"
                  accessibilityLabel={'在浏览器中打开 '+userDisplayText()}
                  hitSlop={touch()?undefined:{top:6,bottom:6,left:4,right:4}}
                  class={`group rounded-md px-1 -mx-1 hover:bg-hit/75 active:bg-hit ${focusRingClass}`}
                  style={{minWidth:0,flexShrink:1,...pressTransition()}}
                  onOpen={e=>{void openExternalProfile(e.href);}}>
                  <Text class={`${typeClass.label} text-link group-hover:text-link-hover`} style={{minWidth:0}}>
                    {userDisplayText()}
                  </Text>
                </Link>
              </If>
            </If>
          </View>
        </If>
      </View>

      <If when={isOffline()}>
        <View testID="github-auth-offline"
          class={`flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} ${minimal()?'':'rounded-lg bg-sidebar/55 border border-border/70'}`}
          style={minimal()?mobileMinimalCardSurface({level:'inset'}):undefined}>
          <View class="shrink-0"><StatusDot tone="warning"/></View>
          <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-warning`} style={{minWidth:0}}>
            目标机器已离线，重连后可刷新状态和管理凭据。
          </Text>
        </View>
      </If>
      <If when={isOffline()?'':loadError()}>
        {err=>renderDangerBanner('github-auth-load-error',()=>`${status()?'刷新失败':'读取状态失败'}：${err()}`)}
      </If>
      <If when={status()?.error}>
        {err=>renderDangerBanner('github-auth-status-error',()=>safeMessage(err()))}
      </If>
      <If when={status()?.source==='anonymous'}>
        <Text class={minimal()?captionClass:`${typeClass.label} text-warning`}>仅可访问公开仓库，API 限额较低。可配置只读 PAT 或登录 gh CLI。</Text>
      </If>
      <If when={rateLimitView()}>{rl=>
        <If when={rl().limit>0 && rl().severity!=='success'}>
          <Text class={`${typeClass.label} ${rl().severity==='danger'?'text-destructive':'text-warning'}`} style={tabular}>
            {rl().remaining?`API 限额仅剩 ${rl().remaining} 次`:'API 限额已用尽'}
            {rl().resetText?`，${rl().resetText}`:''}
          </Text>
        </If>
      }</If>

      <View>
        <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}
          style={touch()?{marginLeft:-mobileControlMetrics.sm.padX}:undefined}>
          <Action variant="ghost" size="sm" touch={touch()} centered
            disabled={!status()} expanded={detailsOpen()} label="认证与限额"
            trailingIcon={detailsOpen()?'chevronUp':'chevronDown'}
            onPress={()=>detailsOpen.set(!detailsOpen())}/>
          <Action variant={status()?.authenticated===false?'tonal':'secondary'}
            size="sm" touch={touch()} centered
            disabled={controlsDisabled()} expanded={patEditorOpen()}
            label={status()?.hasPat?'管理 PAT':'配置 PAT'}
            trailingIcon={patEditorOpen()?'chevronUp':'chevronDown'}
            onPress={()=>{
              if(patEditorOpen())closePatEditor();
              else if(!controlsDisabled())patEditorOpen.set(true);
            }}/>
        </View>

        <Collapsible open={detailsOpen()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
          <View class={`mt-3 ${layoutSpace.inlineGap} ${minimal()?'border-t border-border/60 pt-3':layoutSpace.rowPad+' rounded-lg bg-sidebar/55 border border-border/70'}`}>
            <If when={status()}>{st=><>
              <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
                <Text class={captionClass}>认证来源</Text>
                <Text class={`${typeClass.label} text-foreground`}>{authSourceLabel(st().source)}</Text>
              </View>
              <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
                <Text class={captionClass}>gh CLI</Text>
                <Text class={`${typeClass.label} text-foreground`}>{ghCliStatusText(st())}</Text>
              </View>
              <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
                <Text class={captionClass}>API 剩余限额</Text>
                <If when={rateLimitView()} else={<Text class={captionClass}>暂无数据</Text>}>
                  {rl=><Text class={`${typeClass.label} text-foreground`} style={tabular}>
                    {`${rl().remaining} / ${rl().limit}`}
                  </Text>}
                </If>
              </View>
              <If when={rateLimitView()}>{rl=><>
                <If when={rl().limit>0}>
                  <AppProgress class="w-full" value={rl().percent} tone={rl().severity}
                    accessibilityLabel={`GitHub API 剩余限额 ${rl().remaining} / ${rl().limit}`}/>
                </If>
                <If when={rl().resetText && rl().severity==='success'}>
                  <Text class={captionClass} style={tabular}>{rl().resetText}</Text>
                </If>
              </>}</If>
            </>}</If>
          </View>
        }/>

        <Collapsible open={patEditorOpen()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
          <View class={`${layoutSpace.inlineGap} mt-3 pt-3 border-t border-border/60`}>
            <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
              <Text class={`${typeClass.label} text-foreground`}>
                {status()?.hasPat?'更换个人访问令牌 (PAT)':'个人访问令牌 (PAT)'}
              </Text>
              <If when={status()?.hasPat}>
                <Action variant="danger-text" size={touch()?'md':'sm'} touch={touch()} centered
                  disabled={!canClear()} busy={mutating()==='clear'} busyLabel="清除中"
                  label="清除 PAT" hint="清除已保存的 PAT"
                  onPress={()=>void handleClearPat()}/>
              </If>
            </View>
            <Text class={captionClass}>
              {`仅用于 github.com 只读查询。保存在 ${targetScopeText()} 上，优先于 gh CLI，不回显。`}
            </Text>
            <AppInput
              testID="github-pat-input"
              masked
              keyboardType="ascii-capable"
              autoCapitalize="none"
              autoCorrect={false}
              spellCheck={false}
              disabled={controlsDisabled()}
              accessibilityLabel="GitHub Personal Access Token"
              placeholder={status()?.hasPat?'输入新 PAT 以替换':'粘贴只读 PAT'}
              value={patInput()}
              onChange={e=>{
                if(!patEditorOpen() || controlsDisabled())return;
                patInput.set(e.value);
                if(untracked(actionError))actionError.set('');
              }}
              submitBehavior="submit"
              onSubmit={()=>void handleSavePat()}
              style={{
                fontFamily:codeFont.fontFamily,
                ...(minimal()?{minHeight:mobileTouchSize()??44}:{})
              }}/>
            <Text class={captionClass}>令牌前缀为 ghp_ 或 github_pat_。</Text>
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
                disabled={!!mutating() || confirming()}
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
