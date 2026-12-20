import {batch,cleanup,computed,effect,linkedSignal,signal,Text,untracked,View} from 'nsh';
import {
  APP_SHEET_DETENTS,Action,AppScroll,AppSheet,AppSheetHeader,AppSwitch,AppTab,AppTabs,RadioGroup,RadioOption,StatusDot,StatusHint,
  captionClass,chatType,codeFontFamily,hapticNotify,headingClass,layoutSpace,
  mobileMinimalCardSurface,mobileTouchSize,
  pushToast,typeClass
} from '../shared/ui';
import {isRequirementHandedOff,type RepoStore,type Requirement} from '../desktop/store/repoStore';
import type {HandoffTransferResponse,PeerLinkMode} from '../shared/remote-protocol';
import {formatAccessError,isAbortError,type RequestFn} from '../shared/request';
import {MobileActivity} from './MobileActivity';
import {PillBadge} from './PillBadge';
import type {Binding} from './session';

export type HandoffSheetMode='handoff'|'patch';

export type PeerOverviewItem={
  pcId:string;
  name:string;
  role:'owner';
  online:boolean;
  linkMode:PeerLinkMode;
  matchedRoot?:string;
  repoMatched:boolean;
  activeJobs?:number;
};

export function normalizePeersOverview(raw:unknown,currentPcId:string):PeerOverviewItem[]{
  const list=Array.isArray(raw)
    ? raw
    : (raw && typeof raw==='object' && Array.isArray((raw as {peers?:unknown[]}).peers)
      ? (raw as {peers:unknown[]}).peers
      : []);
  const out:PeerOverviewItem[]=[];
  const seen=new Set<string>();
  for(const item of list){
    if(!item || typeof item!=='object')continue;
    const peer=item as Partial<PeerOverviewItem>;
    const pcId=typeof peer.pcId==='string'?peer.pcId.trim():'';
    if(!pcId || pcId===currentPcId || seen.has(pcId))continue;
    seen.add(pcId);
    const online=typeof peer.online==='boolean'?peer.online:peer.linkMode!=='offline';
    const linkMode:PeerLinkMode=!online
      ? 'offline'
      : peer.linkMode==='direct'
        ? 'direct'
        : 'relay';
    const name=(typeof peer.name==='string'?peer.name.trim():'') || pcId;
    const matchedRoot=(typeof peer.matchedRoot==='string'?peer.matchedRoot.trim():'') || undefined;
    const repoMatched=typeof peer.repoMatched==='boolean'?peer.repoMatched:Boolean(matchedRoot);
    const activeJobs=typeof peer.activeJobs==='number'?peer.activeJobs:undefined;
    out.push({pcId,name,role:'owner',online,linkMode,matchedRoot,repoMatched,activeJobs});
  }
  return out;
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
    description={p.reclaiming?'正在取回会话和最新改动。':'当前 PC 只读。可在目标 PC 继续操作，或将会话和最新改动迁回。'}
    trigger={<View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minHeight:mobileTouchSize()??44}}>
      <StatusDot tone="warning" activity={p.reclaiming?'running':'static'}/>
      <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
        {'已迁至 '+p.name}
      </Text>
      <PillBadge label="当前 PC 只读" tone="warning"/>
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
  peersError?:()=>string;
  onRefreshPeers:()=>void;
  reclaiming:()=>boolean;
  onReclaim:()=>Promise<boolean>;
  onSwitchPc:(pcId:string,target?:{root?:string;req?:string})=>void;
}){
  const r=()=>p.repo;
  const req=()=>r().selectedRequirement();
  const isDirectSession=()=>!!req()?.readOnly;
  let wasOpen=false;
  const openSeq=computed<number>((prev:number|undefined)=>{
    const current=prev??0;
    const open=p.open();
    const opened=open && !wasOpen;
    wasOpen=open;
    return opened?current+1:current;
  });
  const runVerify=signal(false);
  const autoSwitch=linkedSignal(()=>{void openSeq();return true;});
  const submitting=signal(false);
  let activeSubmittingMode:HandoffSheetMode|null=null;
  const submittingMode=linkedSignal<HandoffSheetMode|null>(()=>{
    void openSeq();
    return untracked(submitting)?activeSubmittingMode:null;
  });
  function setSubmittingMode(mode:HandoffSheetMode|null){
    activeSubmittingMode=mode;
    submittingMode.set(mode);
  }
  const sheetError=linkedSignal(()=>{void openSeq();return '';});
  let closed=false;
  const lifetime=new AbortController();
  cleanup(()=>{closed=true;lifetime.abort();});

  const activeMode=computed<HandoffSheetMode>(()=>isDirectSession()?'handoff':(submittingMode()??p.mode()));
  const availablePeers=computed(()=>p.peers().filter(peer=>peer.online));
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
      const next:SelectionState={pcId:cached.length===1?cached[0].pcId:'',wentOffline:false};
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
      if(active && !closed)p.onRefreshPeers();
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
    const mode=isDirectSession()?'handoff':p.mode();
    batch(()=>{
      submitting.set(true);
      setSubmittingMode(mode);
      sheetError.set('');
    });
    try{
      if(mode==='handoff'){
        const res=await p.request<HandoffTransferResponse|null>('/handoff/remote-trigger',{
          root,
          requirement,
          targetPcId:target.pcId,
          runVerify:!isDirectSession() && runVerify()
        },{signal:lifetime.signal});
        if(closed)return;
        const paired=isPaired(target.pcId);
        p.onClose();
        hapticNotify('success');
        if(paired && autoSwitch()){
          const targetRoot=res?.targetRoot?.trim() || target.matchedRoot || root;
          const targetReq=res?.requirement?.trim() || requirement;
          pushToast(`已迁移会话并切换到 ${target.name}`,'success');
          p.onSwitchPc(target.pcId,{root:targetRoot,req:targetReq});
        }else{
          await r().refresh(root);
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
        p.onClose();
        hapticNotify('success');
        await r().refresh(root);
        if(closed)return;
        pushToast(`已向 ${target.name} 投递补丁`,'success');
      }
    }catch(err){
      if(!closed && !isAbortError(err)){
        sheetError.set(formatAccessError(err));
        hapticNotify('error');
      }
    }finally{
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
    footer={<If when={selectedPeer()}>
      <View class="border-t border-border/60 bg-background px-4 py-3">
        <Action size="lg" touch fullWidth centered variant="primary"
          label={activeMode()==='handoff'?'迁移会话':'投递补丁'}
          busy={submitting()}
          busyLabel={activeMode()==='handoff'?'正在迁移会话':'正在投递补丁'}
          disabled={!canSubmit()}
          onPress={()=>void submit()}/>
      </View>
    </If>}>
    <View testID="peer-handoff-sheet" style={{flex:1,flexDirection:'column',minHeight:0}}>
      <AppSheetHeader title="跨机迁移 / 投递" closeLabel="关闭跨机面板" onClose={p.onClose}/>

      <If when={!isDirectSession()}>
        <View class="px-4 pb-3">
          <AppTabs variant="segmented" equal glass orientation="horizontal" accessibilityLabel="跨机操作模式">
            <AppTab label="迁移会话" selected={activeMode()==='handoff'} disabled={submitting()} class="disabled:opacity-50"
              onPress={()=>{if(!submitting())p.onModeChange('handoff');}}/>
            <AppTab label="仅发补丁" selected={activeMode()==='patch'} disabled={submitting()} class="disabled:opacity-50"
              onPress={()=>{if(!submitting())p.onModeChange('patch');}}/>
          </AppTabs>
        </View>
      </If>

      <AppScroll style={{flex:1,minHeight:0}}>
        <View class={`${layoutSpace.sheetPad} pt-1 ${layoutSpace.sectionGapMobile}`}>
          <If when={activeMode()==='patch' || !handoff().isHandedOff}>
            <Text class={captionClass}>
              {activeMode()==='handoff'
                ? '迁移会话记录和代码改动后，当前 PC 上的会话只读。'
                : '仅发送候选补丁，会话留在当前 PC。'}
            </Text>
          </If>
          <If when={handoff().isHandedOff}>
            <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.inlineGap}`} style={mobileMinimalCardSurface()}>
              <HandoffStatus name={handoffTargetName()} reclaiming={p.reclaiming()}/>
              <Text class={captionClass}>
                会话和最新改动将一起迁回。
              </Text>
              <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`}>
                <Action size="md" touch centered variant="tonal" label="迁回当前 PC"
                  busy={p.reclaiming()} busyLabel="正在迁回" disabled={!p.online() || p.reclaiming()}
                  onPress={()=>{void p.onReclaim().then(ok=>{if(ok)p.onClose();});}}/>
                <If when={isPaired(handoff().handoffToPc)}>
                  <Action size="md" touch centered variant="secondary" shape="card" label={'切换到 '+handoffTargetName()}
                    onPress={()=>{p.onClose();p.onSwitchPc(handoff().handoffToPc,{root:r().activeRepo(),req:r().requirement()});}}/>
                </If>
              </View>
            </View>
          </If>

          <If when={activeMode()==='patch' && !req()?.candidate}>
            <View class={`rounded-[16px] bg-warning/[0.09] px-4 py-3 flex-row items-center ${layoutSpace.inlineGap}`}>
              <StatusDot tone="warning" activity="waiting"/>
              <Text class={`flex-1 ${typeClass.label} text-warning`}>
                生成候选提交后才能投递补丁。
              </Text>
            </View>
          </If>

          <View class={layoutSpace.inlineGap}>
            <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
              <Text role="header" accessibilityLevel={3} class={headingClass}>目标 PC</Text>
              <If when={availablePeers().length>0}>
                <Action size="sm" touch variant="ghost" label="刷新列表" leadingIcon="refresh"
                  busy={p.peersLoading()} busyLabel="正在刷新" disabled={!p.online()} onPress={p.onRefreshPeers}/>
              </If>
            </View>
            <If when={p.peersLoading() && !submitting()}>
              <View class="px-4 py-2" style={mobileMinimalCardSurface()}>
                <MobileActivity label="正在查询设备" description="仅列出与当前 PC 配对且在线的所有者设备。"/>
              </View>
            </If>
            <If when={p.peersError?.()}>
              {msg=><View class={`${layoutSpace.rowPad} flex-row items-center ${layoutSpace.inlineGap}`} style={mobileMinimalCardSurface({tone:'danger',radius:16})}>
                <StatusDot tone="danger"/>
                <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>{msg()}</Text>
              </View>}
            </If>
            <If when={targetWentOffline()}>
              <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-warning`}>
                目标 PC 不可用，请重新选择。
              </Text>
            </If>
            <If when={!availablePeers().length}>
              <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.cardGap}`} style={mobileMinimalCardSurface()}>
                <If when={!p.peersLoading()}>
                  <View class={layoutSpace.tightGap}>
                    <Text class={headingClass}>暂无可用目标</Text>
                    <Text class={captionClass}>
                      目标 PC 需在线、开启远程访问并与当前 PC 配对。
                    </Text>
                    <If when={!p.online()}>
                      <Text class={captionClass}>请重连当前 PC 后刷新。</Text>
                    </If>
                  </View>
                </If>
                <Action size="lg" touch fullWidth variant="primary" leadingIcon="refresh"
                  label="刷新设备列表" busy={p.peersLoading()} busyLabel="正在查找在线 PC"
                  disabled={!p.online()} onPress={p.onRefreshPeers}/>
              </View>
            </If>

            <If when={availablePeers().length>0}>
              <View class="p-2" classList={{'opacity-50':submitting()}}
                style={{...mobileMinimalCardSurface(),pointerEvents:submitting()?'none':'auto'}}>
                <RadioGroup accessibilityLabel="目标 PC" class={layoutSpace.inlineGap}>
                  <Each of={availablePeers()} key={peer=>peer.pcId}>{(peer,idx)=>{
                    const selected=()=>selectedPcId()===peer().pcId;
                    const details=()=>[peer().linkMode==='direct'?'直连':'隧道',isPaired(peer().pcId)?'此手机已配对':'',peer().repoMatched?'已匹配仓库':''].filter(Boolean).join(' / ');
                    return <View class={idx()>0?`border-t border-border/50 pt-2 ${layoutSpace.tightGap}`:layoutSpace.tightGap}>
                      <RadioOption
                        checked={selected()}
                        label={peer().name}
                        onSelect={()=>{
                          if(submitting())return;
                          selectPeer(peer().pcId);
                        }}/>
                      <View class={`pl-3 ${layoutSpace.tightGap}`}>
                        <Text class={captionClass}>{details()}</Text>
                        <If when={peer().matchedRoot}>
                          {path=><Text class={captionClass} style={{fontFamily:codeFontFamily}}>{path()}</Text>}
                        </If>
                      </View>
                    </View>;
                  }}</Each>
                </RadioGroup>
              </View>
            </If>
          </View>

          <If when={selectedPeer() && activeMode()==='handoff' && (!isDirectSession() || selectedPaired())}>
            <View class="px-4 py-1" style={mobileMinimalCardSurface()}>
              <If when={!isDirectSession()}>
                <View class="py-3">
                  <AppSwitch
                    accessibilityLabel="迁入后立即启动验证"
                    label="目标 PC 导入候选后立即验证"
                    checked={runVerify()}
                    disabled={submitting()}
                    onChange={e=>runVerify.set(e.checked)}/>
                </View>
              </If>
              <If when={selectedPaired()}>
                <View class={isDirectSession()?'py-3':'border-t border-border/50 py-3'}>
                  <AppSwitch
                    accessibilityLabel="迁移后自动切换至目标 PC"
                    label="迁移后自动切换到目标 PC 并打开会话"
                    checked={autoSwitch()}
                    disabled={submitting()}
                    onChange={e=>autoSwitch.set(e.checked)}/>
                </View>
              </If>
            </View>
          </If>

          <If when={sheetError()}>
            {msg=><View class={`${layoutSpace.rowPad} flex-row items-center ${layoutSpace.inlineGap}`} style={mobileMinimalCardSurface({tone:'danger',radius:16})}>
              <StatusDot tone="danger"/>
              <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>{msg()}</Text>
            </View>}
          </If>

          <If when={submitting()}>
            <View class="px-4 py-2" style={mobileMinimalCardSurface()}>
              <MobileActivity label={activeMode()==='handoff'?'正在同步会话和改动':'正在发送候选补丁'}
                description={activeMode()==='handoff'?'迁移完成后，当前 PC 上的会话将变为只读。':'投递完成后，会话仍留在当前 PC。'}/>
            </View>
          </If>
        </View>
      </AppScroll>
    </View>
  </AppSheet>;
}
