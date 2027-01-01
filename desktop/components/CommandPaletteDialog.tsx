import {cleanup,computed,keymap,platform,reduceMotion,signal,Text,View,windowSize} from 'nsh';
import type {CommandItem} from 'nsh/base';
import {
  AppDialog,AppTab,AppTabs,Command,EmptyState,Glyph,IconButton,Spinner,StatusDot,
  captionClass,color,createDelayedReveal,createRetainedOpen,dialogStyles,focusRingClass,layoutSpace,space,tabular,textScale,typeClass,
  type CommandRef,type SemanticTone,type StatusDotProps,type SymbolName
} from '../../shared/ui';
import {createMachineSearch,isRequirementActive,repoBasename,searchSnapshotSessions,type RepoStore,type SessionSearchMatchSource} from '../store/repoStore';
import type {PeerStore} from '../store/peerStore';
import {desktopSearchSources,HighlightedText,reqStatusTone,searchFeedback,searchMatchSourceMeta,SearchNotice,SearchScopeTabs} from './RepoSidebar';
import {requirementActivity} from './inspectorShared';

export {searchSnapshotSessions};
export {searchMachine,type MachineSearch,type SearchWork} from '../store/repoStore';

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

function CommandPaletteContent(p:{
  open:()=>boolean;
  onClose:()=>void;
  repo:()=>RepoStore;
  peerStore?:PeerStore;
  actions:()=>PaletteAction[];
  paletteWidth:()=>number;
  topOffset:()=>number;
}){
  const query=signal('');
  const category=signal<PaletteCategory>('all');
  let cmdRef:CommandRef|undefined;

  cleanup(()=>{cmdRef=undefined;});

  const tokens=computed(()=>query().trim().toLowerCase().split(/\s+/).filter(Boolean));

  const ps=p.peerStore;
  const federated=()=>!!ps?.federated();
  const allPcs=signal(false);
  const sources=computed(()=>desktopSearchSources(p.repo(),ps,allPcs()));
  const limit=()=>category()==='all' && !tokens().length?8:40;
  const search=createMachineSearch(()=>{
    if(!p.open() || (category()!=='all' && category()!=='sessions'))return [];
    ps?.snapshotVersion();
    return sources();
  },tokens,limit,()=>ps?.snapshotStore()??null);
  const feedback=searchFeedback(search);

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

    const machines=search.machines();
    if(machines.length){
      const found=machines.flatMap(({result},machine)=>(result?.hits??[]).map(hit=>({hit,machine})));
      found.sort((a,b)=>a.hit.score-b.hit.score || a.hit.rank-b.hit.rank || a.machine-b.machine || a.hit.order-b.hit.order);
      for(const {hit,machine} of found.slice(0,limit())){
        const src=sources()[machine];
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

    return {items,meta,searching:search.searching()};
  });

  const showScope=()=>federated() && category()!=='actions';
  const listHeight=()=>Math.min(420,Math.max(88,windowSize().height-p.topOffset()-160-(showScope()?36:0)-(feedback().message?48:0)));
  const showSearchingSpinner=createDelayedReveal(()=>built().searching);

  function handleSelect(id:string){
    if(!p.open())return;
    built().meta.get(id)?.run();
  }

  return <Command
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
          header={<If when={showScope()}>
            <View class="px-5 pt-2">
              <SearchScopeTabs all={allPcs} select={value=>{allPcs.set(value);cmdRef?.focus();}}/>
            </View>
          </If>}
          searchPrefix={<Glyph name="search" size={16} tone="muted"/>}
          searchSuffix={<If when={showSearchingSpinner() || !!query()}>
            <View class="flex-row items-center gap-1">
              <If when={showSearchingSpinner()}>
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
            <Text class={captionClass}>{g.heading}</Text>
          </View>}
          empty={<If when={!feedback().failure}>
            <EmptyState title={feedback().limited?'已查范围内无匹配':'无匹配结果'} description="换个关键词或切换底部分类"
              actionLabel={query()?'清空搜索':undefined}
              onAction={query()?()=>{query.set('');cmdRef?.focus();}:undefined}/>
          </If>}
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
                        class={`shrink-0 px-1 rounded-md ${src().bg}`}>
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
          footer={<View class="px-5 py-2 border-t border-border/70">
            <SearchNotice message={feedback().message} busy={built().searching} retry={search.retry}/>
            <View class="flex-row flex-wrap items-center justify-between gap-2">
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
              <If when={p.paletteWidth()>=Math.round(460*textScale())}>
                <Text class={`${captionClass} shrink-0`}>
                  Enter 打开  Esc 关闭
                </Text>
              </If>
            </View>
          </View>}/>;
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
  const paletteWidth=()=>Math.min(600,Math.max(340,p.width()-space.gutter));

  return <AppDialog open={p.open()} testID="command-palette-dialog"
    accessibilityLabel="搜索与命令"
    align="top"
    topOffset={topOffset()}
    padding={space.lg}
    closeOnEscape
    closeOnBackdropPress
    onOpenChange={e=>{if(!e.open)p.onClose();}}
    onClose={retained.onClose}
    cardStyle={{
      width:paletteWidth(),
      maxHeight:Math.max(280,windowSize().height-topOffset()-40),
      overflow:'hidden',
      flexDirection:'column'
    }}>
    <Each of={retained.visible()?[openGen()]:[]} key={g=>g}>
      {()=><CommandPaletteContent
        open={p.open}
        onClose={p.onClose}
        repo={p.repo}
        peerStore={p.peerStore}
        actions={p.actions}
        paletteWidth={paletteWidth}
        topOffset={topOffset}/>}
    </Each>
  </AppDialog>;
}
