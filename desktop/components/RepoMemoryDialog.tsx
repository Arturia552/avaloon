import {batch,cleanup,Clipboard,computed,effect,linkedSignal,List,localeSettings,platform,signal,Text,untracked,View,type Signal,type ViewStyle} from 'nsh';
import {Button} from 'nsh/base';
import {formatAccessError} from '../../shared/request';
import {
  Action,AppDialog,AppInput,AppScroll,AppSelect,AppSheet,AppSwitch,AppTab,AppTabs,
  EmptyState,Glyph,IconButton,SkeletonBlock,StatusDot,Toolbar,
  captionClass,chatType,codeFont,color,controlMetrics,createDelayedReveal,createRetainedValue,dialogStyles,focusRingClass,
  formatMessageTime,hapticImpact,hapticSelection,layoutSpace,mobileControlMetrics,mobileMinimalCardSurface,mobileTouchSize,
  pressScale,pressTransition,pushToast,space,tabular,textScale,typeClass,typeScale
} from '../../shared/ui';
import {ReportBody} from '../WorkbenchUI';
import {AttachmentPreviewDialog,type OpenPreviewFn,type PreviewImage,type PreviewRequest} from './AttachmentPreviewDialog';
import {
  MAX_MEMORY_BODY_CHARS,MAX_MEMORY_TITLE_CHARS,REPO_MEMORY_CATEGORIES,REPO_MEMORY_KINDS,
  REPO_MEMORY_TABS,boardPostKindToMemoryKind,createRepoMemoryStore,deriveMemoryTitleFromBoardPost,
  exportScopeForMemoryTab,formatMemoryTagsInput,parseMemoryTagsInput,repoMemoryAuthorLabel,
  repoMemoryKindLabel,repoMemoryKindTone,repoMemoryStatusLabel,repoMemoryStatusTone,
  type RepoMemory,type RepoMemoryKind,type RepoMemoryTab
} from '../store/repoMemoryStore';
import {repoBasename,type BoardPost,type RepoStore} from '../store/repoStore';

export type RepoMemoryPromotePayload={
  requirement:string;
  post:BoardPost;
  authorName?:string;
};

export type RepoMemoryDialogRequest={
  root:string;
  initialTab?:RepoMemoryTab;
  promotePost?:RepoMemoryPromotePayload;
  highlightMemoryId?:string;
};

export type RepoMemorySourceTarget={
  root:string;
  sessionId:string;
  postId?:number;
};

type MemoryEditorState=
  | {mode:'create'}
  | {mode:'edit';memory:RepoMemory}
  | {mode:'supersede';target:RepoMemory}
  | {mode:'promote';payload:RepoMemoryPromotePayload};

const MEMORY_KIND_ITEMS:readonly {value:RepoMemoryKind;title:string}[]=
  REPO_MEMORY_KINDS.map(value=>({value,title:repoMemoryKindLabel(value)}));

function kindBadgeClasses(kind:RepoMemoryKind):{bg:string;text:string}{
  switch(repoMemoryKindTone(kind)){
    case 'lead':return {bg:'bg-lead-avatar',text:'text-lead-ink'};
    case 'primary':return {bg:'bg-action-soft',text:'text-action-soft-foreground'};
    case 'warning':return {bg:'bg-warning/15',text:'text-warning'};
    case 'success':return {bg:'bg-success/12',text:'text-success'};
    default:return {bg:'bg-muted/80',text:'text-muted-foreground'};
  }
}

function statusBadgeClasses(status:RepoMemory['status']):{bg:string;text:string}{
  switch(repoMemoryStatusTone(status)){
    case 'warning':return {bg:'bg-warning/15',text:'text-warning'};
    case 'success':return {bg:'bg-success/12',text:'text-success'};
    default:return {bg:'bg-muted/85',text:'text-muted-foreground'};
  }
}

const cardClass=(compact:boolean,extra='')=>compact
  ? `${layoutSpace.cardPadMobile}${extra?' '+extra:''}`
  : `${layoutSpace.cardPadDesktop} rounded-[10px] border border-border bg-card${extra?' '+extra:''}`;

const cardStyle=(compact:boolean,extra?:ViewStyle):ViewStyle|undefined=>compact
  ? (extra?{...mobileMinimalCardSurface(),...extra}:mobileMinimalCardSurface())
  : extra;

const nestedItemClass=(compact:boolean,extra='')=>compact
  ? `${layoutSpace.rowPad}${extra?' '+extra:''}`
  : `${layoutSpace.rowPad} rounded-lg bg-sidebar/55 border border-border/70${extra?' '+extra:''}`;

const nestedItemStyle=(compact:boolean):ViewStyle|undefined=>compact
  ? mobileMinimalCardSurface({tone:'muted',radius:14})
  : undefined;

const EMPTY_MEMORIES:RepoMemory[]=[];

function RepoMemoryLoadingSkeleton(p:{compact:()=>boolean}){
  return <View testID="repo-memory-loading-skeleton" accessibilityLabel="正在读取仓库记忆" accessibilityLiveRegion="polite"
    class={p.compact()?layoutSpace.sectionGapMobile:'gap-2'} style={{minWidth:0}}>
    <Each of={[0,1,2]} key="index">{item=><View class={cardClass(p.compact(),'gap-2')} style={cardStyle(p.compact())}>
      <View class="flex-row items-center justify-between gap-2">
        <View class="flex-row items-center gap-1">
          <SkeletonBlock width={44} height={18}/>
          <If when={item()===0}><SkeletonBlock width={36} height={18}/></If>
        </View>
        <SkeletonBlock width={48} height={14}/>
      </View>
      <SkeletonBlock width={item()===1?'56%':'68%'} height={18}/>
      <View class="gap-1">
        <SkeletonBlock width="100%" height={14}/>
        <SkeletonBlock width={item()===2?'74%':'86%'} height={14}/>
      </View>
      <View class="flex-row items-center gap-2 pt-1">
        <SkeletonBlock width={68} height={14}/>
        <SkeletonBlock width={116} height={18}/>
      </View>
    </View>}</Each>
  </View>;
}

function RepoMemoryDialogContent(p:{
  retainedRequest:()=>RepoMemoryDialogRequest;
  liveRequest:()=>RepoMemoryDialogRequest|null;
  repo:()=>RepoStore;
  compact:()=>boolean;
  onPreview?:OpenPreviewFn;
  onOpenSource?:(target:RepoMemorySourceTarget)=>void;
  onMutated?:(root:string)=>void;
  onClose:()=>void;
  saving:Signal<boolean>;
}){
  const isOpen=()=>Boolean(p.liveRequest());
  const isTouch=()=>p.repo().mobile || !platform.desktop;
  const displayRoot=()=>p.retainedRequest().root;
  const timeZone=computed(()=>localeSettings().timeZone);
  const initialReq=untracked(p.liveRequest)??untracked(p.retainedRequest);

  const store=createRepoMemoryStore({
    request:()=>p.repo().request,
    root:displayRoot,
    scopeKey:()=>{
      const root=displayRoot();
      if(!root)return '';
      return `${p.repo().peerId || 'local'}\0${root}`;
    },
    open:isOpen,
    readOnly:()=>p.repo().readOnly(),
    offline:()=>p.repo().disconnected(),
    notify:pushToast,
    onMutated:p.onMutated
  });

  store.tab.set(initialReq.initialTab??'active');

  const editor=signal<MemoryEditorState|null>(null);
  const formKind=signal<RepoMemoryKind>('convention');
  const formTitle=signal('');
  const formBody=signal('');
  const formTags=signal('');
  const formPinned=signal(false);
  const formError=signal('');
  const pendingHighlightId=signal(initialReq.highlightMemoryId?.trim()??'');
  const highlightedMemoryId=signal('');
  const savingAction=signal<''|'save'|'save-and-accept'>('');
  const savingEditor=()=>!!savingAction();
  const isMutating=computed(()=>
    savingEditor()
    || store.creating()
    || store.promoting()
    || store.items().some(item=>store.isItemBusy(item.id))
  );

  let lastReq:RepoMemoryDialogRequest|null=initialReq;
  let highlightSawLoading=false;
  let disposed=false;
  effect(()=>{
    const next=isMutating();
    if(untracked(p.saving)!==next)p.saving.set(next);
  });
  cleanup(()=>{
    disposed=true;
    if(untracked(p.saving))p.saving.set(false);
  });

  function handleClose(){
    if(!isMutating())p.onClose();
  }

  function applyPromoteEditor(payload:RepoMemoryPromotePayload){
    batch(()=>{
      editor.set({mode:'promote',payload});
      formKind.set(boardPostKindToMemoryKind(payload.post.kind));
      formTitle.set(deriveMemoryTitleFromBoardPost(payload.post));
      formBody.set(payload.post.body);
      formTags.set('');
      formPinned.set(Boolean(payload.post.pinned));
      formError.set('');
    });
  }

  if(initialReq.promotePost)applyPromoteEditor(initialReq.promotePost);

  function openCreateEditor(){
    hapticSelection();
    batch(()=>{
      editor.set({mode:'create'});
      formKind.set('convention');
      formTitle.set('');
      formBody.set('');
      formTags.set('');
      formPinned.set(false);
      formError.set('');
    });
  }

  function openEditEditor(memory:RepoMemory){
    hapticSelection();
    batch(()=>{
      editor.set({mode:'edit',memory});
      formKind.set(memory.kind);
      formTitle.set(memory.title);
      formBody.set(memory.body);
      formTags.set(formatMemoryTagsInput(memory.tags));
      formPinned.set(memory.pinned);
      formError.set('');
    });
  }

  function openSupersedeEditor(target:RepoMemory){
    hapticSelection();
    batch(()=>{
      editor.set({mode:'supersede',target});
      formKind.set(target.kind);
      formTitle.set(target.title);
      formBody.set(target.body);
      formTags.set(formatMemoryTagsInput(target.tags));
      formPinned.set(target.pinned);
      formError.set('');
    });
  }

  function closeEditor(){
    batch(()=>{
      editor.set(null);
      formError.set('');
    });
  }

  effect(()=>{
    const req=p.liveRequest();
    if(req===lastReq)return;
    lastReq=req;
    if(!req)return;
    queueMicrotask(()=>{
      if(disposed || untracked(p.liveRequest)!==req)return;
      highlightSawLoading=false;
      batch(()=>{
        store.tab.set(req.initialTab??'active');
        pendingHighlightId.set(req.highlightMemoryId?.trim()??'');
        highlightedMemoryId.set('');
      });
      if(req.promotePost){
        applyPromoteEditor(req.promotePost);
      }else{
        closeEditor();
      }
    });
  });

  // Locate and focus a requested memory entry once the list finishes loading.
  effect(()=>{
    const targetId=pendingHighlightId();
    if(!targetId){
      highlightSawLoading=false;
      return;
    }
    const isLoading=store.loading();
    if(isLoading){
      highlightSawLoading=true;
      return;
    }
    const map=store.memoryById();
    const found=map.get(targetId);
    if(found){
      untracked(()=>{
        highlightSawLoading=false;
        pendingHighlightId.set('');
        batch(()=>{
          store.tab.set(found.status==='active'?'active':found.status==='proposed'?'proposed':'archived');
          store.category.set('all');
          store.pinnedOnly.set(false);
          store.search.set(found.title);
          highlightedMemoryId.set(found.id);
        });
      });
      return;
    }
    if(highlightSawLoading || map.size>0 || Boolean(store.error())){
      untracked(()=>{
        highlightSawLoading=false;
        pendingHighlightId.set('');
      });
    }
  });

  function resolveSessionTitle(sessionId:string):string{
    const root=displayRoot();
    if(!root || !sessionId)return '';
    const found=p.repo().snapshots()[root]?.requirements.find(item=>item.id===sessionId);
    return found?.goal?.trim() || '';
  }

  async function submitEditor(acceptAfterEdit=false){
    const current=editor();
    if(!current || savingEditor() || !store.canMutate())return;
    const title=formTitle().replace(/\s+/g,' ').trim();
    const body=formBody().trim();
    if(!title){
      formError.set('请输入仓库记忆标题');
      return;
    }
    if(Array.from(title).length>MAX_MEMORY_TITLE_CHARS){
      formError.set(`标题不能超过 ${MAX_MEMORY_TITLE_CHARS} 个字符`);
      return;
    }
    if(!body){
      formError.set('请输入仓库记忆内容');
      return;
    }
    if(Array.from(body).length>MAX_MEMORY_BODY_CHARS){
      formError.set(`内容不能超过 ${MAX_MEMORY_BODY_CHARS} 个字符`);
      return;
    }
    const kind=formKind();
    const tags=parseMemoryTagsInput(formTags());
    const pinned=formPinned();

    formError.set('');
    savingAction.set(acceptAfterEdit?'save-and-accept':'save');
    try{
      if(current.mode==='create'){
        const created=await store.createMemory({kind,title,body,tags,pinned,status:'active'});
        if(created){
          hapticImpact('light');
          batch(()=>{
            closeEditor();
            store.tab.set('active');
          });
        }
      }else if(current.mode==='edit'){
        const allowPin=current.memory.status==='active';
        const updated=await store.updateMemory(current.memory.id,{
          kind,
          title,
          body,
          tags,
          ...(allowPin?{pinned}:{})
        });
        if(updated){
          if(acceptAfterEdit && current.memory.status==='proposed'){
            const accepted=await store.acceptProposal(current.memory.id);
            if(accepted){
              if(pinned)await store.setPinned(current.memory.id,true);
              hapticImpact('light');
              batch(()=>{
                closeEditor();
                store.tab.set('active');
              });
              return;
            }
          }
          hapticImpact('light');
          closeEditor();
        }
      }else if(current.mode==='supersede'){
        const outcome=await store.supersedeMemory(current.target.id,{
          kind,title,body,tags,pinned
        });
        if(outcome){
          hapticImpact('light');
          batch(()=>{
            closeEditor();
            store.tab.set('active');
          });
        }
      }else{
        const promoted=await store.promoteBoardPost({
          requirement:current.payload.requirement,
          postId:current.payload.post.id,
          kind,
          title,
          body,
          tags,
          pinned,
          status:'active'
        });
        if(promoted){
          hapticImpact('light');
          batch(()=>{
            closeEditor();
            store.tab.set('active');
          });
        }
      }
    }finally{
      if(!disposed)savingAction.set('');
    }
  }

  async function copyMarkdown(){
    if(store.exporting())return;
    const scope=exportScopeForMemoryTab(store.tab());
    const md=await store.exportMarkdown(scope);
    if(md===null)return;
    try{
      await Clipboard.writeText(md);
      hapticImpact('light');
      const scopeLabel=scope==='active_only'?'生效中':scope==='active_and_proposed'?'生效中与待审':'全部';
      pushToast(`已复制${scopeLabel}仓库记忆 Markdown`,'success');
    }catch(err){
      pushToast('复制仓库记忆失败: '+formatAccessError(err),'danger');
    }
  }

  function exportHint():string{
    const scope=exportScopeForMemoryTab(store.tab());
    if(scope==='active_only')return '复制生效中仓库记忆为 Markdown';
    if(scope==='active_and_proposed')return '复制生效中与待审核提议为 Markdown';
    return '复制全部仓库记忆（含归档与已替代）为 Markdown';
  }

  function jumpToRelatedMemory(target:RepoMemory){
    hapticSelection();
    batch(()=>{
      store.tab.set(target.status==='active'?'active':target.status==='proposed'?'proposed':'archived');
      store.category.set('all');
      store.pinnedOnly.set(false);
      store.search.set(target.title);
    });
  }

  const headerSubtitle=computed(()=>{
    const root=displayRoot();
    const name=root?repoBasename(root):'仓库';
    const parts=[name,`${store.activeCount()} 条生效`];
    if(store.pendingCount()>0)parts.push(`${store.pendingCount()} 条待审`);
    return parts.join(' · ');
  });

  function renderEditorCard(edAcc:()=>MemoryEditorState){
    const titleText=()=>{
      const cur=edAcc();
      if(cur.mode==='create')return '新建仓库记忆';
      if(cur.mode==='edit')return '编辑仓库记忆';
      if(cur.mode==='supersede')return '替代旧记忆';
      return `沉淀公告板 #${cur.payload.post.id} 为记忆`;
    };
    const submitLabel=()=>{
      const cur=edAcc();
      if(cur.mode==='create')return '保存记忆';
      if(cur.mode==='edit')return '保存修改';
      if(cur.mode==='supersede')return '确认替代';
      return '沉淀为记忆';
    };
    const supersedeTarget=()=>{
      const cur=edAcc();
      return cur.mode==='supersede'?cur.target:null;
    };
    const promotePayload=()=>{
      const cur=edAcc();
      return cur.mode==='promote'?cur.payload:null;
    };
    const canTogglePin=()=>{
      const cur=edAcc();
      if(cur.mode==='edit')return cur.memory.status==='active' || cur.memory.status==='proposed';
      return true;
    };
    const showSaveAndAccept=()=>{
      const cur=edAcc();
      return cur.mode==='edit' && cur.memory.status==='proposed';
    };
    const busy=()=>savingEditor() || store.creating() || store.promoting();
    const saveOnlyBusy=()=>savingAction()==='save';
    const primarySubmitBusy=()=>showSaveAndAccept()
      ? savingAction()==='save-and-accept'
      : busy();

    return <View testID="repo-memory-editor" class={cardClass(p.compact(),layoutSpace.cardGap)} style={cardStyle(p.compact())}>
      <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
        <Text role="header" accessibilityLevel={3} class={`${typeClass.heading} text-foreground flex-1`}
          style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
          {titleText()}
        </Text>
        <Action variant="ghost" size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()} label="返回列表" disabled={busy()} onPress={closeEditor}/>
      </View>

      <If when={supersedeTarget()}>
        {target=><View class={nestedItemClass(p.compact(),'gap-1')} style={nestedItemStyle(p.compact())}>
          <Text class={`${typeClass.caption} font-medium text-foreground`}>
            {'将替代: '+target().title}
          </Text>
          <Text class={captionClass}>
            保存后旧条目自动标记为「已替代」并取消置顶，新条目继承来源并立即生效。
          </Text>
        </View>}
      </If>

      <If when={promotePayload()}>
        {payload=><View class={p.compact()?`${layoutSpace.rowPad} gap-1`:`rounded-lg bg-action-soft/55 border border-border/70 ${layoutSpace.rowPad} gap-1`}
          style={nestedItemStyle(p.compact())}>
          <Text class={`${typeClass.caption} font-medium text-foreground`} style={tabular}>
            {(()=>{
              const item=payload();
              const sessionTitle=resolveSessionTitle(item.requirement);
              const author=item.authorName?` · ${item.authorName}`:'';
              return `来源: ${sessionTitle || item.requirement} · 公告板 #${item.post.id}${author}`;
            })()}
          </Text>
          <Text class={captionClass}>
            可调整分类、标题、内容与标签后沉淀为当前仓库的长期记忆。
          </Text>
        </View>}
      </If>

      <View class="gap-2">
        <View class="flex-row flex-wrap items-center gap-3">
          <View class="gap-1">
            <Text class="text-foreground" style={dialogStyles.label}>记忆分类</Text>
            <AppSelect compact accessibilityLabel="记忆分类"
              disabled={busy()}
              items={[...MEMORY_KIND_ITEMS]}
              value={formKind()}
              minWidth={144}
              onChange={e=>{
                const val=String(e.value??'convention') as RepoMemoryKind;
                formKind.set(val);
              }}/>
          </View>
          <View class="flex-1 gap-1" style={{minWidth:180}}>
            <Text class="text-foreground" style={dialogStyles.label}>标签（可选，逗号或空格分隔）</Text>
            <AppInput autoCorrect={false} spellCheck={false} accessibilityLabel="记忆标签" placeholder="例如 sqlite, api, mobile"
              readonly={busy()}
              value={formTags()} onChange={e=>formTags.set(e.value)}/>
          </View>
        </View>

        <View class="gap-1">
          <Text class="text-foreground" style={dialogStyles.label}>标题</Text>
          <AppInput accessibilityLabel="记忆标题" placeholder="简明总结规则、架构约束或避坑结论"
            readonly={busy()}
            value={formTitle()} onChange={e=>formTitle.set(e.value)}/>
        </View>

        <View class="gap-1">
          <Text class="text-foreground" style={dialogStyles.label}>内容（支持 Markdown）</Text>
          <AppInput multiline accessibilityLabel="记忆内容" placeholder="记录背景、约束条件、示例与注意事项…"
            readonly={busy()}
            value={formBody()} onChange={e=>formBody.set(e.value)}
            style={{minHeight:132,maxHeight:260}}/>
        </View>

        <If when={canTogglePin()}>
          <View class={nestedItemClass(p.compact())} style={nestedItemStyle(p.compact())}>
            <AppSwitch accessibilityLabel="置顶记忆" checked={formPinned()} disabled={busy()} onChange={e=>formPinned.set(e.checked)}>
              <View class="flex-1 gap-1" style={{minWidth:0}}>
                <Text class={`${typeClass.label} text-foreground`}>置顶为高优先级记忆</Text>
                <Text class={captionClass}>置顶的生效记忆会自动注入子任务执行上下文</Text>
              </View>
            </AppSwitch>
          </View>
        </If>
      </View>

      <If when={!!formError()}>
        <Text testID="repo-memory-form-error" accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>
          {formError()}
        </Text>
      </If>

      <View style={dialogStyles.actions}>
        <Action variant="ghost" size={isTouch()?'md':'sm'} touch={isTouch()} label="取消" disabled={busy()} onPress={closeEditor}/>
        <If when={showSaveAndAccept()}>
          <Action variant="secondary" size={isTouch()?'md':'sm'} touch={isTouch()} label="仅保存修改"
            busy={saveOnlyBusy()} busyLabel="保存中" disabled={busy() || !store.canMutate()}
            onPress={()=>void submitEditor(false)}/>
        </If>
        <Action variant="primary" size={isTouch()?'md':'sm'} touch={isTouch()}
          label={showSaveAndAccept()?'保存并采纳':submitLabel()}
          busy={primarySubmitBusy()} busyLabel="保存中"
          disabled={busy() || !store.canMutate()}
          onPress={()=>void submitEditor(showSaveAndAccept())}/>
      </View>
    </View>;
  }

  function renderMemoryCard(memAcc:()=>RepoMemory){
    const mem=memAcc;
    const kindStyle=computed(()=>kindBadgeClasses(mem().kind));
    const statusStyle=computed(()=>statusBadgeClasses(mem().status));
    const busy=computed(()=>store.isItemBusy(mem().id));
    const busyAct=computed(()=>store.itemBusyAction(mem().id));
    const timeText=computed(()=>{
      const ts=mem().updatedAt || mem().createdAt;
      return ts>0?formatMessageTime(ts,undefined,timeZone()):'';
    });
    const sessionId=()=>mem().sourceSessionId??'';
    const sessionTitle=computed(()=>sessionId()?resolveSessionTitle(sessionId()):'');
    const prevMemory=computed(()=>{
      const supId=mem().supersedesId;
      return supId?store.memoryById().get(supId):undefined;
    });
    const replacedBy=computed(()=>store.supersededByMap().get(mem().id));
    const isProposed=()=>mem().status==='proposed';
    const isActive=()=>mem().status==='active';
    const isArchivedOrRejected=()=>mem().status==='archived' || mem().status==='rejected';
    const isSuperseded=()=>mem().status==='superseded';
    const isHighlighted=()=>highlightedMemoryId()===mem().id;

    const surfaceStyle=():ViewStyle|undefined=>{
      if(p.compact()){
        return mobileMinimalCardSurface({tone:isSuperseded() || isArchivedOrRejected()?'muted':'default'});
      }
      if(isHighlighted())return {borderWidth:1.5,borderColor:color.tintAccentBorder};
      if(isProposed())return {borderWidth:1,borderColor:color.tintWarningBorder};
      return undefined;
    };

    const cardCls=()=>{
      if(p.compact())return `${layoutSpace.cardPadMobile} gap-2`+(isSuperseded()?' opacity-75':'');
      if(isProposed())return `${layoutSpace.cardPadDesktop} gap-2 rounded-[10px] bg-warning/[0.06]`;
      if(isSuperseded() || isArchivedOrRejected()){
        return `${layoutSpace.cardPadDesktop} gap-2 rounded-[10px] bg-sidebar/55 border border-border/70 opacity-85`;
      }
      return `${layoutSpace.cardPadDesktop} gap-2 rounded-[10px] bg-card border border-border`;
    };

    const touchTarget=mobileTouchSize();
    const chipMinH=touchTarget?32:22;
    const chipHitSlop=touchTarget
      ? {top:Math.ceil((touchTarget-chipMinH)/2),bottom:Math.ceil((touchTarget-chipMinH)/2),left:4,right:4}
      : undefined;

    return <View testID={'repo-memory-card-'+mem().id} class={cardCls()} style={{minWidth:0,...(surfaceStyle()??{})}}>
      <View class="flex-row items-start justify-between gap-2" style={{minWidth:0}}>
        <View class="flex-1 flex-row flex-wrap items-center gap-1" style={{minWidth:0}}>
          <View class={`shrink-0 px-2 py-0.5 rounded-md ${kindStyle().bg}`}>
            <Text class={`${typeClass.micro} font-medium ${kindStyle().text}`}>
              {repoMemoryKindLabel(mem().kind)}
            </Text>
          </View>
          <If when={mem().pinned}>
            <View class="shrink-0 px-2 py-0.5 rounded-md bg-action-soft">
              <Text class={`${typeClass.micro} font-semibold text-action-soft-foreground`}>置顶</Text>
            </View>
          </If>
          <If when={!isActive()}>
            <View class={`shrink-0 px-2 py-0.5 rounded-md ${statusStyle().bg}`}>
              <Text class={`${typeClass.micro} font-medium ${statusStyle().text}`}>
                {repoMemoryStatusLabel(mem().status)}
              </Text>
            </View>
          </If>
        </View>
        <If when={!!timeText()}>
          <Text class={`shrink-0 ${typeClass.micro} text-muted-foreground`} style={tabular}>
            {timeText()}
          </Text>
        </If>
      </View>

      <Text class="text-foreground" style={{...chatType.role,userSelect:'text'}}>
        {mem().title}
      </Text>

      <View style={{minWidth:0}}>
        <ReportBody body={mem().body} small repo={p.repo()} repoRoot={displayRoot()} onPreview={p.onPreview} onAfterNavigate={handleClose}/>
      </View>

      <If when={mem().tags.length>0}>
        <View class={'flex-row flex-wrap items-center '+(touchTarget?'gap-2':'gap-1')} style={{minWidth:0}}>
          <Each of={mem().tags} key={(t,idx)=>t+':'+idx}>{tag=><Button accessibilityLabel={'按标签筛选 #'+tag()}
            hitSlop={chipHitSlop}
            onPress={()=>{hapticSelection();store.search.set('#'+tag());}}
            class={`items-center justify-center px-2 rounded-full bg-secondary/80 hover:bg-muted ${focusRingClass}`}
            activeStyle={pressScale()}
            style={{minHeight:chipMinH,...pressTransition()}}>
            <Text class={`${typeClass.micro} text-muted-foreground`} style={codeFont}>{'#'+tag()}</Text>
          </Button>}</Each>
        </View>
      </If>

      <View class="flex-row flex-wrap items-center gap-2 pt-1" style={{minWidth:0}}>
        <Text class={`${typeClass.micro} text-muted-foreground`}>
          {'来源: '+repoMemoryAuthorLabel(mem())}
        </Text>

        <If when={!!sessionId()}>
          <If when={!!p.onOpenSource} else={
            <View class="px-2 py-0.5 rounded-md bg-muted/75" style={{maxWidth:'100%'}}>
              <Text class={`${typeClass.micro} text-muted-foreground`} style={{...tabular,numberOfLines:1,textOverflow:'ellipsis'}}>
                {mem().sourcePostId!=null
                  ? `${sessionTitle() || sessionId()} · 公告板 #${mem().sourcePostId}`
                  : `会话: ${sessionTitle() || sessionId()}`}
              </Text>
            </View>
          }>
            <Button testID={'repo-memory-source-'+mem().id}
              accessibilityLabel="跳转到记忆来源会话"
              disabled={isMutating()}
              hitSlop={chipHitSlop}
              onPress={()=>{
                if(isMutating())return;
                hapticSelection();
                p.onOpenSource?.({
                  root:displayRoot(),
                  sessionId:sessionId(),
                  ...(mem().sourcePostId!=null?{postId:mem().sourcePostId!}:{})
                });
              }}
              class={`flex-row items-center gap-1 px-2 rounded-md bg-hit/75 hover:bg-hit disabled:opacity-45 ${focusRingClass}`}
              activeStyle={pressScale()}
              style={{maxWidth:'100%',minHeight:chipMinH,...pressTransition()}}>
              <Glyph name={mem().sourcePostId!=null?'chat':'branch'} size={11} tone="link"/>
              <Text class={`${typeClass.micro} font-medium text-link`} style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                {mem().sourcePostId!=null
                  ? `${sessionTitle() || sessionId()} · 公告板 #${mem().sourcePostId}`
                  : `会话: ${sessionTitle() || sessionId()}`}
              </Text>
            </Button>
          </If>
        </If>

        <If when={!!mem().supersedesId}>
          <If when={prevMemory()} else={
            <View class="px-2 py-0.5 rounded-md bg-muted/75">
              <Text class={`${typeClass.micro} text-muted-foreground`} style={codeFont}>
                {'替代自 '+(mem().supersedesId??'')}
              </Text>
            </View>
          }>
            {prev=><Button accessibilityLabel={'查看被替代记忆 '+prev().title}
              hitSlop={chipHitSlop}
              onPress={()=>jumpToRelatedMemory(prev())}
              class={`items-center justify-center px-2 rounded-md bg-muted/75 hover:bg-muted ${focusRingClass}`}
              activeStyle={pressScale()}
              style={{maxWidth:'100%',minHeight:chipMinH,...pressTransition()}}>
              <Text class={`${typeClass.micro} text-muted-foreground`} style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                {'替代自: '+prev().title}
              </Text>
            </Button>}
          </If>
        </If>

        <If when={replacedBy()}>
          {next=><Button accessibilityLabel={'查看替代记忆 '+next().title}
            hitSlop={chipHitSlop}
            onPress={()=>jumpToRelatedMemory(next())}
            class={`items-center justify-center px-2 rounded-md bg-action-soft/80 hover:bg-action-soft ${focusRingClass}`}
            activeStyle={pressScale()}
            style={{maxWidth:'100%',minHeight:chipMinH,...pressTransition()}}>
            <Text class={`${typeClass.micro} font-medium text-action-soft-foreground`} style={{numberOfLines:1,textOverflow:'ellipsis'}}>
              {'已被「'+next().title+'」替代'}
            </Text>
          </Button>}
        </If>
      </View>

      <If when={store.canMutate() && !isSuperseded()}>
        <View class="flex-row flex-wrap items-center justify-between gap-2 pt-2 border-t border-border/50">
          <If when={isProposed()} else={
            <If when={isActive()} else={
              <View class="flex-row flex-wrap items-center gap-2">
                <Action variant="tonal" size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()}
                  label="恢复生效" busy={busyAct()==='restore'} busyLabel="恢复中"
                  disabled={busy() && busyAct()!=='restore'}
                  onPress={()=>void store.restoreMemory(mem().id)}/>
                <Action variant="ghost" size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()}
                  leadingIcon="edit" label="编辑"
                  disabled={busy()}
                  onPress={()=>openEditEditor(mem())}/>
              </View>
            }>
              <View class="flex-row flex-wrap items-center gap-2">
                <Action variant="ghost" size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()}
                  label={mem().pinned?'取消置顶':'置顶'}
                  busy={busyAct()==='pin'} busyLabel={mem().pinned?'取消中':'置顶中'}
                  disabled={busy() && busyAct()!=='pin'}
                  onPress={()=>void store.setPinned(mem().id,!mem().pinned)}/>
                <Action variant="ghost" size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()}
                  leadingIcon="edit" label="编辑"
                  disabled={busy()}
                  onPress={()=>openEditEditor(mem())}/>
                <Action variant="ghost" size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()}
                  leadingIcon="reuse" label="替代"
                  hint="以新版本替代此记忆并保留历史追溯"
                  disabled={busy()}
                  onPress={()=>openSupersedeEditor(mem())}/>
                <Action variant="ghost" size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()}
                  label="归档" busy={busyAct()==='archive'} busyLabel="归档中"
                  disabled={busy() && busyAct()!=='archive'}
                  onPress={()=>void store.archiveMemory(mem().id)}/>
              </View>
            </If>
          }>
            <View class="flex-row flex-wrap items-center gap-2">
              <Action variant="tonal" size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()}
                leadingIcon="check" label="一键采纳"
                busy={busyAct()==='accept'} busyLabel="采纳中"
                disabled={busy() && busyAct()!=='accept'}
                onPress={()=>void store.acceptProposal(mem().id)}/>
              <Action variant="ghost" size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()}
                label="忽略" busy={busyAct()==='reject'} busyLabel="处理中"
                disabled={busy() && busyAct()!=='reject'}
                onPress={()=>void store.rejectProposal(mem().id)}/>
              <Action variant="ghost" size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()}
                leadingIcon="edit" label="编辑"
                disabled={busy()}
                onPress={()=>openEditEditor(mem())}/>
            </View>
          </If>
        </View>
      </If>
    </View>;
  }

  function renderEmptyState(){
    const tab=store.tab();
    const hasFilter=store.category()!=='all' || !!store.search().trim() || (tab==='active' && store.pinnedOnly());
    const title=hasFilter
      ? '当前筛选下暂无记忆'
      : tab==='active'
        ? '暂无生效记忆'
        : tab==='proposed'
          ? '暂无待审核提议'
          : '暂无归档记忆';
    const desc=hasFilter
      ? '调整分类、搜索词或重置筛选查看其他条目。'
      : tab==='active'
        ? '沉淀架构约定、契约与避坑经验，后续会话会自动引用。'
        : tab==='proposed'
          ? '协调员在协作中总结出长期经验后，会提交到这里待审核。'
          : '已归档、替代或忽略的历史条目会保留在此，随时可恢复。';
    const canCreate=!hasFilter && tab==='active' && store.canMutate();

    return <View class={p.compact()?'overflow-hidden':'rounded-[10px] border border-border bg-card'} style={cardStyle(p.compact())}>
      <EmptyState
        testID="repo-memory-empty"
        icon={hasFilter?'search':'skill'}
        title={title}
        description={desc}
        compact={p.compact()}
        actionLabel={hasFilter?'重置筛选':canCreate?'新建仓库记忆':undefined}
        actionVariant={hasFilter?'secondary':'primary'}
        onAction={hasFilter?store.resetFilters:canCreate?openCreateEditor:undefined}/>
    </View>;
  }

  const isInitialLoading=computed(()=>store.loading() && !store.items().length);
  const showInitialSkeleton=createDelayedReveal(isInitialLoading);
  const showListBody=computed(()=>!isInitialLoading() && (!store.error() || store.items().length>0));
  const listItems=computed(()=>showListBody()?store.filteredItems():EMPTY_MEMORIES);

  const renderListHeader=()=>{
    const touchTarget=mobileTouchSize();
    const pillMinH=touchTarget?mobileControlMetrics.md.minHeight:controlMetrics.sm.minHeight;
    const pillHitSlop=touchTarget
      ? {top:Math.ceil((touchTarget-pillMinH)/2),bottom:Math.ceil((touchTarget-pillMinH)/2),left:2,right:2}
      : undefined;
    return <View class={p.compact()?`${layoutSpace.sectionGapMobile} pb-4`:'gap-3 pb-3'} style={{minWidth:0}}>
    <If when={store.offline() || store.readOnly()}>
      <View testID="repo-memory-readonly-banner"
        class={p.compact()
          ? `flex-row items-center gap-2 ${layoutSpace.rowPad}`
          : `flex-row items-center gap-2 ${layoutSpace.rowPad} rounded-[10px] bg-sidebar/70 border border-border/70`}
        style={p.compact()?mobileMinimalCardSurface({tone:'muted',radius:16}):undefined}>
        <View class="shrink-0"><StatusDot tone={store.offline()?'warning':'muted'}/></View>
        <Text class={`flex-1 ${typeClass.caption} text-muted-foreground`} style={{minWidth:0}}>
          {store.offline()?'当前处于离线状态，联网后可查看最新记忆或执行修改。':'当前为只读模式，仅支持浏览与导出仓库记忆。'}
        </Text>
      </View>
    </If>

    <View class="gap-2" style={{minWidth:0}}>
      <View testID="repo-memory-category-bar" class={'flex-row flex-wrap items-center '+(touchTarget?'gap-2':'gap-1')} style={{minWidth:0}}>
        <Each of={REPO_MEMORY_CATEGORIES} key={cat=>cat.value}>{cat=>{
          const active=()=>store.category()===cat().value;
          const count=()=>store.categoryCounts()[cat().value];
          return <Button testID={'repo-memory-cat-'+cat().value}
            accessibilityLabel={`筛选分类 ${cat().label} (${count()})`}
            selected={active()}
            hitSlop={pillHitSlop}
            onPress={()=>{hapticSelection();store.category.set(cat().value);}}
            class={'flex-row items-center gap-1 px-2 rounded-lg border '+focusRingClass}
            classList={{
              'bg-accent border-border/80':active(),
              'bg-muted/60 border-transparent hover:bg-muted':!active()
            }}
            activeStyle={pressScale()}
            style={{minHeight:pillMinH,...pressTransition()}}>
            <Text class={active()?'text-foreground':'text-muted-foreground'}
              style={{...typeScale.caption,fontWeight:active()?600:500}}>
              {cat().label}
            </Text>
            <If when={count()>0}>
              <Text class={`${typeClass.micro} `+(active()?'text-foreground/80':'text-muted-foreground')} style={tabular}>
                {String(count())}
              </Text>
            </If>
          </Button>;
        }}</Each>

        <If when={store.tab()==='active' && store.hasPinnedInActive()}>
          {(()=>{
            const active=()=>store.pinnedOnly();
            return <Action testID="repo-memory-pinned-only"
              size={isTouch()?'md':'sm'}
              compact={!isTouch()}
              touch={isTouch()}
              variant={active()?'tonal':'ghost'}
              leadingIcon={active()?'check':undefined}
              label="仅置顶"
              accessibilityLabel={active()?'取消仅看置顶':'仅看置顶记忆'}
              selected={active()}
              onPress={()=>{hapticSelection();store.pinnedOnly.set(!store.pinnedOnly());}}/>;
          })()}
        </If>
      </View>

      <View class={`flex-row items-center gap-2 px-3 py-1 rounded-lg bg-card border ${p.compact()?'border-input':'border-dialog-field'} focus-within:border-ring`}
        style={{minHeight:isTouch()?(mobileTouchSize()??44):dialogStyles.control.minHeight}}>
        <View class="shrink-0"><Glyph name="search" size={14} tone="muted"/></View>
        <AppInput variant="plain" autoCorrect={false} class={`flex-1 bg-transparent text-foreground ${typeClass.label}`}
          accessibilityLabel="搜索仓库记忆"
          placeholder="搜索标题、内容、#标签或来源…"
          value={store.search()}
          onChange={e=>store.search.set(e.value)}
          style={{minWidth:0}}/>
        <If when={!!store.search()}>
          <IconButton size="sm" compact={!isTouch()} touch={isTouch()} icon="close" label="清空搜索" onPress={()=>store.search.set('')}/>
        </If>
      </View>
    </View>

    <If when={!!store.error() && !store.items().length}>
      <View class={p.compact()?`${layoutSpace.cardPadMobile} gap-2`:`${layoutSpace.cardPadDesktop} rounded-[10px] bg-destructive/10 gap-2`}
        style={p.compact()?mobileMinimalCardSurface({tone:'danger'}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
        <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>{store.error()}</Text>
        <View class="flex-row">
          <Action size={isTouch()?'md':'sm'} centered touch={isTouch()} label="重试" busy={store.refreshing()} busyLabel="正在读取" onPress={()=>void store.refresh()}/>
        </View>
      </View>
    </If>
  </View>;
  };

  const renderListEmpty=()=><>
    <If when={showInitialSkeleton()}>
      <RepoMemoryLoadingSkeleton compact={p.compact}/>
    </If>
    <If when={showListBody()}>
      {renderEmptyState()}
    </If>
  </>;

  return <View testID="repo-memory-dialog" class={p.compact()?'flex-1 flex-col bg-background':'flex-1 flex-col'} style={{minHeight:0}}>
    <If when={p.compact()} else={
      <View class="flex-wrap py-3" style={dialogStyles.header}>
        <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:180}}>
          <Text role="header" accessibilityLevel={2} class="text-foreground"
            style={{...dialogStyles.title,numberOfLines:1,textOverflow:'ellipsis'}}>
            仓库记忆
          </Text>
          <Text class={captionClass} style={{...dialogStyles.description,...tabular,numberOfLines:1,textOverflow:'ellipsis'}}>
            {headerSubtitle()}
          </Text>
        </View>
        <Toolbar axis="horizontal" accessibilityLabel="仓库记忆操作" style={{...dialogStyles.actions,paddingTop:0}}>
          <If when={store.canMutate() && !editor()}>
            <Action variant="primary" size="sm" leadingIcon="plus" label="新建记忆" onPress={openCreateEditor}/>
          </If>
          <IconButton size="sm" icon="copy" busy={store.exporting()} disabled={store.offline() || !displayRoot()}
            label="复制 Markdown" hint={exportHint()} onPress={()=>void copyMarkdown()}/>
          <IconButton size="sm" icon="refresh" busy={store.refreshing()} disabled={store.offline() || !displayRoot()}
            label="刷新仓库记忆" hint="刷新仓库记忆列表" onPress={()=>void store.refresh()}/>
          <IconButton size="sm" icon="close" disabled={isMutating()} label="关闭仓库记忆" onPress={handleClose}/>
        </Toolbar>
      </View>
    }>
      <View class="px-4 pt-3 pb-2">
        <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
          <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0}}>
            <Text role="header" accessibilityLevel={2} class={`${typeClass.title} text-foreground`}
              style={{numberOfLines:1,textOverflow:'ellipsis'}}>
              仓库记忆
            </Text>
            <Text class={captionClass} style={{...tabular,numberOfLines:1,textOverflow:'ellipsis'}}>
              {headerSubtitle()}
            </Text>
          </View>
          <Toolbar axis="horizontal" accessibilityLabel="仓库记忆操作" class="shrink-0 flex-row items-center gap-1">
            <If when={store.canMutate() && !editor()}>
              <IconButton size={isTouch()?'md':'sm'} touch={isTouch()} icon="plus" tone="primary" label="新建记忆" onPress={openCreateEditor}/>
            </If>
            <IconButton size={isTouch()?'md':'sm'} touch={isTouch()} icon="copy" busy={store.exporting()} disabled={store.offline() || !displayRoot()}
              label="复制 Markdown" hint={exportHint()} onPress={()=>void copyMarkdown()}/>
            <IconButton size={isTouch()?'md':'sm'} touch={isTouch()} icon="refresh" busy={store.refreshing()} disabled={store.offline() || !displayRoot()}
              label="刷新仓库记忆" hint="刷新仓库记忆列表" onPress={()=>void store.refresh()}/>
            <IconButton size={isTouch()?'md':'sm'} touch={isTouch()} icon="close" disabled={isMutating()} label="关闭仓库记忆" onPress={handleClose}/>
          </Toolbar>
        </View>
      </View>
    </If>

    <If when={!editor()}>
      <View class={p.compact()?'px-4 pb-2':'pb-2'} style={p.compact()?undefined:dialogStyles.body}>
        <AppTabs variant="segmented" equal={p.compact()} align={p.compact()?'stretch':undefined}
          orientation="horizontal" accessibilityLabel="仓库记忆状态页签">
          <Each of={REPO_MEMORY_TABS} key={t=>t.value}>{t=>{
            const count=()=>store.tabCounts()[t().value];
            const baseLabel=()=>p.compact()?t().compactLabel:t().label;
            const tabLabel=()=>count()>0?`${baseLabel()} (${count()})`:baseLabel();
            const isProposedPending=()=>t().value==='proposed' && count()>0;
            return <AppTab
              testID={'repo-memory-tab-'+t().value}
              label={tabLabel()}
              accessibilityLabel={tabLabel()}
              tabular
              selected={store.tab()===t().value}
              dot={isProposedPending()?'warning':undefined}
              dotActivity={isProposedPending()?'waiting':'static'}
              onPress={()=>{hapticSelection();store.tab.set(t().value);}}/>;
          }}</Each>
        </AppTabs>
      </View>
    </If>

    <If when={editor()} else={
      <List
        testID="repo-memory-list"
        class="flex-1"
        each={listItems()}
        keyExtractor={item=>item.id}
        estimatedItemSize={Math.round(160*textScale())}
        scrollbar={platform.desktop}
        keyboardShouldPersistTaps={p.compact()?'handled':undefined}
        style={{minHeight:0}}
        contentStyle={{
          paddingHorizontal:p.compact()?space.lg:space.xl,
          paddingTop:space.sm,
          paddingBottom:space.xl
        }}
        header={renderListHeader}
        empty={renderListEmpty}>
        {item=><View class={p.compact()?'pb-4':'pb-2'} style={{minWidth:0}}>
          {renderMemoryCard(item)}
        </View>}
      </List>
    }>
      {ed=><AppScroll class="flex-1" style={{minHeight:0}} keyboardShouldPersistTaps={p.compact()?'handled':undefined}>
        <View class={p.compact()?`px-4 pt-2 pb-5 ${layoutSpace.sectionGapMobile}`:'pt-2 pb-5'}
          style={p.compact()?undefined:dialogStyles.body}>
          {renderEditorCard(ed)}
        </View>
      </AppScroll>}
    </If>
  </View>;
}

/** Responsive dialog/sheet for viewing, reviewing, creating, superseding, and exporting repository memories. */
export function RepoMemoryDialog(p:{
  request:()=>RepoMemoryDialogRequest|null;
  repo:()=>RepoStore;
  compact:()=>boolean;
  viewportWidth:()=>number;
  onPreview?:OpenPreviewFn;
  onOpenSource?:(target:RepoMemorySourceTarget)=>void;
  onMutated?:(root:string)=>void;
  onSavingChange?:(saving:boolean)=>void;
  onClose:()=>void;
}){
  const retained=createRetainedValue(p.request);
  const isOpen=()=>Boolean(p.request());
  const mounted=computed(()=>Boolean(retained.value()));
  const saving=linkedSignal(()=>{
    void mounted();
    void p.compact();
    return false;
  });
  const effectiveSaving=computed(()=>isOpen() && saving());
  let lastReportedSaving=false;
  function reportSaving(next:boolean){
    if(next===lastReportedSaving)return;
    lastReportedSaving=next;
    untracked(()=>p.onSavingChange?.(next));
  }
  effect(()=>{
    reportSaving(effectiveSaving());
  });
  cleanup(()=>{
    reportSaving(false);
  });
  const localPreview=linkedSignal<PreviewRequest|null>(()=>{
    void p.request();
    return null;
  });
  const openPreview:OpenPreviewFn=(images:PreviewImage[],initialIndex:number)=>{
    if(p.onPreview){
      p.onPreview(images,initialIndex);
      return;
    }
    if(!images.length)return;
    const clamped=Math.max(0,Math.min(images.length-1,Math.trunc(initialIndex || 0)));
    localPreview.set({images:images.slice(),initialIndex:clamped});
  };
  const closeBlocked=()=>saving() || Boolean(localPreview());
  const cardWidth=()=>Math.min(860,Math.max(320,p.viewportWidth()-40));
  const content=()=><If when={retained.value()}>
    {activeReq=><RepoMemoryDialogContent
      retainedRequest={activeReq}
      liveRequest={p.request}
      repo={p.repo}
      compact={p.compact}
      onPreview={openPreview}
      onOpenSource={p.onOpenSource}
      onMutated={p.onMutated}
      onClose={p.onClose}
      saving={saving}/>}
  </If>;

  return <>
    <If when={p.compact()} else={
      <AppDialog open={isOpen()} testID="repo-memory-modal" accessibilityLabel="仓库记忆" padding={space.xl}
        closeOnEscape={!closeBlocked()} closeOnBackdropPress={!closeBlocked()}
        onOpenChange={e=>{if(!e.open && !closeBlocked())p.onClose();}}
        onClose={retained.clear}
        cardStyle={{width:cardWidth(),maxWidth:'100%',height:'84%',maxHeight:740,overflow:'hidden',flexDirection:'column'}}>
        {content()}
      </AppDialog>
    }>
      <AppSheet side="right" fullScreen surface="canvas" open={isOpen()} accessibilityLabel="仓库记忆"
        closeOnEscape={!closeBlocked()} closeOnBackdropPress={!closeBlocked()}
        onOpenChange={e=>{if(!e.open && !closeBlocked())p.onClose();}}
        onClose={retained.clear}>
        {content()}
      </AppSheet>
    </If>
    <If when={!p.onPreview}>
      <AttachmentPreviewDialog repo={p.repo()} request={localPreview} onClose={()=>localPreview.set(null)}/>
    </If>
  </>;
}
