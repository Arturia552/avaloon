import {computed,linkedSignal,platform,Text,untracked,View,windowSize} from 'nsh';
import {Button} from 'nsh/base';
import {
  formatRelativeAge,
  formatResetCountdown,
  groupQuotaWindows,
  quotaProviderFullLabel,
  quotaProviderLabel,
  quotaSeverity,
  quotaStatusLabel,
  tightestWindow,
  worstQuotaSeverity,
  type ProviderQuota,
  type QuotaProviderId,
  type QuotaSeverity
} from '../../shared/quota';
import type {QuotaStore} from '../store/quotaStore';
import {
  APP_SHEET_DETENTS,Action,AppPopover,AppProgress,AppScroll,AppSheet,AppSheetHeader,EmptyState,Glyph,ProviderGlyph,SkeletonBlock,Spinner,StatusDot,
  captionClass,chatType,color,controlMetrics,createDelayedReveal,focusRingClass,layoutSpace,mobileControlMetrics,mobileGlassIslandSurface,mobileMinimalCardSurface,
  mobileSheetActionSurface,mobileTouchSize,pressScale,pressTransition,radius,space,tabular,textScale,tooltip,typeClass,
  type SemanticTone
} from '../../shared/ui';

function textToneClass(severity:QuotaSeverity):string{
  if(severity==='danger')return 'text-destructive';
  if(severity==='warning')return 'text-warning';
  return 'text-foreground';
}

function sourceNote(item:ProviderQuota,nowMs:number):string{
  if(!item.stale)return '';
  const age=formatRelativeAge(item.fetchedAt,nowMs);
  return age?`${age}缓存`:'缓存';
}

function engineQuotaMessage(item:ProviderQuota):string{
  const name=quotaProviderFullLabel(item.provider);
  const message=item.message;
  if(!message)return item.status==='error'?'额度获取失败':quotaStatusLabel(item.status);
  if(message===name+' 账号已就绪，当前未提供额度数值' || message==='当前套餐未提供剩余额度数值')return '未提供额度数值';
  if(message==='API Key 按量模式无订阅额度')return 'API Key 无订阅额度';
  if(message==='无法获取 '+name+' 额度')return '额度获取失败';
  if(message==='无法读取 '+name+' 账号')return '无法读取账号';
  if(message==='当前提供商没有 '+name+' 订阅额度')return '当前提供商无订阅额度';
  return message.startsWith(name+' ')?message.slice(name.length+1):message;
}

export function QuotaBar(p:{remainingPercent:number;height?:number;accessibilityLabel?:string}){
  const pct=()=>Math.max(0,Math.min(100,Math.round(p.remainingPercent)));
  return <View class="w-full justify-center" style={{minHeight:p.height??4,minWidth:28}}>
    <AppProgress class="w-full" value={pct()} tone={quotaSeverity(pct())} accessibilityLabel={p.accessibilityLabel??'剩余额度'}/>
  </View>;
}

export function QuotaProviderDetail(p:{provider:ProviderQuota;nowMs:number;compact?:boolean;mobile?:boolean}){
  const item=()=>p.provider;
  const groups=computed(()=>groupQuotaWindows(item().windows));
  const note=computed(()=>sourceNote(item(),p.nowMs));

  if(p.mobile){
    return <View class={p.compact?layoutSpace.inlineGap:layoutSpace.cardGap}>
      <If when={groups().length>0} else={
        <Text class={captionClass}>
          {p.compact?engineQuotaMessage(item()):item().message || quotaStatusLabel(item().status)}
        </Text>
      }>
        <Each of={groups()} key={g=>g.group??'__default__'}>
          {(group,index)=><View class="gap-2"
            classList={{'pt-3 border-t border-border/60':index()>0}}>
            <If when={group().group}>
              {name=><Text class={`${typeClass.caption} font-semibold text-muted-foreground`}>{name()}</Text>}
            </If>
            <View class="gap-2">
              <Each of={group().windows} key={w=>w.id}>
                {win=>{
                  const sev=()=>quotaSeverity(win().remainingPercent);
                  const countdown=()=>formatResetCountdown(win().resetsAt,p.nowMs);
                  if(p.compact){
                    return <View class={layoutSpace.tightGap}>
                      <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
                        <Text class={`${typeClass.label} text-foreground`}
                          style={{minWidth:0,flexShrink:1}}>{win().label}</Text>
                        <Text class={captionClass} style={tabular}>{countdown()}</Text>
                        <Text class={`${typeClass.label} font-semibold ${textToneClass(sev())}`}
                          accessibilityLabel={`剩余额度 ${win().remainingPercent}%`}
                          style={{...tabular,flexShrink:0}}>{win().remainingPercent+'%'}</Text>
                      </View>
                      <QuotaBar remainingPercent={win().remainingPercent} accessibilityLabel={win().label+' 剩余额度'}/>
                    </View>;
                  }
                  return <View class="flex-row items-center gap-2" style={{minHeight:22}}>
                    <Text class={`${typeClass.label} text-foreground`}
                      style={{minWidth:42,maxWidth:92,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {win().label}
                    </Text>
                    <View class="flex-1 flex-row items-center justify-end gap-2" style={{minWidth:0}}>
                      <Text class={`flex-1 ${typeClass.micro} text-muted-foreground`}
                        style={{...tabular,minWidth:0,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
                        {countdown()}
                      </Text>
                      <View style={{width:56,flexShrink:0}}>
                        <QuotaBar remainingPercent={win().remainingPercent} height={4}
                          accessibilityLabel={win().label+' 剩余额度'}/>
                      </View>
                      <Text class={`${typeClass.caption} font-semibold ${textToneClass(sev())}`}
                        style={{...tabular,minWidth:60,textAlign:'right',flexShrink:0,numberOfLines:1}}>
                        {'剩余 '+win().remainingPercent+'%'}
                      </Text>
                    </View>
                  </View>;
                }}
              </Each>
            </View>
          </View>}
        </Each>
      </If>
      <If when={note()}>
        {text=><Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>
          {text()}
        </Text>}
      </If>
    </View>;
  }

  return <View class={p.compact?layoutSpace.inlineGap:layoutSpace.cardGap}>
    <If when={groups().length>0} else={
      <Text class={captionClass}>
        {item().message || quotaStatusLabel(item().status)}
      </Text>
    }>
      <Each of={groups()} key={g=>g.group??'__default__'}>
        {(group,index)=><View class="gap-2"
          classList={{'pt-2 border-t border-border/60':index()>0}}>
          <If when={group().group}>
            {name=><Text class={`${typeClass.micro} font-semibold text-muted-foreground`}>{name()}</Text>}
          </If>
          <View class="gap-2">
            <Each of={group().windows} key={w=>w.id}>
              {win=>{
                const sev=()=>quotaSeverity(win().remainingPercent);
                const countdown=()=>formatResetCountdown(win().resetsAt,p.nowMs);
                return <View class="flex-row items-center gap-2" style={{minHeight:18}}>
                  <Text class={`${typeClass.caption} font-medium text-foreground`}
                    style={{minWidth:40,maxWidth:84,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {win().label}
                  </Text>
                  <View class="flex-1 flex-row items-center justify-end gap-2" style={{minWidth:0}}>
                    <Text class={`flex-1 ${typeClass.micro} text-muted-foreground`}
                      style={{...tabular,minWidth:0,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>
                      {countdown()}
                    </Text>
                    <View style={{width:52,flexShrink:0}}>
                      <QuotaBar remainingPercent={win().remainingPercent} height={4}
                        accessibilityLabel={win().label+' 剩余额度'}/>
                    </View>
                    <Text class={`${typeClass.caption} font-semibold ${textToneClass(sev())}`}
                      style={{...tabular,minWidth:60,textAlign:'right',flexShrink:0,numberOfLines:1}}>
                      {'剩余 '+win().remainingPercent+'%'}
                    </Text>
                  </View>
                </View>;
              }}
            </Each>
          </View>
        </View>}
      </Each>
    </If>
    <If when={note()}>
      {text=><Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>
        {text()}
      </Text>}
    </If>
  </View>;
}

function providerStatusMeta(item:ProviderQuota):{label:string;tone:'success'|'warning'|'danger'|'muted';normalReady:boolean}{
  if(item.status==='ready'){
    if(item.stale)return {label:'缓存',tone:'warning',normalReady:false};
    const win=tightestWindow(item);
    return win
      ? {label:'已就绪',tone:quotaSeverity(win.remainingPercent),normalReady:true}
      : {label:'未提供数值',tone:'muted',normalReady:false};
  }
  if(item.status==='unauthenticated')return {label:'需登录',tone:'warning',normalReady:false};
  if(item.status==='api_key')return {label:'API Key',tone:'muted',normalReady:false};
  if(item.status==='error')return {label:'获取失败',tone:'danger',normalReady:false};
  return {label:'未安装',tone:'muted',normalReady:false};
}

function ProviderStatusPill(p:{provider:ProviderQuota}){
  const meta=computed(()=>providerStatusMeta(p.provider));
  const alert=()=>!meta().normalReady && (meta().tone==='warning' || meta().tone==='danger');
  return <If when={alert()} else={
    <Text class={`${typeClass.micro} font-medium text-muted-foreground`} style={{flexShrink:0}}>
      {meta().label}
    </Text>
  }>
    <View class={`px-2 py-1 rounded-full ${meta().tone==='danger'?'bg-destructive/10':'bg-warning/10'}`}
      style={{flexShrink:0}}>
      <Text class={`${typeClass.micro} font-medium ${meta().tone==='danger'?'text-destructive':'text-warning'}`}>{meta().label}</Text>
    </View>
  </If>;
}

function MobileProviderStatusHint(p:{provider:ProviderQuota}){
  const meta=computed(()=>providerStatusMeta(p.provider));
  return <If when={!meta().normalReady}>
    <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
      <If when={meta().tone==='warning' || meta().tone==='danger'}>
        <StatusDot tone={meta().tone}/>
      </If>
      <Text class={`${typeClass.caption} font-medium`}
        classList={{
          'text-warning':meta().tone==='warning',
          'text-destructive':meta().tone==='danger',
          'text-muted-foreground':meta().tone==='muted'
        }}>
        {meta().label}
      </Text>
    </View>
  </If>;
}

const QUOTA_SKELETON_ROWS:readonly {
  readonly key:string;
  readonly titleWidth:number;
  readonly rows:readonly {readonly labelWidth:number;readonly metaWidth:number}[];
}[]=[
  {key:'primary',titleWidth:84,rows:[{labelWidth:62,metaWidth:44},{labelWidth:50,metaWidth:54}]},
  {key:'secondary',titleWidth:104,rows:[{labelWidth:58,metaWidth:48},{labelWidth:46,metaWidth:40}]}
];

function QuotaLoadingSkeleton(p:{touch:boolean}){
  const iconSize=p.touch?16:15;
  const barWidth=p.touch?56:52;
  const rowMinHeight=p.touch?22:18;
  return <View testID="quota-detail-loading" accessibilityLiveRegion="polite" accessibilityLabel="正在查询额度"
    class={p.touch?layoutSpace.cardGap:'gap-2'}>
    <Each of={QUOTA_SKELETON_ROWS} key={item=>item.key}>
      {card=><View
        class={p.touch
          ? `${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`
          : `rounded-[10px] bg-card border border-border ${layoutSpace.rowPad} gap-2`}
        style={p.touch?mobileMinimalCardSurface():undefined}>
        <View class="flex-row items-center justify-between gap-2">
          <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
            <SkeletonBlock width={iconSize} height={iconSize} radius={Math.ceil(iconSize/2)}/>
            <SkeletonBlock width={card().titleWidth} height={p.touch?16:14}/>
          </View>
          <SkeletonBlock width={42} height={p.touch?14:12}/>
        </View>
        <View class="gap-2">
          <Each of={card().rows} key="index">
            {row=><View class="flex-row items-center gap-2" style={{minHeight:rowMinHeight}}>
              <SkeletonBlock width={row().labelWidth} height={p.touch?14:12}/>
              <View class="flex-1 flex-row items-center justify-end gap-2" style={{minWidth:0}}>
                <SkeletonBlock width={row().metaWidth} height={12}/>
                <SkeletonBlock width={barWidth} height={4} radius={2}/>
                <SkeletonBlock width={56} height={12}/>
              </View>
            </View>}
          </Each>
        </View>
      </View>}
    </Each>
  </View>;
}

export function QuotaDetailBody(p:{
  quota:QuotaStore;
  touch:boolean;
  embedded?:boolean;
  titleVisible?:boolean;
  showRefresh?:boolean;
  canLogin?:boolean;
  onLogin?:(provider:QuotaProviderId)=>void;
  onRemoteSettings?:()=>void;
}){
  const showTitle=()=>p.titleVisible!==false;
  const showRefresh=()=>p.showRefresh!==false;
  const showLoadingSkeleton=createDelayedReveal(()=>p.quota.loading());
  const snap=()=>p.quota.snapshot();
  const providers=computed(()=>snap()?.providers??[]);
  const updatedText=computed(()=>{
    const at=snap()?.updatedAt;
    return at?formatRelativeAge(at,p.quota.clockNow())+'更新':'';
  });
  const showQuickLogin=(item:ProviderQuota)=>
    item.status==='unauthenticated' && !p.quota.offline() && p.canLogin!==false && !!p.onLogin;

  if(p.touch){
    const showHeaderRefresh=()=>showRefresh() && !p.quota.offline() && (providers().length>0 || !p.quota.loading());
    const showHeaderRow=()=>!p.embedded && (showTitle() || !!p.quota.machineName() || !!updatedText() || showHeaderRefresh());
    return <View class={showTitle()?layoutSpace.cardGap:`${layoutSpace.sheetPad} pt-1 ${layoutSpace.cardGap}`}>
      <If when={showHeaderRow()}>
        <View class="flex-row items-center justify-between gap-2 px-1">
          <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
            <If when={showTitle()}>
              <Text role="header" accessibilityLevel={3} class={`${typeClass.heading} text-foreground`}>
                引擎额度
              </Text>
            </If>
            <If when={p.quota.machineName()}>
              {name=><Text class={`${typeClass.caption} font-medium text-muted-foreground`}
                style={{flexShrink:1,maxWidth:160,numberOfLines:1,textOverflow:'ellipsis'}}>
                {name()}
              </Text>}
            </If>
          </View>
          <View class="flex-row items-center gap-2" style={{flexShrink:0}}>
            <If when={updatedText()}>
              {text=><Text class={captionClass} style={tabular}>{text()}</Text>}
            </If>
            <If when={showHeaderRefresh()}>
              <Action variant="ghost" size="sm" centered touch icon="refresh"
                busy={p.quota.refreshing()} busyLabel="刷新中" label="刷新"
                hint="查询 Codex 和 Antigravity 额度"
                onPress={()=>void p.quota.refresh(true)}/>
            </If>
          </View>
        </View>
      </If>

      <If when={showLoadingSkeleton()}>
        <QuotaLoadingSkeleton touch/>
      </If>

      <If when={!p.quota.loading() && !providers().length && p.quota.offline()}>
        <View style={mobileMinimalCardSurface()}>
          <EmptyState testID="quota-empty-offline" compact icon="remote"
            title="离线时暂无额度缓存"
            description="恢复连接后会自动同步各引擎额度。"
            actionLabel={p.onRemoteSettings?'远程设置':undefined}
            actionVariant="tonal"
            onAction={p.onRemoteSettings}/>
        </View>
      </If>
      <If when={!p.quota.loading() && !providers().length && !p.quota.offline() && !p.quota.error()}>
        <View style={mobileMinimalCardSurface()}>
          <EmptyState testID="quota-empty-uncached" compact icon="retro"
            title="暂无额度数据"
            description="刷新后可查看各引擎剩余额度。"
            actionLabel={p.embedded?undefined:'刷新额度'}
            actionVariant="tonal"
            actionBusy={p.quota.refreshing()}
            onAction={()=>void p.quota.refresh(true)}/>
        </View>
      </If>
      <If when={!p.quota.loading() && !p.quota.offline() && !!p.quota.error()}>
        <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`} style={mobileMinimalCardSurface({tone:'danger',radius:p.embedded?radius.bubble:undefined})}>
          <View class="flex-row items-center gap-2">
            <View class="shrink-0"><StatusDot tone="danger"/></View>
            <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>{p.quota.error()}</Text>
          </View>
          <If when={!p.embedded && !providers().length}>
            <Action size="md" touch centered label="重试" onPress={()=>void p.quota.refresh(true)}/>
          </If>
        </View>
      </If>

      <If when={providers().length>0}>
        <View class={layoutSpace.cardGap}>
          <Each of={providers()} key={item=>item.provider}>
            {item=><View testID={'quota-detail-'+item().provider}
              class={`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`}
              style={mobileMinimalCardSurface()}>
              <View class="flex-row items-center justify-between gap-2">
                <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
                  <View style={{flexShrink:0}}>
                    <ProviderGlyph provider={item().provider} size={16}
                      tone={item().status==='ready'?'default':'muted'}/>
                  </View>
                  <Text role="header" accessibilityLevel={4} class={`${typeClass.heading} text-foreground`}
                    style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {quotaProviderFullLabel(item().provider)}
                  </Text>
                </View>
                <MobileProviderStatusHint provider={item()}/>
              </View>
              <If when={showQuickLogin(item())} else={
                <QuotaProviderDetail provider={item()} nowMs={p.quota.clockNow()} mobile compact={p.embedded}/>
              }>
                <View testID={'quota-login-row-'+item().provider} class="flex-row items-center justify-between gap-2">
                  <View class="flex-1" style={{minWidth:0}}>
                    <QuotaProviderDetail provider={item()} nowMs={p.quota.clockNow()} mobile compact={p.embedded}/>
                  </View>
                  <View style={{flexShrink:0}}>
                    <Action variant="tonal" size="md" touch centered
                      label="去登录"
                      hint={`登录 ${quotaProviderFullLabel(item().provider)}`}
                      onPress={()=>p.onLogin?.(item().provider)}/>
                  </View>
                </View>
              </If>
            </View>}
          </Each>
        </View>
      </If>
    </View>;
  }

  return <View class={p.embedded?layoutSpace.cardGap:`${layoutSpace.cardPadDesktop} ${layoutSpace.cardGap}`}>
    <If when={!p.embedded}><View class="flex-row items-center justify-between gap-2 px-1">
      <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
        <If when={showTitle()}>
          <Text role="header" accessibilityLevel={3} class="text-foreground" style={chatType.role}>
            引擎额度
          </Text>
        </If>
        <If when={p.quota.machineName()}>
          {name=><Text class={`${typeClass.micro} font-medium text-muted-foreground`}
            style={{flexShrink:1,maxWidth:140,numberOfLines:1,textOverflow:'ellipsis'}}>
            {name()}
          </Text>}
        </If>
        <If when={!showTitle() && !p.quota.machineName() && updatedText()}>
          {text=><Text class={captionClass} style={tabular}>{text()}</Text>}
        </If>
      </View>
      <View class="flex-row items-center gap-2" style={{flexShrink:0}}>
        <If when={(showTitle() || !!p.quota.machineName()) && updatedText()}>
          {text=><Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>{text()}</Text>}
        </If>
        <If when={showRefresh() && !p.quota.offline() && (providers().length>0 || !p.quota.loading())}>
          <Action variant="ghost" size="sm" centered touch={false} icon="refresh"
            busy={p.quota.refreshing()} busyLabel="刷新中" label="刷新"
            hint="查询 Codex 和 Antigravity 额度"
            onPress={()=>void p.quota.refresh(true)}/>
        </If>
      </View>
    </View></If>

    <If when={showLoadingSkeleton()}>
      <QuotaLoadingSkeleton touch={false}/>
    </If>

    <If when={!p.quota.loading() && !providers().length && p.quota.offline()}>
      <View class="rounded-[10px] bg-card border border-border">
        <EmptyState testID="quota-empty-offline" compact icon="remote"
          title="离线时暂无额度缓存"
          description="恢复连接后会自动同步各引擎额度。"
          actionLabel={p.onRemoteSettings?'远程设置':undefined}
          actionVariant="secondary"
          onAction={p.onRemoteSettings}/>
      </View>
    </If>
    <If when={!p.quota.loading() && !providers().length && !p.quota.offline() && !p.quota.error()}>
      <View class="rounded-[10px] bg-card border border-border">
        <EmptyState testID="quota-empty-uncached" compact icon="retro"
          title="暂无额度数据"
          description="刷新后可查看各引擎剩余额度。"
          actionLabel={p.embedded?undefined:'刷新额度'}
          actionVariant="secondary"
          actionBusy={p.quota.refreshing()}
          onAction={()=>void p.quota.refresh(true)}/>
      </View>
    </If>
    <If when={!p.quota.loading() && !p.quota.offline() && !!p.quota.error()}>
      <View class={`rounded-[10px] bg-destructive/10 ${layoutSpace.rowPad} gap-2`}
        style={{borderWidth:1,borderColor:color.tintDangerBorder}}>
        <View class="flex-row items-center gap-2">
          <View class="shrink-0"><StatusDot tone="danger"/></View>
          <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.caption} text-destructive`} style={{minWidth:0}}>{p.quota.error()}</Text>
        </View>
        <If when={!p.embedded && !providers().length}>
          <Action size="sm" touch={false} label="重试" onPress={()=>void p.quota.refresh(true)}/>
        </If>
      </View>
    </If>

    <If when={providers().length>0}>
      <View class="gap-2">
        <Each of={providers()} key={item=>item.provider}>
          {item=><View testID={'quota-detail-'+item().provider}
            class={`rounded-[10px] bg-card border border-border ${layoutSpace.rowPad} gap-2`}>
            <View class="flex-row items-center justify-between gap-2">
              <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
                <View style={{flexShrink:0}}>
                  <ProviderGlyph provider={item().provider} size={15}
                    tone={item().status==='ready'?'default':'muted'}/>
                </View>
                <Text role="header" accessibilityLevel={4} class="text-foreground"
                  style={{...chatType.role,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {quotaProviderFullLabel(item().provider)}
                </Text>
              </View>
              <ProviderStatusPill provider={item()}/>
            </View>
            <If when={showQuickLogin(item())} else={
              <QuotaProviderDetail provider={item()} nowMs={p.quota.clockNow()} compact/>
            }>
              <View testID={'quota-login-row-'+item().provider} class="flex-row items-center justify-between gap-2">
                <View class="flex-1" style={{minWidth:0}}>
                  <QuotaProviderDetail provider={item()} nowMs={p.quota.clockNow()} compact/>
                </View>
                <View style={{flexShrink:0}}>
                  <Action variant="tonal" size="sm" compact touch={false} centered
                    label="去登录"
                    hint={`登录 ${quotaProviderFullLabel(item().provider)}`}
                    onPress={()=>p.onLogin?.(item().provider)}/>
                </View>
              </View>
            </If>
          </View>}
        </Each>
      </View>
    </If>
  </View>;
}

/** Sidebar footer section displaying engine quota summaries with a detail popover or mobile bottom sheet. */
export function SidebarQuotaSection(p:{
  quota?:QuotaStore;
  collapsed:boolean;
  compact:boolean;
  mobile:boolean;
  glass?:boolean;
  visible?:()=>boolean;
  canLogin?:boolean;
  onLogin?:(provider:QuotaProviderId)=>void;
  onRemoteSettings?:()=>void;
}){
  const visible=computed(()=>p.visible?!!p.visible():true);
  const open=linkedSignal(()=>{
    void visible();
    return false;
  });
  const isOpen=computed(()=>visible() && open());
  const setOpen=(next:boolean)=>{
    const shouldOpen=next && untracked(visible);
    const wasOpen=untracked(isOpen);
    open.set(shouldOpen);
    if(shouldOpen && !wasOpen){
      p.quota?.refreshIfStale();
    }
  };
  const handleQuickLogin=(provider:QuotaProviderId)=>{
    setOpen(false);
    p.onLogin?.(provider);
  };
  const handleRemoteSettings=()=>{
    setOpen(false);
    p.onRemoteSettings?.();
  };
  const showTriggerLoading=createDelayedReveal(()=>!!p.quota?.loading());
  const touch=()=>!platform.desktop || p.mobile;
  const readyItems=()=>p.quota?.summary()??[];
  const worstTone=computed<SemanticTone>(()=>{
    const list=p.quota?.snapshot()?.providers??[];
    return worstQuotaSeverity(list);
  });
  const summaryTooltip=computed(()=>{
    if(p.quota?.loading())return '正在查询额度';
    const items=readyItems();
    if(!items.length)return '查看引擎额度';
    return items.map(({item,tightest})=>{
      const remaining=tightest?'剩余 '+tightest.remainingPercent+'%':item.message??'未提供数值';
      return quotaProviderLabel(item.provider)+' '+remaining+(item.stale?' (缓存)':'');
    }).join(' / ');
  });

  const glassHitSlop=()=>{
    if(!p.glass)return undefined;
    const target=mobileTouchSize();
    if(!target || target<=34)return undefined;
    const y=Math.max(4,Math.ceil((target-34)/2));
    return {top:y,bottom:y,left:0,right:0};
  };
  const sheetCircleHitSlop=()=>{
    const target=mobileTouchSize()??44;
    return Math.max(4,Math.ceil((target-mobileControlMetrics.md.minHeight)/2));
  };
  const glassTriggerStyle=()=>({
    padding:0,
    ...mobileGlassIslandSurface({selected:isOpen()}),
    borderRadius:radius.dialog,
    ...pressTransition()
  });

  function ExpandedTrigger(opt:{asButton?:boolean}){
    const q=p.quota!;
    const glass=!opt.asButton && !!p.glass;
    const body=()=><If when={readyItems().length>0} else={
      <View class="flex-row items-center justify-between gap-2">
        <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
          <If when={showTriggerLoading()} else={<Glyph name="retro" size={14} tone="muted"/>}>
            <Spinner size={12} tone="muted"/>
          </If>
          <Text class={touch()?`${typeClass.label} text-foreground`:`${typeClass.caption} font-medium text-muted-foreground`}
            style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
            引擎额度
          </Text>
        </View>
        <If when={!q.loading()}>
          <Text class={`${typeClass.micro} text-muted-foreground`} style={{flexShrink:0}}>
            {q.offline() && !q.snapshot()?'暂无缓存':q.error()?'暂不可用':'查看'}
          </Text>
        </If>
      </View>
    }>
      <View class={glass?layoutSpace.tightGap:layoutSpace.inlineGap}>
        <Each of={readyItems()} key={entry=>entry.item.provider}>
          {entry=>{
            return <View testID={'sidebar-quota-row-'+entry().item.provider} class="flex-row items-center gap-2"
              style={glass?{minHeight:16}:undefined}>
              <View style={{flexShrink:0}}>
                <ProviderGlyph provider={entry().item.provider} size={13} tone="muted"/>
              </View>
              <If when={entry().tightest} else={
                <Text class={`flex-1 ${captionClass}`} style={{minWidth:0,textAlign:'right',numberOfLines:1,textOverflow:'ellipsis'}}>未提供数值</Text>
              }>
                {win=><>
                  <If when={platform.desktop}>
                    <Text class={captionClass} style={{width:Math.round(92*textScale()),minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {(win().group || quotaProviderLabel(entry().item.provider))+' · '+win().label}
                    </Text>
                  </If>
                  <View class="flex-1" style={{minWidth:32}}>
                    <QuotaBar remainingPercent={win().remainingPercent} height={4} accessibilityLabel={quotaProviderLabel(entry().item.provider)+' 剩余额度'}/>
                  </View>
                  <Text class={`${typeClass.caption} font-semibold ${textToneClass(quotaSeverity(win().remainingPercent))}`}
                    style={{...tabular,minWidth:34,textAlign:'right',flexShrink:0,numberOfLines:1}}>
                    {win().remainingPercent+'%'}
                  </Text>
                </>}
              </If>
            </View>;
          }}
        </Each>
      </View>
    </If>;
    if(opt.asButton){
      return <Button testID="sidebar-quota-trigger"
        accessibilityLabel="引擎额度"
        expanded={isOpen()}
        hasPopup
        class={`w-full items-stretch justify-center gap-2 bg-transparent rounded-lg ${layoutSpace.rowPad} hover:bg-muted/85 active:bg-accent ${focusRingClass}`}
        classList={{'bg-accent':isOpen()}}
        activeStyle={pressScale()}
        style={{minHeight:mobileTouchSize()??34,borderRadius:radius.md,...pressTransition()}}>
        {body()}
      </Button>;
    }
    return <View
      class={'w-full justify-center gap-2 bg-transparent '+(glass
        ? layoutSpace.rowPad
        : `rounded-lg ${layoutSpace.rowPad} hover:bg-muted/85 active:bg-accent`)}
      classList={glass?undefined:{'bg-accent':isOpen()}}
      style={glass
        ? {minHeight:34}
        : {minHeight:mobileTouchSize()??34,borderRadius:radius.md,...pressTransition()}}>
      {body()}
    </View>;
  }

  function CollapsedTrigger(){
    return <Button testID="sidebar-quota-collapsed-trigger"
      accessibilityLabel="引擎额度"
      accessibilityHint={summaryTooltip()}
      busy={showTriggerLoading()}
      expanded={isOpen()}
      hasPopup
      tooltip={tooltip(summaryTooltip())}
      class={'items-center justify-center relative rounded-[10px] bg-transparent hover:bg-muted active:bg-accent '+focusRingClass}
      classList={{'bg-accent':isOpen()}}
      activeStyle={pressScale(true)}
      style={{minWidth:controlMetrics.lg.iconSize,minHeight:controlMetrics.lg.minHeight,...pressTransition(true)}}>
      <If when={showTriggerLoading()} else={<Glyph name="retro" size={16} tone={isOpen()?'default':'muted'}/>}>
        <Spinner size={16}/>
      </If>
      <If when={worstTone()!=='muted'}>
        <View style={{position:'absolute',top:7,right:7}}>
          <StatusDot tone={worstTone()}/>
        </View>
      </If>
    </Button>;
  }

  return <If when={!!p.quota && p.quota.supported()}>
    {()=>{
      const q=p.quota!;
      const useSheet=()=>touch() && p.compact;
      return <If when={useSheet()} else={
        <AppPopover open={isOpen()} onOpenChange={e=>setOpen(e.open)}
          placement={p.collapsed?'right':'top'} align={p.collapsed?'end':'start'} offset={space.sm} margin={space.md}
          width={Math.min(340,windowSize().width-space.xxl)} padding={0}
          trigger={p.collapsed?<CollapsedTrigger/>:<ExpandedTrigger asButton/>}>
          <AppScroll style={{maxHeight:windowSize().height*0.7}}>
            <QuotaDetailBody quota={q} touch={false} canLogin={p.canLogin}
              onLogin={p.onLogin?handleQuickLogin:undefined}
              onRemoteSettings={p.onRemoteSettings?handleRemoteSettings:undefined}/>
          </AppScroll>
        </AppPopover>
      }>
        <>
          <Button testID="sidebar-quota-trigger" accessibilityLabel="引擎额度" expanded={isOpen()} hasPopup hitSlop={glassHitSlop()} onPress={()=>setOpen(true)}
            class={'w-full '+(p.glass?'rounded-[14px] overflow-hidden ':'rounded-lg bg-transparent ')+focusRingClass}
            activeStyle={pressScale()}
            style={p.glass
              ? glassTriggerStyle()
              : {padding:0,...pressTransition()}}>
            <ExpandedTrigger/>
          </Button>
          <AppSheet side="bottom" surface="canvas" open={isOpen()} accessibilityLabel="引擎额度"
            detents={APP_SHEET_DETENTS.compact}
            onOpenChange={e=>setOpen(e.open)}>
            <AppSheetHeader
              title="引擎额度"
              closeLabel="关闭引擎额度"
              onClose={()=>setOpen(false)}
              trailing={!q.offline() && !q.loading()?(
                <Button accessibilityLabel={q.refreshing()?'刷新中':'刷新'}
                  accessibilityHint="查询 Codex 和 Antigravity 额度"
                  disabled={q.refreshing()} busy={q.refreshing()}
                  hitSlop={sheetCircleHitSlop()}
                  onPress={()=>void q.refresh(true)}
                  class={'items-center justify-center rounded-full disabled:opacity-60 '+focusRingClass}
                  activeStyle={q.refreshing()?undefined:pressScale(true)}
                  style={{
                    width:mobileControlMetrics.md.minHeight,height:mobileControlMetrics.md.minHeight,
                    ...mobileSheetActionSurface(),
                    ...pressTransition(true)
                  }}>
                  <If when={q.refreshing()} else={<Glyph name="refresh" size={16} tone="default"/>}>
                    <Spinner size={15} tone="muted"/>
                  </If>
                </Button>
              ):undefined}/>
            <AppScroll style={{flex:1,minHeight:0}}>
              <QuotaDetailBody quota={q} touch titleVisible={false} showRefresh={false} canLogin={p.canLogin}
                onLogin={p.onLogin?handleQuickLogin:undefined}
                onRemoteSettings={p.onRemoteSettings?handleRemoteSettings:undefined}/>
            </AppScroll>
          </AppSheet>
        </>
      </If>;
    }}
  </If>;
}
