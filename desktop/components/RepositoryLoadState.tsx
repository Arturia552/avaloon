import {
  Animated,Clipboard,cleanup,computed,createAnimatedValue,effect,linkedSignal,reduceMotion,safeArea,signal,Text,untracked,View,
  type CompositeAnimation,type ViewStyle
} from 'nsh';
import {formatAccessError} from '../../shared/request';
import {
  Action,AppProgress,AppScroll,Glyph,IconButton,StatusDot,
  codeFont,color,hapticNotify,layoutSpace,mobileMinimalCardSurface,motion,pushToast,softShadow,space,spring,typeClass,typeScale,
  type IconTone,type SemanticTone,type SymbolName
} from '../../shared/ui';
import {repoBasename,type RepoStore} from '../store/repoStore';

export const REPO_LOAD_REVEAL_DELAY_MS=150;

export type RepositoryLoadPhase='remote_connecting'|'loading'|'remote_offline'|'error';

export type RepositoryLoadPhaseInput={
  mobile:boolean;
  isRemotePeer:boolean;
  loading:boolean;
  disconnected:boolean;
  remoteStatus?:string;
};

export function resolveRepositoryLoadPhase(input:RepositoryLoadPhaseInput):RepositoryLoadPhase{
  const isRemote=input.mobile || input.isRemotePeer;
  const status=(input.remoteStatus??'').trim();
  if(isRemote && status.startsWith('正在'))return 'remote_connecting';
  if(input.loading)return 'loading';
  if(isRemote && (input.disconnected || status==='离线只读'))return 'remote_offline';
  return 'error';
}

export type RepositoryLoadStateProps={
  repo:RepoStore;
  compact:()=>boolean;
  showRail:()=>boolean;
  headerHeight:()=>number;
  onToggleRail:()=>void;
  remoteStatus?:()=>{name:string;status:string;tone:SemanticTone};
  onRemoteSettings?:()=>void;
};

function parseErrorSummary(raw:string){
  const trimmed=raw.trim();
  if(!trimmed)return {first:'',hasDetail:false,raw:''};
  const lines=trimmed.split(/\r?\n/).map(s=>s.trim()).filter(Boolean);
  return {first:lines[0]||trimmed,hasDetail:lines.length>1 || trimmed.length>140,raw:trimmed};
}

export function RepositoryLoadState(p:RepositoryLoadStateProps){
  const r=p.repo;
  const root=()=>r.activeRepo();
  const isRemote=()=>r.mobile || r.isRemotePeer;
  const isLocalDesktop=()=>!r.mobile && !r.isRemotePeer;
  const remoteInfo=()=>p.remoteStatus?.();
  const loading=()=>r.repoLoading(root());
  const openError=()=>r.repoError(root());
  const phase=computed<RepositoryLoadPhase>(()=>resolveRepositoryLoadPhase({
    mobile:r.mobile,
    isRemotePeer:r.isRemotePeer,
    loading:loading(),
    disconnected:r.disconnected(),
    remoteStatus:remoteInfo()?.status
  }));
  const peerName=computed(()=>{
    if(r.mobile)return remoteInfo()?.name?.trim() || '';
    if(r.isRemotePeer)return r.resolvePeerName(r.peerId).trim();
    return '';
  });
  const baseName=computed(()=>repoBasename(root()));
  const showBaseName=computed(()=>{
    const full=root().trim();
    const base=baseName().trim();
    return !!base && base!==full;
  });
  const errSummary=computed(()=>parseErrorSummary(openError()));
  const errorExpanded=linkedSignal(()=>{
    void root();
    void openError();
    return false;
  });

  // Delay revealing pure loading cards to prevent flashing on fast local switches.
  const revealedRoot=signal('');
  let revealTimer:ReturnType<typeof setTimeout>|undefined;
  let copyTimer:ReturnType<typeof setTimeout>|undefined;
  let cardAnim:CompositeAnimation|undefined;
  let disposed=false;

  function clearRevealTimer(){
    if(revealTimer!==undefined){
      clearTimeout(revealTimer);
      revealTimer=undefined;
    }
  }
  function clearCopyTimer(){
    if(copyTimer!==undefined){
      clearTimeout(copyTimer);
      copyTimer=undefined;
    }
  }
  cleanup(()=>{
    disposed=true;
    clearRevealTimer();
    clearCopyTimer();
    cardAnim?.stop();
    cardAnim=undefined;
  });

  effect(()=>{
    const curPhase=phase();
    const curRoot=root();
    clearRevealTimer();
    if(!curRoot)return;
    if(curPhase!=='loading'){
      untracked(()=>{
        if(revealedRoot()!==curRoot)revealedRoot.set(curRoot);
      });
      return;
    }
    if(untracked(revealedRoot)===curRoot)return;
    revealTimer=setTimeout(()=>{
      revealTimer=undefined;
      if(!disposed && untracked(phase)==='loading' && untracked(root)===curRoot){
        revealedRoot.set(curRoot);
      }
    },REPO_LOAD_REVEAL_DELAY_MS);
    return clearRevealTimer;
  });

  const cardVisible=computed(()=>phase()!=='loading' || revealedRoot()===root());
  const cardOpacity=createAnimatedValue(untracked(cardVisible)?1:0);
  const cardShift=createAnimatedValue(untracked(cardVisible)?0:8);
  let wasVisible=untracked(cardVisible);

  effect(()=>{
    const shown=cardVisible();
    const entered=shown && !wasVisible;
    wasVisible=shown;
    const reduced=reduceMotion();
    let active=true;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      cardAnim?.stop();
      cardAnim=undefined;
      if(!shown){
        if(!reduced){
          cardOpacity.set(0);
          cardShift.set(8);
        }
        return;
      }
      if(!entered || reduced){
        cardOpacity.set(1);
        cardShift.set(0);
        return;
      }
      cardOpacity.set(0);
      cardShift.set(8);
      cardAnim=Animated.parallel([
        Animated.timing(cardOpacity,{toValue:1,duration:motion.fast,easing:'easeOut'}),
        Animated.spring(cardShift,{toValue:0,...spring.fluid})
      ]);
      void cardAnim.start();
    });
    return ()=>{
      active=false;
      cardAnim?.stop();
    };
  });

  const copied=signal(false);
  const copying=signal(false);
  effect(()=>{
    void root();
    clearCopyTimer();
    untracked(()=>{copied.set(false);});
  });

  async function copyPath(){
    const current=untracked(root).trim();
    if(!current || untracked(copying))return;
    copying.set(true);
    try{
      await Clipboard.writeText(current);
    }catch(e){
      if(!disposed)pushToast('复制路径失败：'+formatAccessError(e),'danger');
      return;
    }finally{
      if(!disposed)copying.set(false);
    }
    if(disposed || untracked(root).trim()!==current)return;
    copied.set(true);
    hapticNotify('success');
    clearCopyTimer();
    copyTimer=setTimeout(()=>{
      copyTimer=undefined;
      if(!disposed)copied.set(false);
    },1600);
  }

  function retryOpen(){
    void r.selectRequirement(root(),r.requirement());
  }

  const iconName=():SymbolName=>phase()==='remote_connecting' || phase()==='remote_offline'?'remote':'folder';
  const iconTone=():IconTone=>{
    switch(phase()){
      case 'loading':
      case 'remote_connecting':
        return 'action-soft';
      case 'remote_offline':
        return 'muted';
      case 'error':
        return 'danger';
    }
  };
  const iconBoxStyle=():ViewStyle=>{
    const base:ViewStyle={width:36,height:36,borderRadius:r.mobile?12:10,flexShrink:0};
    switch(phase()){
      case 'loading':
      case 'remote_connecting':
        return {...base,backgroundColor:color.actionSoft};
      case 'remote_offline':
        return {...base,backgroundColor:color.surfaceSubtle,borderWidth:1,borderColor:color.line};
      case 'error':
        return {...base,backgroundColor:color.tintDanger,borderWidth:1,borderColor:color.tintDangerBorder};
    }
  };
  const dotTone=():SemanticTone=>{
    switch(phase()){
      case 'loading':
      case 'remote_connecting':
        return 'primary';
      case 'remote_offline':
        return 'muted';
      case 'error':
        return 'danger';
    }
  };
  const dotActivity=()=>phase()==='loading' || phase()==='remote_connecting'?'running':'static';
  const titleText=()=>{
    switch(phase()){
      case 'loading':
        return '正在读取仓库';
      case 'remote_connecting':
        return remoteInfo()?.status==='正在重连'?'正在重连远程 PC':'正在连接远程 PC';
      case 'remote_offline':
        return '远程 PC 已离线';
      case 'error':
        return '无法打开仓库';
    }
  };
  const descriptionText=()=>{
    const name=peerName();
    switch(phase()){
      case 'loading':
        return isRemote() && name
          ? `正在从 ${name} 同步 Git 状态与会话记录。`
          : '正在读取 Git 状态与会话记录。';
      case 'remote_connecting':
        return name
          ? `正在与 ${name} 建立加密连接，连接完成后会自动读取此仓库。`
          : '正在与远程 PC 建立加密连接，连接完成后会自动读取此仓库。';
      case 'remote_offline':
        return name
          ? `当前与 ${name} 处于离线状态，该仓库暂无本地离线缓存。恢复连接后会自动同步，也可以先切换到其他已缓存仓库。`
          : '当前与远程 PC 处于离线状态，该仓库暂无本地离线缓存。恢复连接后会自动同步，也可以先切换到其他已缓存仓库。';
      case 'error':
        return '请确认目录存在且是有效的 Git 仓库，或稍后重试。';
    }
  };

  const cardSurfaceStyle=():ViewStyle=>r.mobile
    ? mobileMinimalCardSurface()
    : {boxShadow:softShadow()};
  const cardSurfaceClass=()=>r.mobile
    ? `${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`
    : 'p-5 gap-4 rounded-[10px] bg-card border border-border';
  const actionContainerClass=()=>p.compact()
    ? 'w-full items-stretch gap-2 pt-1'
    : 'flex-row flex-wrap items-center gap-2 pt-1';
  const removing=()=>r.actionBusy('remove-repo',root(),'');

  return <AppScroll testID="repo-load-state" class="flex-1" style={{minHeight:0,marginTop:p.headerHeight()}}
    contentStyle={{
      flexGrow:1,justifyContent:'center',alignItems:'center',
      paddingHorizontal:p.compact()?space.lg:space.gutter,
      paddingTop:space.xl,
      paddingBottom:space.xxl+(r.mobile?safeArea().bottom:0)
    }}>
    <If when={cardVisible()}>
      <View
        style={{
          width:'100%',
          maxWidth:r.mobile?420:460,
          flexShrink:0,
          ...(reduceMotion()?{}:{opacity:cardOpacity,transform:[{translateY:cardShift}]})
        }}>
        <View testID={`repo-load-card-${phase()}`} class={cardSurfaceClass()} style={cardSurfaceStyle()}>
          <View class="flex-row items-center gap-3" style={{minWidth:0}}>
            <View accessible={false} class="items-center justify-center" style={iconBoxStyle()}>
              <Glyph name={iconName()} size={18} tone={iconTone()} animate={false}/>
            </View>
            <View class="flex-1 gap-1" style={{minWidth:0}}>
              <View class="flex-row items-center flex-wrap gap-2" style={{minWidth:0}}>
                <View style={{flexShrink:0}}>
                  <StatusDot tone={dotTone()} activity={dotActivity()}/>
                </View>
                <Text role="header" accessibilityLevel={2} class={`${typeClass.title} text-foreground`}
                  style={{minWidth:0,flexShrink:1}}>
                  {titleText()}
                </Text>
                <If when={isRemote() && !!peerName()}>
                  <View testID="repo-load-peer-badge" class="px-2 rounded-full bg-muted/80 border border-border/60"
                    style={{maxWidth:160,flexShrink:1}}>
                    <Text class={`${typeClass.micro} font-medium text-muted-foreground`}
                      style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                      {peerName()}
                    </Text>
                  </View>
                </If>
              </View>
            </View>
          </View>

          <View testID="repo-load-path"
            class={r.mobile
              ? 'flex-row items-center gap-2 px-3 py-2 rounded-[12px] bg-sidebar/65 border border-border/60'
              : 'flex-row items-center gap-2 px-3 py-2 rounded-lg bg-sidebar/55 border border-border/70'}
            style={{minWidth:0}}>
            <View class="flex-1 gap-1" style={{minWidth:0}}>
              <If when={showBaseName()}>
                <Text class={`${typeClass.label} text-foreground`}
                  style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {baseName()}
                </Text>
              </If>
              <Text class="text-muted-foreground" style={{...codeFont,...typeScale.caption,userSelect:'text',minWidth:0}}>
                {root()}
              </Text>
            </View>
            <View style={{flexShrink:0}}>
              <IconButton size="sm" compact touch={r.mobile}
                icon={copied()?'check':'copy'}
                tone={copied()?'success':'muted'}
                label={copied()?'已复制仓库路径':'复制仓库路径'}
                hint={copied()?'已复制路径':'复制路径到剪贴板'}
                onPress={()=>void copyPath()}/>
            </View>
          </View>

          <If when={phase()==='loading' || phase()==='remote_connecting'}>
            <View class="gap-3">
              <Text accessibilityLiveRegion="polite" class={`${typeClass.body} text-muted-foreground`}>
                {descriptionText()}
              </Text>
              <AppProgress indeterminate tone="primary" class="w-full"
                accessibilityLabel={phase()==='remote_connecting'?'正在连接远程 PC':'正在读取仓库'}/>
            </View>
          </If>

          <If when={phase()==='remote_offline'}>
            <Text accessibilityLiveRegion="polite" class={`${typeClass.body} text-muted-foreground`}>
              {descriptionText()}
            </Text>
          </If>

          <If when={phase()==='error'}>
            <If when={!!errSummary().raw} else={
              <Text accessibilityLiveRegion="polite" class={`${typeClass.body} text-muted-foreground`}>
                {descriptionText()}
              </Text>
            }>
              <View testID="repo-load-error-box"
                class={r.mobile?'p-3 rounded-[14px] gap-2':'p-3 rounded-lg gap-2'}
                style={{backgroundColor:color.tintDanger,borderWidth:1,borderColor:color.tintDangerBorder}}>
                <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}
                  style={{
                    minWidth:0,
                    userSelect:'text',
                    ...(errSummary().hasDetail?{numberOfLines:2,textOverflow:'ellipsis' as const}:{})
                  }}>
                  {errSummary().first}
                </Text>
                <If when={errSummary().hasDetail}>
                  <Action variant="text" size="sm" compact
                    label={errorExpanded()?'收起详情':'查看详情'}
                    expanded={errorExpanded()}
                    trailingIcon={errorExpanded()?'chevronUp':'chevronDown'}
                    onPress={()=>errorExpanded.set(!errorExpanded())}/>
                </If>
                <If when={errorExpanded() && errSummary().hasDetail}>
                  <AppScroll class="rounded-md bg-card/90 border border-border/60" style={{maxHeight:160}}>
                    <View class="p-2">
                      <Text class="text-muted-foreground" style={{...codeFont,...typeScale.caption,userSelect:'text'}}>
                        {errSummary().raw}
                      </Text>
                    </View>
                  </AppScroll>
                </If>
              </View>
            </If>
          </If>

          <If when={phase()==='remote_connecting' && !!p.onRemoteSettings}>
            <View class={actionContainerClass()}>
              <Action variant="ghost" size={p.compact()?'md':'sm'} centered touch={p.compact()} fullWidth={p.compact()}
                leadingIcon="remote" label="远程设置" onPress={p.onRemoteSettings}/>
            </View>
          </If>

          <If when={phase()==='remote_offline'}>
            <View class={actionContainerClass()}>
              <If when={!!p.onRemoteSettings} else={
                <Action variant="secondary" size="md" centered touch={p.compact()} fullWidth={p.compact()}
                  leadingIcon="refresh" label="重试打开" onPress={retryOpen}/>
              }>
                <Action variant="primary" size={p.compact()?'lg':'md'} centered touch={p.compact()} fullWidth={p.compact()}
                  leadingIcon="remote" label="远程设置" onPress={p.onRemoteSettings}/>
              </If>
              <If when={!p.showRail()}>
                <Action variant="secondary" size="md" centered touch={p.compact()} fullWidth={p.compact()}
                  leadingIcon="sidebar" label="切换仓库" onPress={p.onToggleRail}/>
              </If>
            </View>
          </If>

          <If when={phase()==='error'}>
            <View class={actionContainerClass()}>
              <Action variant="primary" size={p.compact()?'lg':'md'} centered touch={p.compact()} fullWidth={p.compact()}
                leadingIcon="refresh" label="重试打开" onPress={retryOpen}/>
              <If when={!p.showRail()}>
                <Action variant="secondary" size="md" centered touch={p.compact()} fullWidth={p.compact()}
                  leadingIcon="sidebar" label="切换仓库" onPress={p.onToggleRail}/>
              </If>
              <If when={isLocalDesktop()}>
                <>
                  <Action variant="ghost" size="md" centered touch={p.compact()} fullWidth={p.compact()}
                    label="添加本地仓库" onPress={r.openAddRepoDialog}/>
                  <Action variant="ghost" danger size="md" centered touch={p.compact()} fullWidth={p.compact()}
                    disabled={removing()} busy={removing()} busyLabel="正在移除"
                    label="从列表移除" onPress={()=>void r.removeRepo(root())}/>
                </>
              </If>
            </View>
          </If>
        </View>
      </View>
    </If>
  </AppScroll>;
}
