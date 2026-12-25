import {Animated,cleanup,computed,createAnimatedValue,effect,keymap,platform,reduceMotion,signal,Text,View,windowSize,type CompositeAnimation,type Signal} from 'nsh';
import {matchRanges} from './matchRanges';
import {Dialog,type CommandItem} from 'nsh/base';
import {
  AppTab,AppTabs,Command,Glyph,IconButton,Spinner,StatusDot,
  captionClass,color,createRetainedOpen,dialogBackdropClass,dialogStyles,dialogSurface,focusRingClass,layoutSpace,space,spring,tabular,typeClass,
  type CommandRef,type SemanticTone,type StatusDotProps,type SymbolName
} from '../../shared/ui';
import {
  getNativeTextEngine,
  type NativeFederationSnapshotStore,
  type NativeSnapshotSessionRepoInput
} from '../../shared/nativeEngines';
import {isRequirementActive,repoBasename,type RepoSnapshot,type RepoStore,type SessionSearchHit,type SessionSearchMatchSource,type SessionSearchQuery} from '../store/repoStore';
import type {PeerStore} from '../store/peerStore';
import {reqStatusTone,requirementInlineStatus,searchMatchSourceMeta} from './RepoSidebar';
import {requirementActivity} from './inspectorShared';

export type PaletteCategory='all'|'sessions'|'actions'|'repos';

export interface PaletteAction{
  id:string;
  label:string;
  description:string;
  icon:SymbolName;
  shortcut?:string;
  keywords?:string[];
  disabled?:boolean;
  run:()=>void;
}

type PaletteEntryMeta={
  kind:'action'|'session'|'repo';
  title:string;
  subtitle:string;
  icon?:SymbolName;
  tone?:SemanticTone;
  activity?:StatusDotProps['activity'];
  matchSource?:SessionSearchMatchSource;
  badge?:string;
  shortcut?:string;
  run:()=>void;
};

function matchesAllTokens(haystack:string,tokens:string[]):boolean{
  if(!tokens.length)return true;
  const lower=haystack.toLowerCase();
  return tokens.every(tok=>lower.includes(tok));
}

function splitHighlight(text:string,tokens:string[]):Array<{text:string;hit:boolean}>{
  if(!text || !tokens.length)return [{text,hit:false}];
  const out:Array<{text:string;hit:boolean}>=[];
  let cursor=0;
  for(const {start:s,end:e} of matchRanges(text,tokens)){
    if(s>cursor)out.push({text:text.slice(cursor,s),hit:false});
    out.push({text:text.slice(s,e),hit:true});
    cursor=e;
  }
  if(cursor<text.length)out.push({text:text.slice(cursor),hit:false});
  return out;
}

function HighlightedText(p:{text:string;tokens:string[];class:string;hitClass?:string;style?:Record<string,unknown>}){
  const parts=()=>splitHighlight(p.text,p.tokens);
  return <Text class={p.class} style={p.style}>
    <Each of={parts()} key="index">
      {part=><If when={part().hit} else={part().text}>
        <Text class={p.hitClass??'font-bold text-foreground'}>{part().text}</Text>
      </If>}
    </Each>
  </Text>;
}

export function searchSnapshotSessions(snaps:Record<string,RepoSnapshot>,query:SessionSearchQuery):SessionSearchHit[]{
  const {roots,pcName,tokens,limit}=query;
  if(!roots.length)return [];
  const native=getNativeTextEngine();
  if(!native)throw new Error('TextEngine 原生模块未注册');
  const seenRoots=new Set<string>();
  const entries:NativeSnapshotSessionRepoInput[]=[];
  for(const {root,branch} of roots){
    if(seenRoots.has(root))continue;
    seenRoots.add(root);
    const snap=snaps[root];
    if(!snap)continue;
    entries.push({root,branch,requirements:snap.requirements,messages:snap.messages});
  }
  if(!entries.length)return [];
  return native.searchSnapshotSessions(entries,pcName,tokens,limit);
}

function sameSearchData(a:RepoSnapshot|undefined,b:RepoSnapshot|undefined){
  if(a===b)return true;
  if(!a || !b)return false;
  if(a.seq!==b.seq || a.stateHash!==b.stateHash)return false;
  if(a.requirements!==b.requirements && (a.requirements.length!==b.requirements.length || !a.requirements.every((r,i)=>{
    const s=b.requirements[i];
    return r===s || (r.id===s.id && r.goal===s.goal && r.state===s.state && requirementInlineStatus(r)===requirementInlineStatus(s));
  })))return false;
  return a.messages===b.messages || (a.messages.length===b.messages.length && a.messages.every((m,i)=>{
    const n=b.messages[i];
    return m===n || (m.requirement===n.requirement && m.content===n.content);
  }));
}

export type SearchWork={controller:AbortController;hits:Signal<SessionSearchHit[]|undefined>};
export type MachineSearch={
  src:{pcId:string;pcName:string;store:RepoStore};snaps:Record<string,RepoSnapshot>;offline:boolean;
  params:SessionSearchQuery;work:SearchWork;getFederationStore?:()=>NativeFederationSnapshotStore|null;
};

function searchOfflineMachine(
  src:{pcId:string;store:RepoStore},
  snaps:Record<string,RepoSnapshot>,
  params:SessionSearchQuery,
  getFederationStore?:()=>NativeFederationSnapshotStore|null
):SessionSearchHit[]{
  const nativeStore=getFederationStore?.()??(typeof src.store.snapshotStore==='function'?src.store.snapshotStore():null);
  if(nativeStore){
    try{
      return nativeStore.searchMachine(src.pcId,params.roots,params.pcName,params.tokens,params.limit);
    }catch{
      // Native handle was disposed concurrently before fallback completed; fall back to JS snapshots.
    }
  }
  return searchSnapshotSessions(snaps,params);
}

export async function searchMachine({src,snaps,offline,params,work,getFederationStore}:MachineSearch){
  const abort=work.controller.signal;
  let rows:SessionSearchHit[];
  if(!params.roots.length)rows=[];
  else if((offline && !src.store.mobile) || typeof src.store.searchSessions!=='function')rows=searchOfflineMachine(src,snaps,params,getFederationStore);
  else{
    try{rows=await src.store.searchSessions(params,abort);}
    catch{
      if(abort.aborted)return;
      rows=searchOfflineMachine(src,snaps,params,getFederationStore);
    }
  }
  if(!abort.aborted)work.hits.set(rows);
}

function CommandPaletteContent(p:{
  open:()=>boolean;
  onClose:()=>void;
  repo:()=>RepoStore;
  peerStore?:PeerStore;
  actions:()=>PaletteAction[];
  width:()=>number;
  topOffset:()=>number;
}){
  const query=signal('');
  const category=signal<PaletteCategory>('all');
  const opacity=createAnimatedValue(1);
  const lift=createAnimatedValue(0);
  const scale=createAnimatedValue(1);
  let cmdRef:CommandRef|undefined;

  let animDirty=false;
  let dialogDisposed=false;
  cleanup(()=>{dialogDisposed=true;cmdRef=undefined;});

  effect(()=>{
    if(!p.open())return;
    if(reduceMotion()){
      if(animDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || dialogDisposed)return;
          animDirty=false;
          opacity.set(1);lift.set(0);scale.set(1);
        });
        return ()=>{active=false;};
      }
      return;
    }
    let active=true;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || dialogDisposed)return;
      animDirty=true;
      opacity.set(0);lift.set(10);scale.set(0.97);
      anim=Animated.parallel([
        Animated.timing(opacity,{toValue:1,duration:150,easing:'easeOut'}),
        Animated.spring(lift,{toValue:0,...spring.snappy}),
        Animated.spring(scale,{toValue:1,...spring.snappy})
      ]);
      void anim.start();
    });
    return ()=>{active=false;anim?.stop();};
  });

  const tokens=computed(()=>query().trim().toLowerCase().split(/\s+/).filter(Boolean));

  const ps=p.peerStore;
  const federated=()=>!!ps?.federated();
  type SearchSource={pcId:string;pcName:string;store:RepoStore};
  const sources=computed<SearchSource[]>(()=>
    federated() && ps
      ? [{pcId:'local',pcName:'本机',store:ps.localRepo},
          ...ps.peers().map(peer=>({pcId:peer.pcId,pcName:peer.name,store:ps.getStore(peer.pcId)}))]
      : [{pcId:'local',pcName:'',store:p.repo()}]
  );

  type MachineSearchSpec={
    src:SearchSource;
    snaps:Record<string,RepoSnapshot>;
    offline:boolean;
    params:SessionSearchQuery;
    token:number;
  };
  let nextSpecToken=0;
  type SearchState={limit:number;machines:MachineSearchSpec[]}|null;
  const search=computed<SearchState>((previous:SearchState|undefined)=>{
    if(!p.open())return null;
    const cat=category();
    if(cat!=='all' && cat!=='sessions')return null;
    ps?.snapshotVersion();
    const toks=tokens();
    const limit=cat==='all' && !toks.length?8:40;
    const prior=new Map(previous?.machines.map(m=>[m.src.pcId,m]));
    const machines=sources().map(src=>{
      const snaps=src.store.snapshots();
      const roots=src.store.repos().map(root=>({root,branch:snaps[root]?.repo.branch??''}));
      const offline=src.store.disconnected();
      const prev=prior.get(src.pcId);
      const reuse=prev && prev.src.store===src.store && prev.src.pcName===src.pcName && prev.offline===offline
        && prev.params.limit===limit && prev.params.tokens.length===toks.length && toks.every((t,i)=>t===prev.params.tokens[i])
        && prev.params.roots.length===roots.length && roots.every(({root,branch},i)=>
          root===prev.params.roots[i].root && branch===prev.params.roots[i].branch && sameSearchData(prev.snaps[root],snaps[root]));
      const token=reuse?prev.token:++nextSpecToken;
      return {src,snaps,offline,params:{roots,pcName:src.pcName,tokens:toks,limit},token};
    });
    return {limit,machines};
  });
  const machineHits=signal<Map<number,SessionSearchHit[]|undefined>>(new Map());
  let active=new Map<number,AbortController>();
  let searchDisposed=false;
  let searchSyncSeq=0;
  effect(()=>{
    const machines=p.open()?(search()?.machines??[]):[];
    if(!machines.length && !active.size)return;
    const seq=++searchSyncSeq;
    queueMicrotask(()=>{
      if(searchDisposed || seq!==searchSyncSeq)return;
      const nextTokens=new Set(machines.map(m=>m.token));
      const removed:number[]=[];
      for(const [token,controller] of active){
        if(!nextTokens.has(token)){
          controller.abort();
          active.delete(token);
          removed.push(token);
        }
      }
      const added:MachineSearchSpec[]=[];
      for(const machine of machines){
        if(!active.has(machine.token))added.push(machine);
      }
      if(removed.length || added.length){
        machineHits.update(prev=>{
          const next=new Map(prev);
          for(const token of removed)next.delete(token);
          for(const machine of added)next.set(machine.token,undefined);
          return next;
        });
      }
      for(const machine of added){
        const controller=new AbortController();
        active.set(machine.token,controller);
        const token=machine.token;
        const hitsProxy={
          set:(rows:SessionSearchHit[]|undefined)=>{
            if(searchDisposed || controller.signal.aborted || active.get(token)!==controller)return;
            machineHits.update(prev=>new Map(prev).set(token,rows));
          }
        } as Signal<SessionSearchHit[]|undefined>;
        void searchMachine({
          src:machine.src,
          snaps:machine.snaps,
          offline:machine.offline,
          params:machine.params,
          work:{controller,hits:hitsProxy},
          getFederationStore:()=>ps?.snapshotStore()??null
        });
      }
    });
  });
  cleanup(()=>{searchDisposed=true;searchSyncSeq++;for(const controller of active.values())controller.abort();active.clear();});

  type BuiltPalette={items:CommandItem[];meta:Map<string,PaletteEntryMeta>;searching:boolean};
  const emptyBuilt:BuiltPalette={items:[],meta:new Map(),searching:false};
  const built=computed<BuiltPalette>((previous:BuiltPalette|undefined)=>{
    if(!p.open())return previous??emptyBuilt;
    const cat=category();
    const toks=tokens();
    const items:CommandItem[]=[];
    const meta=new Map<string,PaletteEntryMeta>();

    // 1. Actions
    if(cat==='all' || cat==='actions'){
      for(const act of p.actions()){
        if(act.disabled)continue;
        const hay=[act.label,act.description,...(act.keywords??[])].join(' ');
        if(!matchesAllTokens(hay,toks))continue;
        const id='act:'+act.id;
        items.push({id,label:act.label,group:'操作',shortcut:act.shortcut});
        meta.set(id,{
          kind:'action',
          title:act.label,
          subtitle:act.description,
          icon:act.icon,
          shortcut:act.shortcut,
          run:()=>{p.onClose();act.run();}
        });
      }
    }

    const current=search();
    const hitsMap=machineHits();
    if(current){
      const found=current.machines.flatMap(({token},machine)=>(hitsMap.get(token)??[]).map(hit=>({hit,machine})));
      found.sort((a,b)=>a.hit.score-b.hit.score || a.hit.rank-b.hit.rank || a.machine-b.machine || a.hit.order-b.hit.order);
      for(const {hit,machine} of found.slice(0,current.limit)){
        const {src}=current.machines[machine];
        const id='req:'+src.pcId+'\0'+hit.root+'\0'+hit.id;
        const repo=repoBasename(hit.root);
        items.push({id,label:hit.title,group:'会话'});
        meta.set(id,{
          kind:'session',title:hit.title,subtitle:hit.subtitle,tone:reqStatusTone(hit.state),activity:requirementActivity(hit.state),
          matchSource:hit.matchSource,
          badge:federated() && src.pcName?src.pcName+' / '+repo:repo,
          run:()=>{
            const terms=platform.desktop?tokens():undefined;
            p.onClose();
            if(federated() && ps)void ps.selectMachineRequirement(src.pcId,hit.root,hit.id,terms);
            else void src.store.selectRequirement(hit.root,hit.id,terms);
          }
        });
      }
    }

    // 3. Repos
    if(cat==='all' || cat==='repos'){
      const summaryByKey=new Map(
        (ps?ps.repoSummaries():[]).map(item=>[item.pcId+'\0'+item.root,item] as const)
      );
      for(const src of sources()){
        const snaps=src.store.snapshots();
        for(const root of src.store.repos()){
          const summary=summaryByKey.get(src.pcId+'\0'+root)??src.store.repoSummary?.(root);
          const rName=summary?.repoName || repoBasename(root);
          const snap=snaps[root];
          const branch=summary?.branch || snap?.repo?.branch || '';
          const hay=[rName,root,branch,src.pcName].join(' ');
          if(!matchesAllTokens(hay,toks))continue;
          const reqCount=summary?.requirementCount??snap?.requirements.length??0;
          const activeCount=summary?.activeCount??(snap?.requirements??[]).filter(req=>isRequirementActive(req.state)).length;
          const subtitle=[branch,root].filter(Boolean).join(' · ');
          const badge=activeCount>0?activeCount+' 进行中':reqCount>0?reqCount+' 个会话':'新建会话';
          const id='repo:'+src.pcId+'\0'+root;
          items.push({id,label:rName,group:'仓库'});
          meta.set(id,{
            kind:'repo',
            title:federated() && src.pcName?rName+' ('+src.pcName+')':rName,
            subtitle,
            icon:'folder',
            badge,
            run:()=>{
              p.onClose();
              const latest=summary?.latestRequirementId??snap?.requirements.at(-1)?.id??'';
              if(federated() && ps){
                if(latest)void ps.selectMachineRequirement(src.pcId,root,latest);
                else void ps.startMachineNewRequirement(src.pcId,root);
              }else{
                if(latest)void src.store.selectRequirement(root,latest);
                else void src.store.startNewRequirement(root);
              }
            }
          });
        }
      }
    }

    const searching=current?.machines.some(({token})=>hitsMap.get(token)===undefined)??false;
    return {items,meta,searching};
  });

  const paletteWidth=()=>Math.min(600,Math.max(340,p.width()-space.gutter));
  const listHeight=()=>Math.min(420,Math.max(160,windowSize().height-p.topOffset()-160));

  function handleSelect(id:string){
    if(!p.open())return;
    built().meta.get(id)?.run();
  }

  return <View testID="command-palette-dialog" class="overflow-hidden"
    style={{
      ...dialogSurface(),
      width:paletteWidth(),
      maxHeight:Math.max(280,windowSize().height-p.topOffset()-40),
      flexDirection:'column',
      ...(reduceMotion()?{}:{opacity,transform:[{translateY:lift},{scale}]})
    }}>
        <Command
          ref={ref=>{cmdRef=ref;}}
          accessibilityLabel="搜索会话、消息、公告板、记忆或命令"
          searchAccessibilityLabel="搜索会话、消息、公告板、记忆或命令"
          placeholder="搜索会话、消息、公告板、记忆或命令"
          searchable
          filterable={false}
          loading={built().searching}
          autoFocus
          separator={false}
          query={query()}
          onQueryChange={e=>query.set(e.query)}
          onCancel={p.onClose}
          onSelect={e=>handleSelect(e.id)}
          items={built().items}
          class="flex-1"
          style={{minHeight:0,flexDirection:'column'}}
          searchBarClass="flex-row items-center gap-2 px-5 py-3 min-h-[52px]"
          searchPrefix={<Glyph name="search" size={16} tone="muted"/>}
          searchSuffix={<If when={built().searching || !!query()}>
            <View class="flex-row items-center gap-1">
              <If when={built().searching}>
                <Spinner size={14} tone="muted"/>
              </If>
              <If when={!!query()}>
                <IconButton size="sm" icon="close" label="清空搜索" onPress={()=>{query.set('');cmdRef?.focus();}}/>
              </If>
            </View>
          </If>}
          searchClass="flex-1 bg-transparent text-foreground placeholder:text-muted-foreground"
          searchStyle={{...dialogStyles.title,placeholderColor:color.muted}}
          listClass="px-2 pb-2"
          listStyle={platform.desktop?{height:listHeight()}:{maxHeight:listHeight()}}
          itemClass={`group ${layoutSpace.rowPad} rounded-lg hover:bg-muted/75 focus:bg-accent active:bg-accent`+(reduceMotion()?'':' transition')+' '+focusRingClass}
          renderGroup={g=><View class="px-3 pt-3 pb-1">
            <Text class={captionClass} style={dialogStyles.description}>{g.heading}</Text>
          </View>}
          empty={<View class="py-10 px-4 items-center gap-2">
            <Text class="text-foreground" style={dialogStyles.label}>无匹配结果</Text>
            <Text class={captionClass} style={dialogStyles.description}>换个关键词或切换底部分类</Text>
          </View>}
          renderItem={entry=>{
            const info=()=>built().meta.get(entry.id);
            const sourceBadge=()=>searchMatchSourceMeta(info()?.matchSource);
            const shortcutText=()=>entry.shortcutLabel || (info()?.shortcut?keymap.label(info()!.shortcut!):'');
            return <If when={info()}>{item=><View class="flex-row items-center gap-3" style={{minWidth:0}}>
              <View class="w-5 items-center justify-center shrink-0">
                <If when={item().kind==='session'} else={
                  <Glyph name={item().icon??'search'} size={15} tone="muted"/>
                }>
                  <StatusDot tone={item().tone??'muted'} activity={item().activity}/>
                </If>
              </View>
              <View class="flex-1 gap-1" style={{minWidth:0}}>
                <HighlightedText
                  text={item().title}
                  tokens={tokens()}
                  class="text-foreground"
                  style={{...dialogStyles.label,numberOfLines:1,textOverflow:'ellipsis'}}/>
                <If when={!!sourceBadge() || !!item().subtitle}>
                  <View class="flex-row items-center gap-1" style={{minWidth:0}}>
                    <If when={sourceBadge()}>
                      {src=><View testID={'palette-match-source-'+item().matchSource}
                        class={`shrink-0 px-1 rounded ${src().bg}`}>
                        <Text class={`${typeClass.micro} font-medium ${src().text}`}>{src().label}</Text>
                      </View>}
                    </If>
                    <If when={!!item().subtitle}>
                      <HighlightedText
                        text={item().subtitle}
                        tokens={tokens()}
                        class={`flex-1 ${captionClass}`}
                        hitClass="font-semibold text-foreground"
                        style={{...dialogStyles.description,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}/>
                    </If>
                  </View>
                </If>
              </View>
              <View class="flex-row items-center gap-2 shrink-0">
                <If when={!!item().badge}>
                  <Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,maxWidth:140,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {item().badge}
                  </Text>
                </If>
                <If when={!!shortcutText()}>
                  <View class="px-2 rounded-full bg-secondary">
                    <Text class={`${typeClass.micro} font-medium text-muted-foreground`} style={tabular}>
                      {shortcutText()}
                    </Text>
                  </View>
                </If>
              </View>
            </View>}</If>;
          }}
          footer={<View class="flex-row items-center justify-between gap-2 px-5 py-2 border-t border-border/70">
            <AppTabs variant="segmented" compact orientation="horizontal" accessibilityLabel="结果分类">
              <AppTab testID="palette-cat-all" label="全部" accessibilityLabel="筛选 全部"
                selected={category()==='all'} onPress={()=>category.set('all')}/>
              <AppTab testID="palette-cat-sessions" label="会话" accessibilityLabel="筛选 会话"
                selected={category()==='sessions'} onPress={()=>category.set('sessions')}/>
              <AppTab testID="palette-cat-actions" label="操作" accessibilityLabel="筛选 操作"
                selected={category()==='actions'} onPress={()=>category.set('actions')}/>
              <AppTab testID="palette-cat-repos" label="仓库" accessibilityLabel="筛选 仓库"
                selected={category()==='repos'} onPress={()=>category.set('repos')}/>
            </AppTabs>
            <If when={paletteWidth()>=460}>
              <Text class={captionClass} style={dialogStyles.description}>
                Enter 打开  Esc 关闭
              </Text>
            </If>
          </View>}/>
  </View>;
}

export function CommandPaletteDialog(p:{
  open:()=>boolean;
  onClose:()=>void;
  repo:()=>RepoStore;
  peerStore?:PeerStore;
  actions:()=>PaletteAction[];
  width:()=>number;
}){
  const retained=createRetainedOpen(p.open);
  let wasOpen=false;
  const openGen=computed<number>((prev:number|undefined)=>{
    const cur=prev??0;
    const isOpen=p.open();
    const reopened=isOpen && !wasOpen;
    wasOpen=isOpen;
    return reopened?cur+1:cur;
  });
  const topOffset=()=>Math.min(96,Math.max(44,Math.round(windowSize().height*0.11)));

  return <Dialog open={p.open()} animation={reduceMotion()?'none':'fade'} closeOnEscape closeOnBackdropPress
    accessibilityLabel="搜索与命令"
    onOpenChange={e=>{if(!e.open)p.onClose();}}
    onClose={retained.onClose}
    backdropClass={dialogBackdropClass}
    style={{
      width:'100%',height:'100%',
      alignItems:'center',justifyContent:'flex-start',
      pointerEvents:'box-none',
      paddingTop:topOffset(),
      paddingBottom:space.xxl,
      paddingLeft:space.lg,
      paddingRight:space.lg
    }}>
    <Each of={retained.visible()?[openGen()]:[]} key={g=>g}>
      {()=><CommandPaletteContent
        open={p.open}
        onClose={p.onClose}
        repo={p.repo}
        peerStore={p.peerStore}
        actions={p.actions}
        width={p.width}
        topOffset={topOffset}/>}
    </Each>
  </Dialog>;
}
