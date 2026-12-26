import {platform,signal,Text,View} from 'nsh';
import {Button} from 'nsh/base';
import {
  petFocusModeLabel,
  type PetFeedKind,
  type PetFocusMode,
  type PetGift,
  type PetGiftKind,
  type PetMood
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
  space,
  typeClass,
  typeScale,
  withAlpha
} from '../../shared/ui';
import {PetMiniAvatar} from '../../shared/ui/PetCanvas';
import type {PetInteractionTab,PetStore} from '../store/petStore';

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

/** Shared desktop side sheet / Android bottom AppSheet for Whisper chat, Quick Feed, Gifts, and Living Diary. */
export function PetInteractionSheet(p:PetInteractionSheetProps){
  const whisperText=signal('');
  const feedText=signal('');
  const feedKind=signal<PetFeedKind>('code');
  const isMobile=!platform.desktop;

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

  function renderGiftCard(gift:()=>PetGift){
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

      <If when={Boolean(gift().filePath)}>
        <View class="flex-row items-center gap-1.5 px-2 py-1 rounded bg-muted/60">
          <Glyph name="fileCode" size={12} tone="link"/>
          <Text class={`flex-1 ${typeClass.micro} text-link`}
            style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {gift().line?`${gift().filePath}:${gift().line}`:gift().filePath}
          </Text>
        </View>
      </If>

      <View class="flex-row items-center justify-end gap-2 pt-1">
        <If when={Boolean(gift().filePath)}>
          <Action size="sm" variant="secondary" touch={isMobile} label="跳转源码"
            onPress={()=>{
              hapticSelection();
              p.store.jumpToGift(gift());
              p.store.closeInteraction();
            }}/>
        </If>
        <Action size="sm" variant="primary" touch={isMobile} label="引用到对话"
          onPress={()=>{
            hapticSelection();
            p.store.quoteGiftToComposer(gift());
            p.store.closeInteraction();
          }}/>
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
            <View class="flex-row items-center gap-2">
              <Text class={`${typeClass.heading} text-foreground`}>{p.store.profile().name}</Text>
              <View class="px-1.5 py-0.5 rounded bg-muted">
                <Text class={`${typeClass.micro} text-muted-foreground`}>
                  {`阶段 ${p.store.profile().stage} · ${MOOD_LABELS[p.store.frame().mood]??'宁静'}`}
                </Text>
              </View>
            </View>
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
            <If when={p.store.bubble()}>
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
            </View>

            <View class={cardSurfaceClass()} style={cardSurfaceStyle()}>
              <Text class={`${typeClass.label} font-semibold text-foreground`}>耳语速聊</Text>
              <Text class={captionClass}>轻声聊 1-2 句，猫灵只读感知当前会话；若有建议仅提供草稿按钮由你确认发送。</Text>
              <View class="flex-row items-center gap-2">
                <AppInput class="flex-1"
                  accessibilityLabel="对猫灵耳语"
                  placeholder="问问它在看什么，或聊一句现在的想法..."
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
              <View class="flex-row justify-end">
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
            <View class="flex-row items-center justify-between gap-2 px-0.5">
              <Text class={captionClass}>猫灵严格只读扫描仓库后叼回的趣味纸条</Text>
              <Action size="sm" variant="tonal" touch={isMobile}
                busy={p.store.foraging()} busyLabel="巡逻中"
                disabled={!p.store.activeRepo() || p.store.offline()}
                label="立即寻宝"
                onPress={()=>{hapticSelection();void p.store.forage(true);}}/>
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
                  <Text class={captionClass}>已解锁矢量配饰</Text>
                  <View class="flex-row flex-wrap gap-1.5">
                    <Each of={p.store.profile().accessories} key={a=>a}>{acc=>
                      <View class="px-2 py-0.5 rounded-full bg-action-soft">
                        <Text class={`${typeClass.micro} font-medium text-action-soft-foreground`}>
                          {ACCESSORY_LABELS[acc()]??acc()}
                        </Text>
                      </View>
                    }</Each>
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
                  <Text class={`${typeClass.label} font-semibold text-foreground`}>当前领地印象</Text>
                  <Text class={`${typeClass.micro} text-muted-foreground`}>{`熟悉度 ${imp().familiarity}%`}</Text>
                </View>
                <Text class={captionClass}>
                  {imp().summary || '猫灵正在慢慢熟悉这个仓库的代码节奏与目录结构。'}
                </Text>
              </View>}
            </If>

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
                      <Text class={`${typeClass.micro} text-muted-foreground`}>{formatTime(entry().createdAt)}</Text>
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
    onOpenChange={e=>{if(!e.open)p.store.closeInteraction();}}>
    <View testID="pet-interaction-sheet" class="flex-1" style={{minHeight:0,width:'100%',padding:space.lg,gap:space.md}}>
      <AppSheetHeader
        title={`${p.store.profile().name} · 共生猫灵`}
        titleLeading={<PetMiniAvatar size={18} active={p.store.visible()}/>}
        onClose={p.store.closeInteraction}/>
      {content()}
    </View>
  </AppSheet>;
}
