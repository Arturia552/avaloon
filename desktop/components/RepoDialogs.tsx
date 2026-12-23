import {linkedSignal,Text,View} from 'nsh';
import {Action,AppDialog,AppInput,AppProgress,AppScroll,AppSwitch,IconButton,RadioGroup,RadioOption,captionClass,chatType,dialogStyles,layoutSpace,space,typeClass,typeScale} from '../../shared/ui';
import {repoBasename,type RepoStore} from '../store/repoStore';
import type {PeerStore} from '../store/peerStore';

/** Modal dialogs for adding local repositories, managing worktrees, and handing off sessions across peers. */
export function RepoDialogs(p:{repo:RepoStore;peerStore?:PeerStore;width:()=>number;compact:()=>boolean}){
  const r=p.repo;
  const local=!r.mobile && !r.isRemotePeer;
  const ps=p.peerStore;
  const handoff=()=>ps?.handoffDialog()??null;
  const canVerify=()=>{
    const dlg=handoff();
    return dlg?.mode==='transfer' && !ps?.getStore(dlg.sourcePcId).snapshots()[dlg.root]?.requirements.find(req=>req.id===dlg.requirement)?.readOnly;
  };
  const handoffTargets=()=>ps && handoff()?ps.handoffTargetsFor(handoff()!.sourcePcId):[];
  const targetPc=linkedSignal(()=>{
    const dlg=handoff();
    if(!dlg)return '';
    const list=ps?ps.handoffTargetsFor(dlg.sourcePcId):[];
    return list[0]?.pcId??'';
  });
  const remoteRoot=linkedSignal(()=>{void handoff();return '';});
  const runVerify=linkedSignal(()=>{void handoff();return false;});
  const workspacesSnap=()=>r.workspacesRepo()?r.snapshots()[r.workspacesRepo()]??null:null;
  const workspacesMeta=()=>r.repoFor(r.workspacesRepo());
  const idleSpacesCount=()=>(workspacesSnap()?.spaces??[]).filter(s=>!!s.idle && !s.active).length;
  const dialogWidth=(max:number)=>Math.min(max,Math.max(300,p.width()-space.gutter));
  const workspaceCardClass=`rounded-[10px] border border-border bg-card ${layoutSpace.cardPadDesktop} gap-2`;

  return <>
    <AppDialog open={r.addRepoOpen()} testID="add-repo-dialog" accessibilityLabel="添加本地仓库" padding={p.compact()?space.lg:space.xxl}
      closeOnEscape={!r.addRepoLoading()} closeOnBackdropPress={!r.addRepoLoading()}
      onOpenChange={e=>{if(!e.open && !r.addRepoLoading())r.setAddRepoOpen(false);}}
      cardStyle={{width:dialogWidth(480),...dialogStyles.form}}>
      <If when={r.addRepoOpen()}>
        <>
          <View class="flex-row items-center justify-between gap-2">
            <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>添加本地仓库</Text>
            <IconButton size="md" touch={p.compact()} icon="close" label="关闭添加仓库" disabled={r.addRepoLoading()} onPress={()=>r.setAddRepoOpen(false)}/>
          </View>
          <View class="gap-2">
            <Text class="text-foreground" style={dialogStyles.label}>Git 仓库路径</Text>
            <View class="flex-row items-center gap-2">
              <AppInput autoFocus autoCorrect={false} class="flex-1" style={{minWidth:0}} accessibilityLabel="Git 仓库路径" placeholder="例如 D:\projects\my-app"
                submitBehavior="submit" onSubmit={()=>void r.submitAddRepo()}
                value={r.addRepoPath()} onChange={e=>r.setAddRepoPath(e.value)}/>
              <If when={local}>
                <IconButton size="md" touch={p.compact()} icon="folder" label={r.adding()==='pick'?'正在选择目录':'选择目录并添加仓库'}
                  busy={r.adding()==='pick'} disabled={r.addRepoLoading()} onPress={()=>void r.pickAndOpenRepo()}/>
              </If>
            </View>
          </View>
          <If when={r.addRepoError()}>
            {err=><Text class="text-destructive" style={{...typeScale.label,fontWeight:400}}>{err()}</Text>}
          </If>
          <View style={dialogStyles.actions}>
            <Action variant="ghost" label="取消" disabled={r.addRepoLoading()} onPress={()=>r.setAddRepoOpen(false)}/>
            <Action variant="primary" label="添加仓库" disabled={r.addRepoLoading() || !r.addRepoPath().trim()}
              busy={r.adding()==='open'} busyLabel="正在添加仓库" onPress={()=>void r.submitAddRepo()}/>
          </View>
        </>
      </If>
    </AppDialog>

    <AppDialog open={!!r.workspacesRepo()} testID="repo-workspaces-dialog" accessibilityLabel="工作区管理" padding={p.compact()?space.lg:space.xxl}
      onOpenChange={e=>{if(!e.open)r.closeWorkspaces();}}
      cardStyle={{width:dialogWidth(560),maxHeight:'80%',overflow:'hidden',flexDirection:'column'}}>
      <If when={!!r.workspacesRepo()}>
        <>
          <View class="py-3" style={dialogStyles.header}>
            <View class="flex-1 gap-1" style={{minWidth:0}}>
              <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>
                {repoBasename(r.workspacesRepo())+' · 工作区管理'}
              </Text>
              <Text class={captionClass} style={{...dialogStyles.description,numberOfLines:1,textOverflow:'ellipsis'}}>
                {r.workspacesRepo()}
              </Text>
            </View>
            <If when={local}>
              <IconButton size="md" touch={p.compact()} icon="folder" disabled={r.readOnly()} busy={r.actionBusy('reveal',r.workspacesRepo(),'')}
                label="打开仓库目录" onPress={()=>void r.reveal()}/>
            </If>
            <IconButton size="md" touch={p.compact()} icon="close" label="关闭工作区管理" onPress={r.closeWorkspaces}/>
          </View>
          <AppScroll style={{flexShrink:1}}>
            <View class="pb-5" style={dialogStyles.body}>
              <If when={workspacesSnap()}><View class={workspaceCardClass}>
                <View class="flex-row flex-wrap items-center justify-between gap-2">
                  <View class="gap-1">
                    <Text class="text-foreground" style={chatType.role}>
                      {(workspacesMeta()?.branch || '游离 HEAD')+' · '+(workspacesMeta()?.head?.slice(0,12) || '尚无提交')}
                    </Text>
                    <Text class={captionClass}>
                      {workspacesMeta()?.changes.length?workspacesMeta()!.changes.length+' 项本地改动':'工作区干净'}
                    </Text>
                  </View>
                  <If when={idleSpacesCount()>0}>
                    <Action size="sm" variant="ghost" busy={r.actionBusy('prune-worktrees',r.workspacesRepo(),'')} busyLabel="清理中" label={'清理闲置 ('+idleSpacesCount()+')'} disabled={r.readOnly()}
                      onPress={()=>void r.pruneWorktrees(r.workspacesRepo())}/>
                  </If>
                </View>
              </View></If>
              <If when={r.repoLoading(r.workspacesRepo())}><AppProgress class="w-full" indeterminate accessibilityLabel="正在读取工作区"/></If>
              <If when={!!r.workspacesError()}>
                <Text class="text-destructive" style={{...typeScale.label,fontWeight:400}}>{r.workspacesError()}</Text>
              </If>
              <If when={!!workspacesSnap() && !workspacesSnap()?.spaces.length}>
                <Text class={captionClass}>暂无隔离工作区</Text>
              </If>
              <If when={!!workspacesSnap()?.spaces.length}>
                <Text class={captionClass}>删除或清理工作区后，未提交的改动无法恢复。</Text>
              </If>
              <Each of={workspacesSnap()?.spaces??[]} key={ws=>ws.id}>{ws=>
                <View class={workspaceCardClass}>
                  <View class="flex-row items-center justify-between gap-2">
                    <Text class={`flex-1 ${typeClass.label} text-foreground`} style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                      {(ws().goal?ws().goal+' · ':'')+ws().status}
                    </Text>
                    <Text class={captionClass}>{ws().active?'运行中':ws().idle?'闲置':'待审查合并'}</Text>
                  </View>
                  <Text class={captionClass}>{ws().dir}</Text>
                  <View class="flex-row flex-wrap items-center gap-2">
                    <If when={local}>
                      <IconButton size="sm" touch={p.compact()} icon="folder" disabled={r.readOnly()} busy={r.actionBusy('reveal',r.workspacesRepo(),ws().id)}
                        label={r.actionBusy('reveal',r.workspacesRepo(),ws().id)?'正在打开目录':'打开工作区目录'} onPress={()=>void r.reveal(ws().id)}/>
                    </If>
                    <Action size="sm" variant="danger-text" busy={r.actionBusy('remove-worktree',r.workspacesRepo(),ws().id)} busyLabel="删除中" label="删除工作区" hint={ws().active?'运行中，无法删除':undefined} disabled={!!ws().active || r.readOnly()}
                      onPress={()=>void r.removeWorktree(r.workspacesRepo(),ws().id)}/>
                  </View>
                </View>
              }</Each>
            </View>
          </AppScroll>
        </>
      </If>
    </AppDialog>

    <AppDialog open={!!handoff()} testID="peer-handoff-dialog"
      accessibilityLabel={handoff()?.mode==='patch'?'仅投递补丁':'迁移会话'}
      padding={p.compact()?space.lg:space.xxl}
      closeOnEscape={!ps?.handoffBusy()} closeOnBackdropPress={!ps?.handoffBusy()}
      onOpenChange={e=>{if(!e.open)ps?.closeHandoffDialog();}}
      cardStyle={{width:dialogWidth(480),...dialogStyles.form}}>
      <If when={handoff()}>
        {dlg=><>
          <View class="flex-row items-center justify-between gap-2">
            <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>
              {dlg().mode==='patch'?'仅投递补丁':'迁移会话'}
            </Text>
            <IconButton size="md" touch={p.compact()} icon="close" label={dlg().mode==='patch'?'关闭投递补丁':'关闭迁移会话'} disabled={ps?.handoffBusy()} onPress={()=>ps?.closeHandoffDialog()}/>
          </View>
          <Text class={captionClass} style={dialogStyles.description}>
            {dlg().mode==='patch'
              ? '候选补丁将应用到目标 PC 的工作区。原 PC 上的会话仍可编辑。'
              : '会话、对话历史和代码改动将迁至目标 PC。原 PC 上的会话将转为只读。'}
          </Text>
          <View class="gap-2">
            <Text class="text-foreground" style={dialogStyles.label}>目标 PC</Text>
            <If when={handoffTargets().length>0} else={<Text class={captionClass} style={dialogStyles.description}>暂无在线的自有 PC。请在「设置 - 远程访问」配对并保持目标 PC 在线。</Text>}>
              <RadioGroup accessibilityLabel="目标 PC" class="gap-2">
                <Each of={handoffTargets()} key={item=>item.pcId}>
                  {item=><RadioOption
                    checked={targetPc()===item().pcId}
                    label={item().name+' ('+(item().linkMode==='direct'?'直连':'中继')+')'}
                    onSelect={()=>targetPc.set(item().pcId)}/>}
                </Each>
              </RadioGroup>
            </If>
          </View>
          <View class="gap-2">
            <Text class="text-foreground" style={dialogStyles.label}>目标仓库路径（可选）</Text>
            <AppInput autoCorrect={false} accessibilityLabel="目标仓库路径" placeholder="留空自动匹配同一仓库"
              value={remoteRoot()} onChange={e=>remoteRoot.set(e.value)}/>
          </View>
          <If when={canVerify()}>
            <View class={`rounded-[10px] border border-border bg-card ${layoutSpace.rowPad}`}>
              <AppSwitch accessibilityLabel="迁移后立即在目标 PC 验证候选" checked={runVerify()} onChange={e=>runVerify.set(e.checked)}>
                <Text class="flex-1 text-foreground" style={{...dialogStyles.label,minWidth:0}}>迁移后立即在目标 PC 验证候选</Text>
              </AppSwitch>
            </View>
          </If>
          <If when={ps?.handoffError()}>
            {err=><Text class="text-destructive" style={{...typeScale.label,fontWeight:400}}>{err()}</Text>}
          </If>
          <View style={dialogStyles.actions}>
            <Action variant="ghost" label="取消" disabled={ps?.handoffBusy()} onPress={()=>ps?.closeHandoffDialog()}/>
            <Action variant="primary"
              label={dlg().mode==='patch'?'投递补丁':'迁移会话'}
              busy={ps?.handoffBusy()}
              busyLabel={dlg().mode==='patch'?'正在投递补丁':'正在迁移会话'}
              disabled={ps?.handoffBusy() || !targetPc()}
              onPress={()=>void ps?.executeHandoff({
                mode:dlg().mode,
                sourcePcId:dlg().sourcePcId,
                root:dlg().root,
                requirement:dlg().requirement,
                candidate:dlg().candidate,
                targetPcId:targetPc(),
                remoteRoot:remoteRoot(),
                runVerify:canVerify() && runVerify()
              })}/>
          </View>
        </>}
      </If>
    </AppDialog>
  </>;
}
