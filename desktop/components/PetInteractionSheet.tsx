import {Clipboard,computed,platform,signal,Text,untracked,View} from 'nsh';
import {Button} from 'nsh/base';
import {
  PET_NAME_MAX_CHARS,
  petFocusModeLabel,
  type PetFeedKind,
  type PetFocusMode,
  type PetGift,
  type PetGiftKind,
  type PetMood,
  type PetWhisperTurn
} from '../../shared/pet';
import {
  APP_SHEET_DETENTS,
  Action,
  AppInput,
  AppScroll,
  AppSheet,
  AppSheetHeader,
  AppTab,
  AppTabs,
  Glyph,
  IconButton,
  Spinner,
  StatusDot,
  captionClass,
  color,
  focusRingClass,
  hapticImpact,
  hapticSelection,
  layoutSpace,
  mobileMinimalCardSurface,
  pressScale,
  pressTransition,
  pushToast,
  space,
  typeClass,
  typeScale,
  withAlpha
} from '../../shared/ui';
import {PetMiniAvatar} from '../../shared/ui/PetCanvas';
import type {PetDigestCanvasKind,PetInteractionTab,PetStore} from '../store/petStore';

const CLIPBOARD_ERROR_RE=/\b(error|exception|panic|traceback|failed|stack trace|errno|syntaxerror|typeerror|referenceerror)\b|报错|异常|崩溃/i;
const CLIPBOARD_CODE_RE=/\b(function|const|let|var|class|import|export|fn |pub |struct |impl |def |return |async )\b|[{}();]=>/;

function detectClipboardFeedKind(text:string):PetFeedKind{
  if(text.startsWith('diff --git') || text.includes('\n@@ ') || (text.includes('\n+++ ') && text.includes('\n--- '))){
    return 'diff';
  }
  if(CLIPBOARD_ERROR_RE.test(text))return 'error';
  if(text.includes('\n') && CLIPBOARD_CODE_RE.test(text))return 'code';
  if(CLIPBOARD_CODE_RE.test(text))return 'code';
  return 'text';
}

/** Explicitly reads clipboard text on user action and feeds it to the pet. */
export async function feedPetFromClipboard(store:PetStore):Promise<boolean>{
  if(!untracked(store.enabled) || untracked(store.thinking))return false;
  let raw='';
  try{
    raw=await Clipboard.readText();
  }catch{
    pushToast('无法读取系统剪贴板内容','warning');
    return false;
  }
  const content=raw.trim();
  if(!content){
    pushToast('剪贴板暂无可投喂的文本内容','default');
    return false;
  }
  hapticImpact('light');
  await store.feed({kind:detectClipboardFeedKind(content),content});
  return true;
}

export type PetInteractionSheetProps={
  store:PetStore;
  onToggleEscape?:()=>void;
};

const FOCUS_MODES:readonly PetFocusMode[]=['active','edge','hidden'];
const FEED_KINDS:readonly {id:PetFeedKind;label:string}[]=[
  {id:'code',label:'代码'},
  {id:'error',label:'报错'},
  {id:'diff',label:'Diff'},
  {id:'text',label:'想法'}
];

const MOOD_LABELS:Record<PetMood,string>={
  calm:'宁静',
  curious:'好奇',
  playful:'顽皮',
  focused:'专注',
  sleepy:'打盹',
  proud:'得意',
  alert:'警觉',
  grumpy:'炸毛',
  affectionate:'粘人'
};

const GIFT_KIND_LABELS:Record<PetGiftKind,string>={
  todo:'TODO',
  commit:'提交彩蛋',
  hotspot:'热点文件',
  contract:'公告契约',
  memory:'仓库记忆',
  insight:'灵感发现'
};

const ACCESSORY_LABELS:Record<string,string>={
  'aurora-collar':'极光项圈',
  'star-pin':'星核耳饰',
  'code-glasses':'极简圆镜',
  'night-cap':'守夜绒帽',
  'constellation-halo':'星轨光环'
};

function formatTime(ts:number):string{
  if(!ts || !Number.isFinite(ts))return '';
  const d=new Date(ts);
  const hh=String(d.getHours()).padStart(2,'0');
  const mm=String(d.getMinutes()).padStart(2,'0');
  return `${d.getMonth()+1}/${d.getDate()} ${hh}:${mm}`;
}

type GiftTargetPresentation={
  label:string;
  icon:'fileCode'|'panelRight'|'chat'|'skill';
  badge:string;
};

function resolveGiftTarget(gift:PetGift):GiftTargetPresentation|null{
  const targetKind=gift.targetKind??(gift.filePath?'source':null);
  if(targetKind==='source'){
    const path=gift.filePath || gift.targetId || '';
    if(!path)return null;
    return {
      label:'跳转源码',
      icon:'fileCode',
      badge:gift.line?`${path}:${gift.line}`:path
    };
  }
  if(targetKind==='canvas' && gift.targetId){
    return {
      label:'打开画布',
      icon:'panelRight',
      badge:'会话画布'
    };
  }
  if(targetKind==='board' && gift.targetId){
    return {
      label:'查看原帖',
      icon:'chat',
      badge:`公告板 #${gift.targetId}`
    };
  }
  if(targetKind==='memory'){
    return {
      label:'查看记忆',
      icon:'skill',
      badge:'仓库长期记忆'
    };
  }
  return null;
}

/** Shared desktop side sheet / Android bottom AppSheet for Whisper chat, Quick Feed, Gifts, and Living Diary. */
export function PetInteractionSheet(p:PetInteractionSheetProps){
  const whisperText=signal('');
  const feedText=signal('');
  const feedKind=signal<PetFeedKind>('code');
  const renaming=signal(false);
  const renameDraft=signal('');
  const renamingBusy=signal(false);
  const isMobile=!platform.desktop;
  const nonWhisperBubble=computed(()=>{
    const b=p.store.bubble();
    return b && b.kind!=='whisper'?b:null;
  });

  function beginRename(){
    if(p.store.offline())return;
    hapticSelection();
    renameDraft.set(untracked(p.store.profile).name);
    renaming.set(true);
  }

  function cancelRename(){
    renaming.set(false);
  }

  async function submitRename(){
    if(untracked(renamingBusy))return;
    renamingBusy.set(true);
    try{
      const ok=await p.store.renamePet(untracked(renameDraft));
      if(ok)renaming.set(false);
    }finally{
      renamingBusy.set(false);
    }
  }

  async function submitWhisper(){
    const text=whisperText().trim();
    if(!text || p.store.thinking())return;
    hapticSelection();
    whisperText.set('');
    await p.store.whisper(text);
  }

  async function submitFeed(){
    const text=feedText().trim();
    if(!text || p.store.thinking())return;
    hapticImpact('light');
    feedText.set('');
    await p.store.feed({kind:feedKind(),content:text});
  }

  async function exportCanvas(kind:PetDigestCanvasKind){
    hapticSelection();
    const detail=await p.store.exportDigestToCanvas(kind);
    if(detail)p.store.closeInteraction();
  }

  const cardSurfaceClass=()=>isMobile
    ? `${layoutSpace.cardPadMobile} gap-2.5`
    : 'rounded-[10px] border border-border bg-card p-3 gap-2.5';
  const cardSurfaceStyle=()=>isMobile?mobileMinimalCardSurface():undefined;

  function traitBar(label:string,value:()=>number){
    const pct=()=>Math.round(Math.max(0,Math.min(1,value()))*100);
    return <View class="gap-1">
      <View class="flex-row items-center justify-between">
        <Text class={captionClass}>{label}</Text>
        <Text class={`${typeClass.micro} text-muted-foreground`}>{`${pct()}%`}</Text>
      </View>
      <View class="h-1.5 rounded-full bg-muted overflow-hidden">
        <View class="h-full rounded-full" style={{width:`${pct()}%`,backgroundColor:color.brandMint}}/>
      </View>
    </View>;
  }

  function applyWhisperTurnDraft(turn:PetWhisperTurn){
    hapticSelection();
    p.store.applyBubbleDraft({
      id:turn.id,
      text:turn.text,
      mood:turn.mood??'curious',
      kind:'whisper',
      draftSuggestion:turn.draftSuggestion??null,
      quoteRef:turn.quoteRef??null,
      createdAt:turn.createdAt,
      expiresAt:turn.createdAt
    });
    p.store.closeInteraction();
  }

  function renderGiftCard(gift:()=>PetGift){
    const target=()=>resolveGiftTarget(gift());
    const canPromote=()=>{
      const g=gift();
      const targetKind=g.targetKind??(g.filePath?'source':null);
      return g.kind!=='memory' && targetKind!=='memory';
    };
    return <View testID={'pet-gift-'+gift().id} class={cardSurfaceClass()} style={cardSurfaceStyle()}>
      <View class="flex-row items-center justify-between gap-2">
        <View class="flex-row items-center gap-1.5 flex-1" style={{minWidth:0}}>
          <If when={!gift().acked}>
            <StatusDot tone="success"/>
          </If>
          <View class="px-1.5 py-0.5 rounded bg-action-soft shrink-0">
            <Text class={`${typeClass.micro} font-medium text-action-soft-foreground`}>
              {GIFT_KIND_LABELS[gift().kind]??gift().kind}
            </Text>
          </View>
          <Text class={`flex-1 ${typeClass.label} font-semibold text-foreground`}
            style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {gift().title}
          </Text>
        </View>
        <Text class={`${typeClass.micro} text-muted-foreground shrink-0`}>{formatTime(gift().createdAt)}</Text>
      </View>

      <Text class={`${typeClass.caption} text-foreground`}>{gift().note}</Text>

      <If when={target()}>
        {meta=><View class="flex-row items-center gap-1.5 px-2 py-1 rounded bg-muted/60">
          <Glyph name={meta().icon} size={12} tone="link"/>
          <Text class={`flex-1 ${typeClass.micro} text-link`}
            style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {meta().badge}
          </Text>
        </View>}
      </If>

      <View class="flex-row items-center justify-between gap-2 pt-1">
        <IconButton icon="trash" size="sm" compact iconSize={13}
          label="删除纸条"
          disabled={p.store.offline()}
          onPress={()=>{hapticSelection();void p.store.deleteGift(gift().id);}}/>
        <View class="flex-row flex-wrap items-center justify-end gap-1.5">
          <If when={canPromote()}>
            <Action size="sm" variant="ghost" touch={isMobile}
              disabled={p.store.offline() || !p.store.activeRepo()}
              label="沉淀为记忆"
              onPress={()=>{
                hapticSelection();
                p.store.promoteGiftToMemory(gift());
                p.store.closeInteraction();
              }}/>
          </If>
          <If when={target()}>
            {meta=><Action size="sm" variant="secondary" touch={isMobile} label={meta().label}
              onPress={()=>{
                hapticSelection();
                p.store.jumpToGift(gift());
                p.store.closeInteraction();
              }}/>}
          </If>
          <Action size="sm" variant="primary" touch={isMobile} label="引用到对话"
            onPress={()=>{
              hapticSelection();
              p.store.quoteGiftToComposer(gift());
              p.store.closeInteraction();
            }}/>
        </View>
      </View>
    </View>;
  }

  const content=()=><View class="flex-1 gap-3" style={{minHeight:0}}>
    <View class={cardSurfaceClass()} style={cardSurfaceStyle()}>
      <View class="flex-row items-center justify-between gap-2">
        <View class="flex-row items-center gap-2.5 flex-1" style={{minWidth:0}}>
          <View class="w-9 h-9 rounded-full items-center justify-center shrink-0"
            style={{backgroundColor:withAlpha(color.brandMint,0.16)}}>
            <PetMiniAvatar size={26} active={p.store.visible()} alert={p.store.frame().mood==='alert'}/>
          </View>
          <View class="flex-1 gap-0.5" style={{minWidth:0}}>
            <If when={renaming()} else={
              <View class="flex-row items-center gap-1.5" style={{minWidth:0}}>
                <Text class={`${typeClass.heading} text-foreground`}
                  style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {p.store.profile().name}
                </Text>
                <IconButton icon="edit" size="sm" compact iconSize={12}
                  label="重命名猫灵"
                  disabled={p.store.offline()}
                  onPress={beginRename}/>
                <View class="px-1.5 py-0.5 rounded bg-muted shrink-0">
                  <Text class={`${typeClass.micro} text-muted-foreground`}>
                    {`阶段 ${p.store.profile().stage} · ${MOOD_LABELS[p.store.frame().mood]??'宁静'}`}
                  </Text>
                </View>
              </View>
            }>
              <View class="flex-row items-center gap-1.5" style={{minWidth:0}}>
                <AppInput testID="pet-rename-input" class="flex-1"
                  accessibilityLabel="猫灵名字"
                  placeholder={`1-${PET_NAME_MAX_CHARS} 个字符`}
                  submitBehavior="submit"
                  value={renameDraft()}
                  readonly={renamingBusy()}
                  onChange={e=>renameDraft.set(e.value)}
                  onSubmit={()=>void submitRename()}/>
                <Action size="sm" compact variant="primary"
                  busy={renamingBusy()} busyLabel="保存"
                  disabled={!renameDraft().trim()}
                  label="保存"
                  onPress={()=>void submitRename()}/>
                <Action size="sm" compact variant="ghost"
                  disabled={renamingBusy()}
                  label="取消"
                  onPress={cancelRename}/>
              </View>
            </If>
            <Text class={captionClass}>
              {p.store.offline()
                ? '离线本地静歇模式 · 联网后自动同步 PC 猫灵'
                : `羁绊 ${p.store.profile().bond} · 后台 AI ${p.store.profile().quota.dailyUsed}/${p.store.profile().quota.dailyLimit}`}
            </Text>
          </View>
        </View>
        <If when={Boolean(p.onToggleEscape) && platform.desktop}>
          <Action size="sm" variant="secondary"
            label={p.store.escaped()?'回窗内':'破壁悬浮'}
            onPress={()=>{p.onToggleEscape?.();}}/>
        </If>
      </View>

      <View class="flex-row items-center gap-1.5 pt-1">
        <Each of={FOCUS_MODES} key={m=>m}>{mode=>{
          const selected=()=>p.store.focusMode()===mode();
          return <Button
            testID={'pet-focus-mode-'+mode()}
            accessibilityLabel={petFocusModeLabel(mode())}
            activeStyle={pressScale()}
            onPress={()=>{hapticSelection();p.store.setFocusMode(mode());}}
            class={'flex-1 items-center justify-center py-1.5 rounded-lg border '+focusRingClass}
            classList={{
              'bg-accent border-primary/45':selected(),
              'bg-background/60 border-border/70':!selected()
            }}
            style={{...pressTransition(true)}}>
            <Text class={selected()?`${typeClass.caption} font-semibold text-foreground`:captionClass}>
              {petFocusModeLabel(mode())}
            </Text>
          </Button>;
        }}</Each>
      </View>
    </View>

    <AppTabs variant="segmented" equal orientation="horizontal" accessibilityLabel="猫灵互动页签">
      <AppTab testID="pet-tab-whisper" label="耳语与投喂"
        selected={p.store.interactionTab()==='whisper'}
        onPress={()=>{hapticSelection();p.store.interactionTab.set('whisper' as PetInteractionTab);}}/>
      <AppTab testID="pet-tab-gifts"
        label={p.store.unackedGiftCount()>0?`纸条 (${p.store.unackedGiftCount()})`:'叼回纸条'}
        dot={p.store.unackedGiftCount()>0?'success':undefined}
        selected={p.store.interactionTab()==='gifts'}
        onPress={()=>{hapticSelection();p.store.interactionTab.set('gifts' as PetInteractionTab);}}/>
      <AppTab testID="pet-tab-diary" label="猫灵手账"
        selected={p.store.interactionTab()==='diary'}
        onPress={()=>{hapticSelection();p.store.interactionTab.set('diary' as PetInteractionTab);}}/>
    </AppTabs>

    <If when={Boolean(p.store.error())}>
      <View class="rounded-lg px-3 py-2 flex-row items-center gap-2 bg-destructive/10"
        style={{borderWidth:1,borderColor:color.tintDangerBorder}}>
        <StatusDot tone="danger"/>
        <Text class={`flex-1 ${typeClass.caption} text-destructive`} style={{minWidth:0}}>
          {p.store.error()}
        </Text>
      </View>
    </If>

    <AppScroll class="flex-1" style={{minHeight:0}}>
      <View class="gap-3 pb-4">
        <If when={p.store.interactionTab()==='whisper'}>
          <View class="gap-3">
            <If when={nonWhisperBubble()}>
              {b=><View class={cardSurfaceClass()} style={cardSurfaceStyle()}>
                <View class="flex-row items-center justify-between">
                  <Text class={`${typeClass.caption} font-semibold text-foreground`}>猫灵回应</Text>
                  <If when={Boolean(b().draftSuggestion || b().quoteRef)}>
                    <Action size="sm" compact variant="primary" label="填入输入框草稿"
                      onPress={()=>{
                        hapticSelection();
                        p.store.applyBubbleDraft(b());
                        p.store.closeInteraction();
                      }}/>
                  </If>
                </View>
                <Text class={`${typeClass.body} text-foreground`}>{b().text}</Text>
              </View>}
            </If>

            <View class="flex-row flex-wrap items-center gap-2">
              <Action size="sm" variant="secondary" touch={isMobile} label="摸头"
                onPress={()=>{hapticImpact('soft');p.store.pet();}}/>
              <Action size="sm" variant="secondary" touch={isMobile} label="逗一下"
                onPress={()=>{hapticImpact('light');p.store.poke();}}/>
              <Action size="sm" variant="tonal" touch={isMobile}
                busy={p.store.foraging()} busyLabel="寻宝中"
                disabled={!p.store.activeRepo() || p.store.offline()}
                label="出去仓库溜达"
                onPress={()=>{hapticSelection();void p.store.forage(true);}}/>
              <If when={p.store.focusMode()==='active' && !p.store.reduceMotion()}>
                <Action size="sm" variant="secondary" touch={isMobile}
                  selected={p.store.activeToy()?.kind==='laser'}
                  label={p.store.activeToy()?.kind==='laser'?'收起激光点':'极光激光点'}
                  onPress={()=>{
                    hapticSelection();
                    if(p.store.activeToy()?.kind==='laser'){
                      p.store.stopToy();
                    }else{
                      p.store.closeInteraction();
                      p.store.startToy('laser');
                    }
                  }}/>
                <Action size="sm" variant="secondary" touch={isMobile}
                  selected={p.store.activeToy()?.kind==='orb'}
                  label={p.store.activeToy()?.kind==='orb'?'收起毛线球':'星核毛线球'}
                  onPress={()=>{
                    hapticSelection();
                    if(p.store.activeToy()?.kind==='orb'){
                      p.store.stopToy();
                    }else{
                      p.store.closeInteraction();
                      p.store.startToy('orb');
                    }
                  }}/>
              </If>
            </View>

            <View class={cardSurfaceClass()} style={cardSurfaceStyle()}>
              <View class="flex-row items-center justify-between gap-2">
                <Text class={`${typeClass.label} font-semibold text-foreground`}>耳语速聊</Text>
                <If when={p.store.whisperHistory().length>0}>
                  <View testID="pet-whisper-clear">
                    <Action size="sm" compact variant="ghost"
                      label="清空对话"
                      onPress={()=>{hapticSelection();p.store.clearWhisperHistory();}}/>
                  </View>
                </If>
              </View>
              <Text class={captionClass}>支持多轮轻聊并只读感知当前会话任务脉搏；若有草稿建议仅由你手动确认发送。</Text>
              <If when={p.store.whisperHistory().length>0}>
                <View testID="pet-whisper-thread" class="gap-2 pt-1">
                  <Each of={p.store.whisperHistory()} key={t=>t.id}>{turn=>{
                    const isUser=()=>turn().role==='user';
                    return <View
                      testID={'pet-whisper-turn-'+turn().id}
                      class={isUser()?'items-end':'items-start'}>
                      <View
                        class={isUser()
                          ? 'rounded-xl px-3 py-2 gap-1 bg-action-soft border border-primary/25'
                          : 'rounded-xl px-3 py-2 gap-1.5 bg-muted/70 border border-border/70'}
                        style={{maxWidth:'92%'}}>
                        <View class="flex-row items-center justify-between gap-2">
                          <Text class={`${typeClass.micro} font-medium ${isUser()?'text-action-soft-foreground':'text-muted-foreground'}`}>
                            {isUser()
                              ? '你'
                              : `${p.store.profile().name}${turn().mood?` · ${MOOD_LABELS[turn().mood!]??'宁静'}`:''}`}
                          </Text>
                          <Text class={`${typeClass.micro} text-muted-foreground`}>
                            {formatTime(turn().createdAt)}
                          </Text>
                        </View>
                        <Text class={`${typeClass.caption} text-foreground`}>{turn().text}</Text>
                        <If when={!isUser() && Boolean(turn().draftSuggestion || turn().quoteRef)}>
                          <View class="flex-row justify-end pt-0.5">
                            <Action size="sm" compact variant="primary" label="填入输入框草稿"
                              onPress={()=>applyWhisperTurnDraft(turn())}/>
                          </View>
                        </If>
                      </View>
                    </View>;
                  }}</Each>
                </View>
              </If>
              <View class="flex-row items-center gap-2 pt-0.5">
                <AppInput class="flex-1"
                  accessibilityLabel="对猫灵耳语"
                  placeholder="问问任务进展、卡点或聊聊现在的想法..."
                  submitBehavior="submit"
                  value={whisperText()}
                  readonly={p.store.thinking()}
                  onChange={e=>whisperText.set(e.value)}
                  onSubmit={()=>void submitWhisper()}/>
                <Action size="sm" variant="primary" touch={isMobile}
                  busy={p.store.thinking()} busyLabel="思考"
                  disabled={!whisperText().trim()}
                  label="发送"
                  onPress={()=>void submitWhisper()}/>
              </View>
            </View>

            <View class={cardSurfaceClass()} style={cardSurfaceStyle()}>
              <Text class={`${typeClass.label} font-semibold text-foreground`}>投喂仪式</Text>
              <Text class={captionClass}>也可以直接把代码引用或文件拖到猫灵身上，触发差异化咀嚼反馈与极简灵感。</Text>
              <View class="flex-row flex-wrap items-center gap-1.5">
                <Each of={FEED_KINDS} key={k=>k.id}>{k=>{
                  const active=()=>feedKind()===k().id;
                  return <Button
                    accessibilityLabel={k().label}
                    onPress={()=>{hapticSelection();feedKind.set(k().id);}}
                    class={'px-2.5 py-1 rounded-md border '+focusRingClass}
                    classList={{
                      'bg-action-soft border-primary/40':active(),
                      'bg-background border-border':!active()
                    }}>
                    <Text class={active()?`${typeClass.caption} font-semibold text-action-soft-foreground`:captionClass}>
                      {k().label}
                    </Text>
                  </Button>;
                }}</Each>
              </View>
              <AppInput multiline
                accessibilityLabel="投喂给猫灵的内容"
                placeholder="粘贴报错信息、代码片段或 Diff 喂给猫灵..."
                value={feedText()}
                readonly={p.store.thinking()}
                onChange={e=>feedText.set(e.value)}
                style={{minHeight:78,maxHeight:150}}/>
              <View class="flex-row flex-wrap items-center justify-between gap-2">
                <Action size="sm" variant="secondary" touch={isMobile}
                  leadingIcon="copy"
                  disabled={p.store.thinking()}
                  label="投喂剪贴板"
                  onPress={()=>void feedPetFromClipboard(p.store)}/>
                <Action size="sm" variant="primary" touch={isMobile}
                  busy={p.store.thinking()} busyLabel="品尝中"
                  disabled={!feedText().trim()}
                  label="投喂猫灵"
                  onPress={()=>void submitFeed()}/>
              </View>
            </View>
          </View>
        </If>

        <If when={p.store.interactionTab()==='gifts'}>
          <View class="gap-2.5">
            <View class="flex-row flex-wrap items-center justify-between gap-2 px-0.5">
              <Text class={captionClass}>猫灵严格只读扫描仓库后叼回的趣味纸条</Text>
              <View class="flex-row items-center gap-1.5">
                <If when={p.store.gifts().some(g=>g.acked)}>
                  <Action size="sm" variant="ghost" touch={isMobile}
                    disabled={p.store.offline()}
                    label="清理已读"
                    onPress={()=>{hapticSelection();void p.store.clearAckedGifts();}}/>
                </If>
                <Action size="sm" variant="tonal" touch={isMobile}
                  busy={p.store.foraging()} busyLabel="巡逻中"
                  disabled={!p.store.activeRepo() || p.store.offline()}
                  label="立即寻宝"
                  onPress={()=>{hapticSelection();void p.store.forage(true);}}/>
              </View>
            </View>
            <If when={p.store.gifts().length>0} else={
              <View class={`${cardSurfaceClass()} items-center py-6`} style={cardSurfaceStyle()}>
                <Glyph name="skill" size={20} tone="muted"/>
                <Text class={captionClass}>
                  {p.store.activeRepo()
                    ? '还没有叼回新纸条，点上方按钮派猫灵去仓库溜达一圈吧。'
                    : '请先在侧栏打开一个 Git 仓库。'}
                </Text>
              </View>
            }>
              <Each of={p.store.gifts()} key={g=>g.id}>{g=>renderGiftCard(g)}</Each>
            </If>
          </View>
        </If>

        <If when={p.store.interactionTab()==='diary'}>
          <View class="gap-3">
            <View class={cardSurfaceClass()} style={cardSurfaceStyle()}>
              <Text class={`${typeClass.label} font-semibold text-foreground`}>性格维度与演化</Text>
              <View class="gap-2">
                {traitBar('好奇心',()=>p.store.profile().traits.curiosity)}
                {traitBar('顽皮度',()=>p.store.profile().traits.playfulness)}
                {traitBar('工程专注',()=>p.store.profile().traits.diligence)}
                {traitBar('亲密羁绊',()=>p.store.profile().traits.affection)}
              </View>
              <If when={p.store.profile().accessories.length>0}>
                <View class="gap-1.5 pt-2 border-t border-border/60">
                  <View class="flex-row items-center justify-between gap-2">
                    <Text class={captionClass}>配饰衣橱（点击穿戴或摘下）</Text>
                    <Text class={`${typeClass.micro} text-muted-foreground`}>
                      {`已穿戴 ${p.store.equippedAccessories().length}/${p.store.profile().accessories.length}`}
                    </Text>
                  </View>
                  <View class="flex-row flex-wrap gap-1.5">
                    <Each of={p.store.profile().accessories} key={a=>a}>{acc=>{
                      const equipped=()=>p.store.equippedAccessories().includes(acc());
                      const label=()=>ACCESSORY_LABELS[acc()]??acc();
                      return <Button
                        testID={'pet-accessory-'+acc()}
                        accessibilityLabel={`${label()}，${equipped()?'已穿戴，点击摘下':'未穿戴，点击穿戴'}`}
                        disabled={p.store.offline()}
                        activeStyle={pressScale(true)}
                        onPress={()=>{hapticSelection();void p.store.toggleAccessory(acc());}}
                        class={'flex-row items-center gap-1 px-2.5 py-1 rounded-full border disabled:opacity-50 '+focusRingClass}
                        classList={{
                          'bg-action-soft border-primary/50':equipped(),
                          'bg-background border-border/70 hover:bg-muted/70':!equipped()
                        }}
                        style={{...pressTransition(true)}}>
                        <If when={equipped()}>
                          <Glyph name="check" size={11} tone="lead"/>
                        </If>
                        <Text class={equipped()
                          ? `${typeClass.micro} font-semibold text-action-soft-foreground`
                          : `${typeClass.micro} text-muted-foreground`}>
                          {label()}
                        </Text>
                      </Button>;
                    }}</Each>
                  </View>
                </View>
              </If>
              <If when={p.store.profile().quirks.length>0}>
                <View class="gap-1.5 pt-2 border-t border-border/60">
                  <Text class={captionClass}>养成怪癖</Text>
                  <View class="flex-row flex-wrap gap-1.5">
                    <Each of={p.store.profile().quirks} key={q=>q}>{quirk=>
                      <View class="px-2 py-0.5 rounded-md bg-muted">
                        <Text class={`${typeClass.micro} text-foreground`}>{quirk()}</Text>
                      </View>
                    }</Each>
                  </View>
                </View>
              </If>
            </View>

            <If when={p.store.impression()}>
              {imp=><View class={cardSurfaceClass()} style={cardSurfaceStyle()}>
                <View class="flex-row items-center justify-between gap-2">
                  <View class="flex-row items-center gap-1.5">
                    <Text class={`${typeClass.label} font-semibold text-foreground`}>当前领地印象</Text>
                    <If when={Boolean(imp().languageHint)}>
                      <View class="px-1.5 py-0.5 rounded bg-muted">
                        <Text class={`${typeClass.micro} text-muted-foreground`}>{imp().languageHint}</Text>
                      </View>
                    </If>
                  </View>
                  <Text class={`${typeClass.micro} text-muted-foreground`}>{`熟悉度 ${imp().familiarity}%`}</Text>
                </View>
                <Text class={captionClass}>
                  {imp().summary || '猫灵正在慢慢熟悉这个仓库的代码节奏与目录结构。'}
                </Text>
              </View>}
            </If>

            <View class={cardSurfaceClass()} style={cardSurfaceStyle()}>
              <Text class={`${typeClass.label} font-semibold text-foreground`}>导出体检画布</Text>
              <Text class={captionClass}>
                {p.store.activeRepo() && p.store.activeRequirement()
                  ? '显式将猫灵档案、领地印象与活跃脉冲写入当前会话 Canvas 并自动打开检查器。'
                  : '请先打开一个仓库会话后再导出体检画布。'}
              </Text>
              <View class="flex-row flex-wrap items-center gap-2">
                <Action size="sm" variant="tonal" touch={isMobile}
                  leadingIcon="panelRight"
                  busy={p.store.exportingCanvas()} busyLabel="导出中"
                  disabled={!p.store.activeRepo() || !p.store.activeRequirement() || p.store.offline() || p.store.exportingCanvas()}
                  label="体检周报 (Markdown)"
                  onPress={()=>void exportCanvas('markdown')}/>
                <Action size="sm" variant="secondary" touch={isMobile}
                  leadingIcon="retro"
                  busy={p.store.exportingCanvas()} busyLabel="导出中"
                  disabled={!p.store.activeRepo() || !p.store.activeRequirement() || p.store.offline() || p.store.exportingCanvas()}
                  label="活跃脉冲 (Chart)"
                  onPress={()=>void exportCanvas('chart')}/>
              </View>
            </View>

            <View class="gap-2">
              <View class="flex-row items-center justify-between px-0.5">
                <Text class={`${typeClass.label} font-semibold text-foreground`}>猫灵手账</Text>
                <If when={p.store.loading()}>
                  <Spinner size={12} tone="muted"/>
                </If>
              </View>
              <If when={p.store.diary().length>0} else={
                <View class={`${cardSurfaceClass()} items-center py-5`} style={cardSurfaceStyle()}>
                  <Text class={captionClass}>手账本还是空的，随着你的提交、任务协作和互动，猫灵会悄悄记下观察日记。</Text>
                </View>
              }>
                <Each of={p.store.diary()} key={d=>d.id}>{entry=>
                  <View class={cardSurfaceClass()} style={cardSurfaceStyle()}>
                    <View class="flex-row items-center justify-between gap-2">
                      <View class="flex-row items-center gap-1.5">
                        <View class="px-1.5 py-0.5 rounded bg-muted">
                          <Text class={`${typeClass.micro} text-muted-foreground`}>
                            {MOOD_LABELS[entry().mood]??'宁静'}
                          </Text>
                        </View>
                        <If when={Boolean(entry().source)}>
                          <Text class={`${typeClass.micro} text-muted-foreground`}>{entry().source}</Text>
                        </If>
                      </View>
                      <View class="flex-row items-center gap-1.5">
                        <Text class={`${typeClass.micro} text-muted-foreground`}>{formatTime(entry().createdAt)}</Text>
                        <IconButton icon="trash" size="sm" compact iconSize={12}
                          label="删除手账"
                          disabled={p.store.offline()}
                          onPress={()=>{hapticSelection();void p.store.deleteDiaryEntry(entry().id);}}/>
                      </View>
                    </View>
                    <Text class={`${typeClass.caption} text-foreground`} style={typeScale.caption}>
                      {entry().text}
                    </Text>
                  </View>
                }</Each>
              </If>
            </View>
          </View>
        </If>
      </View>
    </AppScroll>
  </View>;

  return <AppSheet
    open={p.store.interactionOpen()}
    side={isMobile?'bottom':'right'}
    surface="canvas"
    detents={isMobile?APP_SHEET_DETENTS.tall:undefined}
    popupStyle={isMobile?undefined:{width:416,maxWidth:416}}
    accessibilityLabel="共生猫灵互动面板"
    onOpenChange={e=>{if(!e.open){renaming.set(false);p.store.closeInteraction();}}}>
    <View testID="pet-interaction-sheet" class="flex-1" style={{minHeight:0,width:'100%',padding:space.lg,gap:space.md}}>
      <AppSheetHeader
        title={`${p.store.profile().name} · 共生猫灵`}
        titleLeading={<PetMiniAvatar size={18} active={p.store.visible()}/>}
        onClose={p.store.closeInteraction}/>
      {content()}
    </View>
  </AppSheet>;
}
