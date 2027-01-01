import {batch,cleanup,computed,effect,linkedSignal,signal,Text,untracked,View} from 'nsh';
import {
  APP_SHEET_DETENTS,Action,AppScroll,AppSheet,AppSheetHeader,AppSwitch,AppTab,AppTabs,
  EmptyState,IconButton,RadioGroup,RadioOption,SkeletonBlock,StatusDot,StatusHint,
  captionClass,chatType,codeFont,createDelayedReveal,hapticNotify,headingClass,layoutSpace,
  mobileMinimalCardSurface,mobileControlMetrics,
  pushToast,textScale,typeClass
} from '../shared/ui';
import {isRequirementHandedOff,type RepoStore,type Requirement} from '../desktop/store/repoStore';
import type {HandoffTransferResponse,PeerOverviewItem,PeersOverviewResponse} from '../shared/remote-protocol';
import {formatAccessError,isAbortError,type RequestFn} from '../shared/request';
import {PillBadge} from './PillBadge';
import type {Binding} from './session';

export type {PeerOverviewItem};
export type HandoffSheetMode='handoff'|'patch';

export type HandoffSessionError={
  root:string;
  requirement:string;
  mode:HandoffSheetMode;
  targetPcId?:string;
  targetName?:string;
  message:string;
};

export function formatHandoffErrorTitle(err:Pick<HandoffSessionError,'mode'|'targetName'>):string{
  const target=err.targetName?.trim();
  if(err.mode==='patch'){
    return target?`向 ${target} 投递补丁失败`:'投递补丁失败';
  }
  return target?`迁移至 ${target} 失败`:'迁移会话失败';
}

export function normalizePeersOverview(raw:unknown,currentPcId:string):PeerOverviewItem[]{
  const list=Array.isArray(raw)
    ? (raw as PeerOverviewItem[])
    : (raw && typeof raw==='object' && Array.isArray((raw as PeersOverviewResponse).peers)
      ? (raw as PeersOverviewResponse).peers
      : []);
  return list.filter(peer=>Boolean(peer?.pcId) && peer.pcId!==currentPcId && !peer.revoked);
}

export function readRequirementHandoff(req:Requirement|undefined):{handoffToPc:string;handoffFromPc:string;isHandedOff:boolean}{
  if(!req)return {handoffToPc:'',handoffFromPc:'',isHandedOff:false};
  const handoffToPc=req.handoffToPc?.trim() ?? '';
  const handoffFromPc=req.handoffFromPc?.trim() ?? '';
  return {
    handoffToPc,
    handoffFromPc,
    isHandedOff:isRequirementHandedOff({state:req.state,handoffToPc:handoffToPc || null})
  };
}

function HandoffStatus(p:{name:string;reclaiming:boolean}){
  return <StatusHint label={p.reclaiming?'正在迁回当前 PC':'已迁至 '+p.name}
    description={p.reclaiming?'取回会话记录和最新改动。':'当前 PC 只读，可在目标 PC 继续或迁回。'}
    trigger={<View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{minHeight:mobileControlMetrics.sm.minHeight}}>
      <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0,flexGrow:1,flexShrink:1,flexBasis:Math.round(144*textScale())}}>
        <View class="shrink-0"><StatusDot tone="warning" activity={p.reclaiming?'running':'static'}/></View>
        <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0}}>{'已迁至 '+p.name}</Text>
      </View>
      <PillBadge label="当前 PC 只读" tone="warning" tabularNums={false}/>
    </View>}/>;
}

export function PeerHandoffSheet(p:{
  open:()=>boolean;
  mode:()=>HandoffSheetMode;
  onModeChange:(mode:HandoffSheetMode)=>void;
  onClose:()=>void;
  repo:RepoStore;
  request:RequestFn;
  online:()=>boolean;
  currentPcId:string;
  pairedBindings:()=>Binding[];
  peers:()=>PeerOverviewItem[];
  peersLoading:()=>boolean;
  peersLoaded?:()=>boolean;
  peersError?:()=>string;
  onRefreshPeers:()=>void;
  reclaiming:()=>boolean;
  onReclaim:()=>Promise<boolean>;
  onSwitchPc:(pcId:string,target?:{root?:string;req?:string})=>void;
  handoffError?:()=>HandoffSessionError|null;
  onHandoffErrorChange?:(error:HandoffSessionError|null)=>void;
}){
  const r=()=>p.repo;
  const req=()=>r().selectedRequirement();
  let wasOpen=false;
  const openSeq=computed<number>((prev:number|undefined)=>{
    const current=prev??0;
    const open=p.open();
    const opened=open && !wasOpen;
    wasOpen=open;
    return opened?current+1:current;
  });
  const runVerify=signal(false);
  const submitting=signal(false);
  let activeAutoSwitch=true;
  const autoSwitch=linkedSignal(()=>{
    void openSeq();
    return untracked(submitting)?activeAutoSwitch:true;
  });
  function setAutoSwitch(checked:boolean){
    activeAutoSwitch=checked;
    autoSwitch.set(checked);
  }
  let activeSubmittingMode:HandoffSheetMode|null=null;
  let activeSubmittingTarget='';
  const submittingMode=linkedSignal<HandoffSheetMode|null>(()=>{
    void openSeq();
    return untracked(submitting)?activeSubmittingMode:null;
  });
  function setSubmittingMode(mode:HandoffSheetMode|null){
    activeSubmittingMode=mode;
    submittingMode.set(mode);
  }
  const fallbackError=signal<HandoffSessionError|null>(null);
  const activeHandoffError=computed<HandoffSessionError|null>(()=>
    p.handoffError?p.handoffError():fallbackError()
  );
  function setHandoffError(next:HandoffSessionError|null){
    if(p.onHandoffErrorChange)p.onHandoffErrorChange(next);
    else fallbackError.set(next);
  }
  let closed=false;
  const lifetime=new AbortController();
  cleanup(()=>{closed=true;lifetime.abort();});

  const activeMode=computed<HandoffSheetMode>(()=>submittingMode()??p.mode());
  const availablePeers=computed(()=>p.peers().filter(peer=>peer.online && !peer.revoked));
  const peersLoaded=computed(()=>p.peersLoaded?p.peersLoaded():(!p.peersLoading() || p.peers().length>0));
  const initialPeersLoading=computed(()=>
    p.open() && p.online() && p.peersLoading() && !availablePeers().length && !peersLoaded() && !p.peersError?.() && !submitting()
  );
  const showPeersSkeleton=createDelayedReveal(initialPeersLoading);

  type SelectionState={pcId:string;wentOffline:boolean};
  let sawAvailablePeers=false;
  let lastOpenSeq=0;
  let lastSelection:SelectionState={pcId:'',wentOffline:false};
  const selection=linkedSignal<SelectionState>(()=>{
    const seq=openSeq();
    const isOpen=p.open();
    const loading=p.peersLoading();
    const list=availablePeers();
    if(seq!==lastOpenSeq){
      lastOpenSeq=seq;
      sawAvailablePeers=false;
      const cached=untracked(p.online)?list:[];
      const failedTarget=untracked(activeHandoffError)?.targetPcId??'';
      const preferred=untracked(submitting) && activeSubmittingTarget
        ? activeSubmittingTarget
        : failedTarget && cached.some(peer=>peer.pcId===failedTarget)
          ? failedTarget
          : cached.length===1
            ? cached[0].pcId
            : '';
      const next:SelectionState={pcId:preferred,wentOffline:false};
      if(!loading && (list.length || next.pcId))sawAvailablePeers=true;
      lastSelection=next;
      return next;
    }
    if(!isOpen || loading)return lastSelection;
    const current=lastSelection.pcId;
    let next=lastSelection;
    if(current && !list.some(peer=>peer.pcId===current)){
      next={pcId:'',wentOffline:true};
    }else if(!current && !sawAvailablePeers && list.length===1){
      next={pcId:list[0].pcId,wentOffline:false};
    }
    if(list.length || current)sawAvailablePeers=true;
    lastSelection=next;
    return next;
  });
  function selectPeer(pcId:string){
    const next:SelectionState={pcId,wentOffline:false};
    lastSelection=next;
    selection.set(next);
  }
  const selectedPcId=()=>selection().pcId;
  const targetWentOffline=()=>selection().wentOffline;
  const handoff=computed(()=>readRequirementHandoff(req()));
  const isPaired=(pcId:string)=>p.pairedBindings().some(b=>b.pc===pcId);
  const selectedPeer=computed(()=>availablePeers().find(peer=>peer.pcId===selectedPcId())??null);
  const selectedPaired=computed(()=>Boolean(selectedPeer() && isPaired(selectedPeer()!.pcId)));

  effect(()=>{
    if(!p.open())return;
    let active=true;
    queueMicrotask(()=>{
      if(active && !closed && !untracked(submitting))p.onRefreshPeers();
    });
    return ()=>{active=false;};
  });

  const handoffTargetName=()=>{
    const target=handoff().handoffToPc;
    if(!target)return '其他 PC';
    return p.peers().find(item=>item.pcId===target)?.name
      ?? p.pairedBindings().find(item=>item.pc===target)?.name
      ?? target;
  };

  const canSubmit=computed(()=>{
    if(!p.online() || submitting() || !r().activeRepo() || !r().requirement())return false;
    const target=selectedPeer();
    if(!target || !target.online)return false;
    if(activeMode()==='patch' && !req()?.candidate)return false;
    return true;
  });

  async function submit(){
    const target=selectedPeer();
    const root=r().activeRepo();
    const requirement=r().requirement();
    if(!canSubmit() || !target || !root || !requirement)return;
    const mode=p.mode();
    const shouldRunVerify=runVerify();
    const shouldAutoSwitch=autoSwitch();
    const sameSession=()=>untracked(r().activeRepo)===root && untracked(r().requirement)===requirement;
    activeSubmittingTarget=target.pcId;
    activeAutoSwitch=shouldAutoSwitch;
    batch(()=>{
      submitting.set(true);
      setSubmittingMode(mode);
      setHandoffError(null);
    });
    try{
      if(mode==='handoff'){
        const res=await p.request<HandoffTransferResponse|null>('/handoff/remote-trigger',{
          root,
          requirement,
          targetPcId:target.pcId,
          runVerify:shouldRunVerify
        },{signal:lifetime.signal});
        if(closed)return;
        setHandoffError(null);
        const paired=isPaired(target.pcId);
        if(sameSession() && untracked(p.open))p.onClose();
        hapticNotify('success');
        if(paired && shouldAutoSwitch){
          const targetRoot=res?.targetRoot?.trim() || target.matchedRoot || root;
          const targetReq=res?.requirement?.trim() || requirement;
          pushToast(`会话已迁至 ${target.name}，正在切换`,'success');
          p.onSwitchPc(target.pcId,{root:targetRoot,req:targetReq});
        }else{
          await r().refresh(root).catch(()=>{});
          if(closed)return;
          pushToast(`会话已迁至 ${target.name}`,'success');
        }
      }else{
        const candidate=req()?.candidate;
        await p.request('/handoff/send-patch',{
          root,
          requirement,
          targetPcId:target.pcId,
          ...(candidate?{candidate}:{})
        },{signal:lifetime.signal});
        if(closed)return;
        setHandoffError(null);
        if(sameSession() && untracked(p.open))p.onClose();
        hapticNotify('success');
        await r().refresh(root).catch(()=>{});
        if(closed)return;
        pushToast(`已向 ${target.name} 投递补丁`,'success');
      }
    }catch(err){
      if(!closed && !isAbortError(err)){
        const reason=formatAccessError(err);
        const nextError:HandoffSessionError={
          root,
          requirement,
          mode,
          targetPcId:target.pcId,
          targetName:target.name,
          message:reason
        };
        setHandoffError(nextError);
        hapticNotify('error');
        if(!untracked(p.open)){
          pushToast(`${formatHandoffErrorTitle(nextError)}：${reason}`,'danger');
        }
      }
    }finally{
      activeSubmittingTarget='';
      if(!closed){
        batch(()=>{
          submitting.set(false);
          setSubmittingMode(null);
        });
      }
    }
  }

  return <AppSheet side="bottom" surface="canvas" open={p.open()} accessibilityLabel="跨机迁移 / 投递"
    detents={APP_SHEET_DETENTS.tall}
    onOpenChange={e=>{if(!e.open)p.onClose();}}
    onClose={()=>{if(!untracked(p.open) && !untracked(submitting))setSubmittingMode(null);}}
    footerClass="w-full"
    footerStyle={{flexShrink:0}}
    footer={<If when={selectedPeer() || submitting()}>
      <View class="border-t border-border/60 bg-background px-4 py-2">
        <Action size="lg" touch fullWidth centered variant="primary"
          label={activeMode()==='handoff'?'迁移会话':'投递补丁'}
          busy={submitting()}
          busyLabel={activeMode()==='handoff'?'正在迁移会话':'正在投递补丁'}
          disabled={!canSubmit()}
          onPress={()=>void submit()}/>
      </View>
    </If>}>
    <View testID="peer-handoff-sheet" style={{flex:1,flexDirection:'column',minHeight:0}}>
      <AppSheetHeader title="跨机迁移 / 投递" showClose closeLabel="关闭跨机面板" onClose={p.onClose}/>

      <View class="px-4 pb-3">
        <AppTabs variant="segmented" equal glass orientation="horizontal" accessibilityLabel="跨机操作模式">
          <AppTab label="迁移会话" selected={activeMode()==='handoff'} disabled={submitting()} class="disabled:opacity-50"
            onPress={()=>{if(!submitting())p.onModeChange('handoff');}}/>
          <AppTab label="仅发补丁" selected={activeMode()==='patch'} disabled={submitting()} class="disabled:opacity-50"
            onPress={()=>{if(!submitting())p.onModeChange('patch');}}/>
        </AppTabs>
      </View>

      <AppScroll style={{flex:1,minHeight:0}}>
        <View class={`${layoutSpace.sheetPad} pt-1 ${layoutSpace.sectionGapMobile}`}>
          <If when={activeMode()==='patch' || !handoff().isHandedOff}>
            <Text class={captionClass}>
              {activeMode()==='handoff'
                ? '迁移会话和改动后，当前 PC 将变为只读。'
                : '仅发送候选补丁，会话留在当前 PC。'}
            </Text>
          </If>
          <If when={handoff().isHandedOff}>
            <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`} style={mobileMinimalCardSurface()}>
              <HandoffStatus name={handoffTargetName()} reclaiming={p.reclaiming()}/>
              <Text class={captionClass}>
                迁回时将同步会话和最新改动。
              </Text>
              <View class={`flex-row flex-wrap items-center ${layoutSpace.cardGap}`}>
                <Action size="md" touch centered variant="tonal" label="迁回当前 PC"
                  busy={p.reclaiming()} busyLabel="正在迁回" disabled={!p.online() || p.reclaiming()}
                  onPress={()=>{void p.onReclaim().then(ok=>{if(ok)p.onClose();});}}/>
                <If when={isPaired(handoff().handoffToPc)}>
                  <Action size="md" touch centered variant="secondary" shape="card" label="切换到目标 PC" accessibilityLabel={'切换到 '+handoffTargetName()}
                    onPress={()=>{p.onClose();p.onSwitchPc(handoff().handoffToPc,{root:r().activeRepo(),req:r().requirement()});}}/>
                </If>
              </View>
            </View>
          </If>

          <If when={activeMode()==='patch' && !req()?.candidate}>
            <View class={`rounded-[16px] bg-tint-warning-subtle border border-tint-warning-border px-4 py-3 flex-row items-center ${layoutSpace.inlineGap}`}>
              <View class="shrink-0"><StatusDot tone="warning" activity="waiting"/></View>
              <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-warning`} style={{minWidth:0}}>
                生成候选提交后才能投递补丁。
              </Text>
            </View>
          </If>

          <View class={layoutSpace.inlineGap}>
            <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
              <Text role="header" accessibilityLevel={3} class={headingClass}>目标 PC</Text>
              <If when={availablePeers().length>0}>
                <Action size="md" touch centered variant="ghost" label="刷新列表" leadingIcon="refresh"
                  busy={p.peersLoading()} busyLabel="正在刷新" disabled={!p.online()} onPress={p.onRefreshPeers}/>
              </If>
            </View>
            <If when={availablePeers().length>0 && !!p.peersError?.()}>
              <View class={`${layoutSpace.rowPad} flex-row items-center ${layoutSpace.inlineGap}`} style={mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16})}>
                <View class="shrink-0"><StatusDot tone="danger"/></View>
                <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>{p.peersError?.()}</Text>
              </View>
            </If>
            <If when={targetWentOffline()}>
              <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-warning`}>
                目标 PC 不可用，请重新选择。
              </Text>
            </If>
            <If when={!availablePeers().length}>
              <If when={!!p.peersError?.()} else={
                <If when={initialPeersLoading()} else={
                  <View style={mobileMinimalCardSurface()}>
                    <EmptyState
                      testID="peer-handoff-empty"
                      icon="remote"
                      compact
                      title="暂无可用目标"
                      description={p.online()
                        ? '目标 PC 需在线、开启远程访问并与当前 PC 配对。'
                        : '当前 PC 未连接，重连后可刷新列表。'}
                      actionLabel={p.peersLoading()?'正在刷新':'刷新列表'}
                      actionVariant="primary"
                      actionBusy={p.peersLoading()}
                      actionDisabled={!p.online()}
                      onAction={p.onRefreshPeers}/>
                  </View>
                }>
                  <If when={showPeersSkeleton()}>
                    <View testID="peer-handoff-skeleton" class={`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`} style={mobileMinimalCardSurface()}>
                      <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
                        <SkeletonBlock width={18} height={18} radius={9}/>
                        <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0}}>
                          <SkeletonBlock width="46%" height={16}/>
                          <SkeletonBlock width="68%" height={12}/>
                        </View>
                      </View>
                      <View class={`border-t border-border/50 pt-3 flex-row items-center ${layoutSpace.inlineGap}`}>
                        <SkeletonBlock width={18} height={18} radius={9}/>
                        <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0}}>
                          <SkeletonBlock width="38%" height={16}/>
                          <SkeletonBlock width="60%" height={12}/>
                        </View>
                      </View>
                    </View>
                  </If>
                </If>
              }>
                <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`} style={mobileMinimalCardSurface({tone:'danger',radius:16})}>
                  <View class={`flex-row items-center ${layoutSpace.inlineGap}`}>
                    <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
                    <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>{p.peersError?.()}</Text>
                  </View>
                  <Action size="md" touch fullWidth centered variant="secondary" shape="card" leadingIcon="refresh"
                    label="重试" busy={p.peersLoading()} busyLabel="正在刷新" disabled={!p.online()} onPress={p.onRefreshPeers}/>
                </View>
              </If>
            </If>

            <If when={availablePeers().length>0}>
              <View class="p-2" style={mobileMinimalCardSurface()}>
                <RadioGroup accessibilityLabel="目标 PC" class={layoutSpace.inlineGap}>
                  <Each of={availablePeers()} key={peer=>peer.pcId}>{(peer,idx)=>{
                    const selected=()=>selectedPcId()===peer().pcId;
                    const details=()=>[peer().linkMode==='direct'?'直连':'隧道',isPaired(peer().pcId)?'此手机已配对':'',peer().repoMatched?'已匹配仓库':''].filter(Boolean).join(' / ');
                    return <View class={idx()>0?`border-t border-border/50 pt-2 ${layoutSpace.tightGap}`:layoutSpace.tightGap}>
                      <RadioOption
                        checked={selected()}
                        disabled={submitting()}
                        label={peer().name}
                        onSelect={()=>{
                          if(submitting())return;
                          selectPeer(peer().pcId);
                        }}/>
                      <View class={`pl-3 ${layoutSpace.tightGap}`} classList={{'opacity-50':submitting()}}>
                        <Text class={captionClass}>{details()}</Text>
                        <If when={peer().matchedRoot}>
                          {path=><Text class={captionClass} style={codeFont}>{path()}</Text>}
                        </If>
                      </View>
                    </View>;
                  }}</Each>
                </RadioGroup>
              </View>
            </If>
          </View>

          <If when={selectedPeer() && activeMode()==='handoff'}>
            <View class="px-4 py-1" style={mobileMinimalCardSurface()}>
              <View class="py-3">
                <AppSwitch
                  accessibilityLabel="迁入后立即启动验证"
                  label="迁入后立即验证候选"
                  checked={runVerify()}
                  disabled={submitting()}
                  onChange={e=>runVerify.set(e.checked)}/>
              </View>
              <If when={selectedPaired()}>
                <View class="border-t border-border/50 py-3">
                  <AppSwitch
                    accessibilityLabel="迁移后自动切换至目标 PC"
                    label="迁移后切换到目标 PC"
                    checked={autoSwitch()}
                    disabled={submitting()}
                    onChange={e=>setAutoSwitch(e.checked)}/>
                </View>
              </If>
            </View>
          </If>

          <If when={activeHandoffError()}>
            {err=><View testID="peer-handoff-error" class={`${layoutSpace.rowPad} flex-row items-start ${layoutSpace.inlineGap}`} style={mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16})}>
              <View class="pt-1" style={{flexShrink:0}}><StatusDot tone="danger"/></View>
              <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0}}>
                <Text class={`${typeClass.label} text-destructive`} style={{minWidth:0}}>{formatHandoffErrorTitle(err())}</Text>
                <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-foreground`} style={{minWidth:0}}>{err().message}</Text>
              </View>
              <IconButton size="md" touch icon="close" label="关闭提示" onPress={()=>setHandoffError(null)}/>
            </View>}
          </If>

          <If when={submitting()}>
            <View class={`flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad}`} style={mobileMinimalCardSurface({level:'inset',radius:16})}>
              <View class="shrink-0"><StatusDot tone="primary" activity="running"/></View>
              <Text accessibilityLiveRegion="polite" class={`flex-1 ${captionClass}`} style={{minWidth:0}}>
                {activeMode()==='handoff'?'可先收起面板，迁移将在后台继续。':'可先收起面板，投递将在后台继续。'}
              </Text>
            </View>
          </If>
        </View>
      </AppScroll>
    </View>
  </AppSheet>;
}
