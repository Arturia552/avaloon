import {Animated,cleanup,Clipboard,computed,createAnimatedValue,createMotion,effect,linkedSignal,motions,openUrl,platform,reduceMotion,signal,Text,untracked,View,type CompositeAnimation,type JSX} from 'nsh';
import {Button,type TextViewDocument,type TextViewRef} from 'nsh/base';
import {matchRanges} from './components/matchRanges';
import {
  AppPopover,Collapsible,CompactIconButton,Glyph,Spinner,StatusHint,TextView,
  captionClass,chatType,color,easeOutCurve,focusRingClass,hapticImpact,hapticNotify,hapticSelection,layoutSpace,mobileTouchSize,mono,motion,pressScale,pressTransition,pushToast,radius,space,spring,tabular,tooltip,typeClass,typeScale,userBubbleSurface,
  type TextViewStyles
} from '../shared/ui';
import {prepareOutgoingSkills,splitLeadingSkills,type ChatSkill} from '../shared/skills';
import {formatAccessError} from '../shared/request';
import {InlineSkillBadge,SkillBadgeStrip,SkillDetailCard} from './components/SkillBadge';

export * from '../shared/ui';

const markdownOptions={math:false,html:false} as const;
const streamingOptions={...markdownOptions,streaming:true} as const;
const smallBody={fontSize:typeScale.label.fontSize,lineHeight:typeScale.label.lineHeight} as const;
const metaTabular={...chatType.meta,...tabular} as const;
const codeBlockActions=[{id:'copy'}];
const markdownStyleCache=new Map<string,TextViewStyles>();

function markdownStyles(small=false,outgoing=false):TextViewStyles{
  const desktop=platform.desktop && !small;
  const base=small?smallBody:chatType.body;
  const heading=small?typeScale.label:typeScale.title;
  const ink=small?color.muted:color.ink;
  const monoColor=color.ink;
  const codeBg=outgoing?color.codeInlineSurface:color.source;
  const blockBg=outgoing?color.codeBlockSurface:color.source;
  const borderColor=outgoing?color.codeBlockBorder:'';
  const key=(outgoing?'o':small?'s':'b')+'\0'+ink+'\0'+monoColor+'\0'+codeBg+'\0'+blockBg+'\0'+borderColor;
  const cached=markdownStyleCache.get(key);
  if(cached)return cached;
  if(markdownStyleCache.size>=32)markdownStyleCache.clear();
  const blockBorder=outgoing?{borderWidth:1,borderColor}:{borderWidth:0};
  const monoStyle={...mono,color:monoColor};
  const built:TextViewStyles={
    root:{...base,color:ink},
    paragraph:{...base,color:ink,marginTop:0,marginBottom:desktop && !outgoing?space.xs:0},
    heading:{...base,fontWeight:600,color:ink,marginTop:desktop?space.md:space.xs,marginBottom:desktop?space.xs:0},
    heading1:{...heading,fontWeight:600,color:ink},
    heading2:{...heading,fontWeight:600,color:ink},
    heading3:{...(desktop?heading:base),fontWeight:600,color:ink},
    codeBlock:{backgroundColor:blockBg,borderRadius:radius.control,...blockBorder,padding:outgoing?space.sm:space.md},
    codeBlockCode:{...monoStyle,lineHeight:typeScale.heading.lineHeight},
    code:{...monoStyle,...(desktop?{lineHeight:20}:{}),backgroundColor:codeBg,borderRadius:space.xs,paddingHorizontal:space.xs}
  };
  markdownStyleCache.set(key,built);
  return built;
}

function isAllowedExternalUrl(raw:string){
  if(!/^https?:\/\//i.test(raw))return false;
  try{
    const parsed=new URL(raw);
    return (parsed.protocol==='http:' || parsed.protocol==='https:') && !!parsed.hostname;
  }catch{return false;}
}

export async function openExternalLink(raw:string){
  const target=raw.trim();
  if(!isAllowedExternalUrl(target)){
    pushToast('仅支持 HTTP 和 HTTPS 链接','warning');
    return;
  }
  try{
    const result=await openUrl(target);
    if(result && result.opened===false)pushToast('无法打开链接。请检查默认浏览器或复制链接访问。','danger');
  }catch(e){
    pushToast('打开链接失败：'+formatAccessError(e),'danger');
  }
}

function triggerImpactHaptic(){
  hapticImpact('medium');
}

function triggerSelectionHaptic(){
  hapticSelection();
}

export function ReportBody(p:{body?:string;document?:TextViewDocument;small?:boolean;streaming?:boolean;styles?:TextViewStyles;search?:MessageSearch}){
  const markdown=computed(()=>p.body);
  return <TextView selectable markdown={markdown()} document={p.document} options={p.streaming?streamingOptions:markdownOptions}
    ref={p.search?.bind} searchMatches={p.search?.ranges()}
    styles={p.styles??markdownStyles(p.small)}
    codeBlockActions={codeBlockActions} codeBlockScrollbar={platform.desktop} tableScrollbar={platform.desktop}
    onLinkPress={e=>{void openExternalLink(e.url);}}/>;
}

function SendingSpinnerFade(p:{active:boolean;rowKey?:string;onHidden:()=>void}){
  const fade=createMotion();
  let fadeSeq=0;
  let fadeActive=false;
  let closed=false;
  cleanup(()=>{
    closed=true;
    fadeSeq++;
    if(fadeActive){
      fadeActive=false;
      queueMicrotask(()=>fade.stop());
    }
  });
  effect(()=>{
    const active=p.active;
    if(active){
      const seq=++fadeSeq;
      if(fadeActive){
        queueMicrotask(()=>{
          if(closed || seq!==fadeSeq || !fadeActive)return;
          fadeActive=false;
          fade.stop();
          fade.reset();
        });
      }
      return;
    }
    if(reduceMotion()){
      const seq=++fadeSeq;
      queueMicrotask(()=>{
        if(closed || seq!==fadeSeq || untracked(()=>p.active))return;
        if(fadeActive){
          fadeActive=false;
          fade.stop();
          fade.reset();
        }
        p.onHidden();
      });
      return;
    }
    const seq=++fadeSeq;
    queueMicrotask(()=>{
      if(closed || seq!==fadeSeq || untracked(()=>p.active))return;
      fadeActive=true;
      void fade.play({...motions.fadeOut,duration:motion.fast}).then(()=>{
        if(closed || seq!==fadeSeq || untracked(()=>p.active))return;
        fadeActive=false;
        p.onHidden();
        fade.reset();
      },()=>{});
    });
    return ()=>{
      if(seq===fadeSeq)fadeSeq++;
      if(fadeActive){
        fadeActive=false;
        queueMicrotask(()=>fade.stop());
      }
    };
  });
  return <View testID={p.rowKey?'message-sending-spinner-'+p.rowKey:'message-sending-spinner'} class="shrink-0" style={fade.style}>
    <StatusHint label="正在发送消息" trigger={<View class="py-1"><Spinner size={14} tone="muted"/></View>}/>
  </View>;
}

function SendingSpinner(p:{active:boolean;rowKey?:string}){
  let lastKey=untracked(()=>p.rowKey);
  let lastMounted=untracked(()=>p.active);
  const mounted=linkedSignal<boolean>(()=>{
    const rk=p.rowKey;
    const active=p.active;
    if(rk!==lastKey){
      lastKey=rk;
      lastMounted=active;
      return active;
    }
    if(active){
      lastMounted=true;
      return true;
    }
    if(reduceMotion()){
      lastMounted=false;
      return false;
    }
    return lastMounted;
  });
  return <If when={mounted()}>
    <SendingSpinnerFade active={p.active} rowKey={p.rowKey} onHidden={()=>{
      if(!untracked(()=>p.active)){lastMounted=false;mounted.set(false);}
    }}/>
  </If>;
}

type MessageSearch={bind:(ref:TextViewRef)=>void;ranges:()=>ReturnType<typeof matchRanges>|undefined};

export function Message(p:{rowKey?:string;searchTokens?:string[];role:string;avatarLabel?:string;badge?:string;body:string;streaming?:boolean;outgoing?:boolean;skills?:ChatSkill[];task?:boolean;wide?:boolean;mobile?:boolean;time?:string;duration?:string;sending?:boolean;meta?:string;attachments?:(onLongPress?:()=>void)=>ReturnType<typeof View>|null;footerEnd?:()=>JSX.Element|null;onReuse?:()=>void;reuseDisabled?:boolean;hoverActions?:boolean;enter?:boolean;onEntered?:()=>void;initialSkill?:string;expandedSkill?:string;onSkillChange?:(name:string)=>void}){
  const localExpandedSkill=linkedSignal(()=>{
    void p.rowKey;
    return untracked(()=>p.initialSkill??'');
  });
  const expandedSkill=()=>p.expandedSkill!==undefined?p.expandedSkill:localExpandedSkill();
  const copied=linkedSignal(()=>{void p.rowKey;return false;});
  const copying=linkedSignal(()=>{void p.rowKey;return false;});
  const bubbleMenuOpen=linkedSignal(()=>{void p.rowKey;return false;});
  const enterOpacity=createAnimatedValue(1);
  const enterLift=createAnimatedValue(0);
  const copyPop=createAnimatedValue(1);
  let copyTimer:ReturnType<typeof setTimeout>|undefined;
  let closed=false;
  cleanup(()=>{closed=true;if(copyTimer)clearTimeout(copyTimer);});

  let boundRowKey=untracked(()=>p.rowKey);
  effect(()=>{
    const rk=p.rowKey;
    if(rk===boundRowKey)return;
    boundRowKey=rk;
    if(copyTimer){clearTimeout(copyTimer);copyTimer=undefined;}
  });

  let animatedKey:string|symbol|undefined;
  let enterDirty=false;
  const fallbackEnterKey=Symbol('enter');
  effect(()=>{
    const rk=p.rowKey??fallbackEnterKey;
    const shouldEnter=!!p.enter;
    if(!shouldEnter || animatedKey===rk)return;
    animatedKey=rk;
    p.onEntered?.();
    if(reduceMotion()){
      if(enterDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || closed)return;
          enterDirty=false;
          enterOpacity.set(1);
          enterLift.set(0);
        });
        return ()=>{active=false;};
      }
      return;
    }
    const outgoing=untracked(()=>!!p.outgoing);
    let active=true;
    let started=false;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || closed)return;
      started=true;
      enterDirty=true;
      enterOpacity.set(0);
      enterLift.set(outgoing?6:4);
      anim=Animated.parallel([
        Animated.timing(enterOpacity,{toValue:1,duration:160,easing:'easeOut'}),
        Animated.timing(enterLift,{toValue:0,duration:180,easing:'easeOut'})
      ]);
      void anim.start();
    });
    return ()=>{
      active=false;
      anim?.stop();
      if(started){
        enterDirty=false;
        queueMicrotask(()=>{
          if(!closed){enterOpacity.set(1);enterLift.set(0);}
        });
      }
    };
  });
  let wasCopied=untracked(copied);
  effect(()=>{
    const nowCopied=copied();
    const justCopied=nowCopied && !wasCopied;
    wasCopied=nowCopied;
    if(!justCopied || reduceMotion())return;
    let active=true;
    let started=false;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || closed)return;
      started=true;
      copyPop.set(0.72);
      anim=Animated.spring(copyPop,{toValue:1,...spring.tactile});
      void anim.start();
    });
    return ()=>{
      active=false;
      anim?.stop();
      if(started)queueMicrotask(()=>{if(!closed)copyPop.set(1);});
    };
  });
  const keepActionsVisible=()=>!p.hoverActions || copying() || copied();

  async function copyBody(){
    if(copying())return;
    const keyAtStart=untracked(()=>p.rowKey);
    copying.set(true);
    try{await Clipboard.writeText(p.body);}
    catch(e){pushToast('复制失败：'+formatAccessError(e),'danger');return;}
    finally{if(untracked(()=>p.rowKey)===keyAtStart)copying.set(false);}
    if(closed || untracked(()=>p.rowKey)!==keyAtStart)return;
    copied.set(true);
    hapticNotify('success');
    if(copyTimer)clearTimeout(copyTimer);
    copyTimer=setTimeout(()=>{copyTimer=undefined;if(untracked(()=>p.rowKey)===keyAtStart)copied.set(false);},1600);
  }
  const leadingOutgoing=computed(()=>{
    if(!p.outgoing || !p.skills?.length || !p.body.startsWith('$')){
      return {skills:[] as ChatSkill[],body:p.body};
    }
    const split=splitLeadingSkills(p.body+' ',p.skills);
    if(!split.skills.length)return {skills:[] as ChatSkill[],body:p.body};
    return {
      skills:split.skills,
      body:p.body.slice(Math.min(split.prefix.length,p.body.length))
    };
  });
  const leadingSkills=()=>leadingOutgoing().skills;
  const outgoingText=()=>leadingOutgoing().body;
  const outgoingSkills=computed(()=>{
    const text=outgoingText();
    return p.outgoing && p.skills?.length && text.includes('$')?prepareOutgoingSkills(text,p.skills):null;
  });
  const hasOutgoingSkills=computed(()=>leadingSkills().length>0 || !!outgoingSkills());
  let textRef:TextViewRef|undefined;
  const search:MessageSearch={
    bind:ref=>{
      textRef=ref;
      const first=untracked(search.ranges)?.[0];
      if(first)ref.revealRange(first);
    },
    ranges:computed(()=>{
      if(!p.searchTokens?.length)return;
      const skills=p.outgoing?outgoingSkills():undefined;
      const markdown=p.outgoing?skills?.markdown??outgoingText():p.body;
      const doc=TextView.parse(markdown,markdownOptions,skills?.extensions);
      return matchRanges(TextView.plainText(doc),p.searchTokens);
    })
  };
  effect(()=>{
    const first=search.ranges()?.[0];
    if(first)textRef?.revealRange(first);
  });
  const activeSkill=computed(()=>{
    const name=expandedSkill();
    if(!name || !p.skills?.length)return undefined;
    return p.skills.find(skill=>skill.name===name);
  });
  type DetailSkillState={rowKey?:string;skill?:ChatSkill};
  const detailSkillState=computed<DetailSkillState>((previous:DetailSkillState|undefined)=>{
    const rk=p.rowKey;
    const current=activeSkill();
    if(current)return {rowKey:rk,skill:current};
    return previous && previous.rowKey===rk?previous:{rowKey:rk,skill:undefined};
  });
  const detailSkill=()=>detailSkillState().skill;
  function toggleSkill(name:string){
    const next=expandedSkill()===name?'':name;
    if(p.expandedSkill===undefined)localExpandedSkill.set(next);
    p.onSkillChange?.(next);
  }

  const reuseTouchDim=()=>!p.wide && mobileTouchSize()?36:undefined;
  const reuseHitSlop=()=>{
    const touch=mobileTouchSize();
    if(!touch)return {top:2,bottom:2,left:1,right:1};
    const dim=reuseTouchDim()??24;
    const y=Math.min(6,Math.max(4,Math.ceil((touch-dim)/2)));
    return {top:y,bottom:y,left:1,right:1};
  };
  const reuseDisabled=()=>!!p.reuseDisabled;
  function pressReuse(){
    if(reuseDisabled())return;
    p.onReuse?.();
  }
  function openBubbleMenu(){
    if(bubbleMenuOpen())return;
    triggerImpactHaptic();
    bubbleMenuOpen.set(true);
  }
  function closeBubbleMenu(){
    bubbleMenuOpen.set(false);
  }
  function selectBubbleCopy(){
    triggerSelectionHaptic();
    closeBubbleMenu();
    void copyBody();
  }
  function selectBubbleReuse(){
    if(reuseDisabled())return;
    triggerSelectionHaptic();
    closeBubbleMenu();
    pressReuse();
  }

  function actionBar(){
    return <View class="shrink-0 flex-row items-center gap-1"
      classList={{'opacity-0 group-hover:opacity-100 group-focus-within:opacity-100':!keepActionsVisible()}}
      style={{
        minHeight:reuseTouchDim()??24,
        ...(reduceMotion()?{}:{transitionProperty:'opacity',transitionDuration:motion.instant,transitionTimingFunction:easeOutCurve})}}>
      <View style={reduceMotion()?undefined:{transform:[{scale:copyPop}]}}>
        <CompactIconButton wide={p.wide} icon={copied()?'check':'copy'} busy={copying()} label={copying()?'正在复制':copied()?'已复制':'复制内容'}
          tone={copied() && !copying()?'success':'muted'} text={copied() && !copying()?'已复制':undefined} onPress={copyBody}/>
      </View>
      <If when={!!p.onReuse}>
        <Button disabled={reuseDisabled()} accessibilityLabel="放入输入框编辑" tooltip={tooltip('填入草稿')} hitSlop={reuseHitSlop()}
          onPress={pressReuse}
          class={'flex-row items-center justify-center gap-1 px-2 py-1 rounded-md hover:bg-muted active:bg-accent disabled:opacity-45 '+focusRingClass}
          activeStyle={reuseDisabled()?undefined:pressScale(true)}
          style={{minHeight:reuseTouchDim()??24,minWidth:reuseTouchDim(),...pressTransition(true)}}>
          <Glyph name="reuse" tone="muted"/>
        </Button>
      </If>
    </View>;
  }
  const displayRole=()=>p.role||(p.task?'子任务':'协调员');
  const headerTime=()=>{
    const time=p.time?.trim();
    const duration=p.duration?.trim();
    if(time && duration)return `${time} · 用时 ${duration}`;
    if(time)return time;
    if(duration)return `用时 ${duration}`;
    return '';
  };
  const tid=(name:string)=>p.rowKey?name+'-'+p.rowKey:name;
  function outgoingBody(){
    const compactBadge=()=>!!p.mobile || !p.wide;
    const hasBody=()=>outgoingText().length>0;
    return <View style={{minWidth:0,maxWidth:'100%'}}>
      <If when={leadingSkills().length>0}>
        <View style={{marginBottom:hasBody()?space.sm:0}}>
          <SkillBadgeStrip id={p.rowKey} skills={leadingSkills()} expandedName={expandedSkill()} compact={compactBadge()} onToggle={toggleSkill}/>
        </View>
      </If>
      <If when={hasBody()}>
        <TextView testID={tid('message-outgoing-text')} selectable={!p.mobile} markdown={outgoingSkills()?.markdown??outgoingText()} options={markdownOptions} styles={markdownStyles(false,true)}
          ref={search.bind} searchMatches={search.ranges()}
          codeBlockActions={codeBlockActions} codeBlockScrollbar={platform.desktop} tableScrollbar={platform.desktop}
          onLinkPress={e=>{void openExternalLink(e.url);}}
          extensions={outgoingSkills()?.extensions}
          renderCustom={node=>{
            const raw=node.text??'';
            const hit=outgoingSkills()?.byToken.get(raw);
            if(!hit)return <Text class="text-foreground" style={chatType.body}>{raw}</Text>;
            const expanded=()=>expandedSkill()===hit.skill.name;
            return <Text class="text-foreground" style={chatType.body}>
              <InlineSkillBadge skill={hit.skill} expanded={expanded()} size={chatType.body.fontSize}
                onPress={()=>toggleSkill(hit.skill.name)}/>
            </Text>;
          }}/>
      </If>
      <If when={hasOutgoingSkills()}>
        <Collapsible open={!!activeSkill()} reveal revealSpring={spring.fluid} content={
          <If when={detailSkill()}>
            {skill=><View class="pt-2">
              <SkillDetailCard id={p.rowKey} skill={skill()} compact={compactBadge()}/>
            </View>}
          </If>
        }/>
      </If>
    </View>;
  }

  return <If when={p.outgoing} else={
    <View class="group self-stretch gap-1" style={{maxWidth:'100%',minWidth:0,...(reduceMotion()?{}:{opacity:enterOpacity,transform:[{translateY:enterLift}]})}}>
      <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
        <View style={{flexShrink:1,minWidth:0,maxWidth:p.meta?'52%':'78%'}}>
          <Text class="text-foreground" tooltip={displayRole().length>10?tooltip(displayRole()):undefined}
            style={{...chatType.role,fontWeight:p.wide?chatType.role.fontWeight:700,numberOfLines:1,textOverflow:'ellipsis'}}>
            {displayRole()}
          </Text>
        </View>
        <If when={p.badge}>
          {badge=><View class="shrink-0 px-2 rounded"
            classList={{'bg-task-avatar/80':!!p.task,'bg-lead-avatar/80':!p.task}}>
            <Text class={`${typeClass.micro} font-medium`}
              classList={{'text-task-ink':!!p.task,'text-lead-ink':!p.task}}
              style={tabular}>{badge()}</Text>
          </View>}
        </If>
        <If when={headerTime()}>{text=><Text testID={tid('message-header-time')} class="text-muted-foreground" style={{...chatType.meta,...tabular,maxWidth:'100%'}}>{text()}</Text>}</If>
        <View class="flex-1" style={{minWidth:0}}>
          <If when={p.meta}>{meta=><Text class={captionClass} tooltip={tooltip(meta())} style={{numberOfLines:1,textOverflow:'ellipsis'}}>{meta()}</Text>}</If>
        </View>
      </View>
      <ReportBody body={p.body} streaming={p.streaming} search={search}/>
      {p.attachments?.()}
      <View testID={tid('message-incoming-footer')} class="self-stretch flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
        {actionBar()}
        <If when={!!p.footerEnd}>
          <View class="shrink-0">{p.footerEnd?.()}</View>
        </If>
      </View>
    </View>
  }>
    <View class="group self-stretch gap-1 items-end" style={{maxWidth:'100%',minWidth:0,...(reduceMotion()?{}:{opacity:enterOpacity,transform:[{translateY:enterLift}]})}}>
      <View class="self-stretch flex-row items-center justify-end gap-2" style={{maxWidth:'100%',minWidth:0}}>
        <SendingSpinner active={!!p.sending} rowKey={p.rowKey}/>
        <View style={{flexShrink:1,maxWidth:'76%',minWidth:0}}>
          <If when={!!p.mobile} else={
            <View style={{maxWidth:'100%',minWidth:0}}>
              <If when={!!p.body}>
                <View testID={tid('message-outgoing-bubble')} class={`bg-user-bubble rounded-2xl ${layoutSpace.rowPad}`} style={{alignSelf:'flex-end',borderBottomRightRadius:5,maxWidth:'100%',minWidth:0,...userBubbleSurface()}}>
                  {outgoingBody()}
                </View>
              </If>
              {p.attachments?.()}
            </View>
          }>
            <AppPopover
              open={bubbleMenuOpen()}
              onOpenChange={e=>{
                if(e.reason==='triggerPress')return;
                bubbleMenuOpen.set(e.open);
              }}
              placement="top"
              align="end"
              offset={space.sm}
              margin={space.md}
              padding={space.xs}
              popupStyle={{borderRadius:radius.popup}}
              style={{maxWidth:'100%',minWidth:0}}
              trigger={
                <View style={{maxWidth:'100%',minWidth:0}}>
                  <View
                    testID={tid('message-outgoing-bubble')}
                    onLongPress={openBubbleMenu}
                    class="bg-user-bubble rounded-2xl px-4 py-2"
                    style={{borderBottomRightRadius:5,maxWidth:'100%',minWidth:0,...userBubbleSurface()}}>
                    <If when={!!p.body}>{outgoingBody()}</If>
                    {p.attachments?.(openBubbleMenu)}
                  </View>
                </View>
              }>
              <View testID={tid('message-bubble-menu')} class="flex-row items-center gap-1">
                <If when={!!p.body || !p.onReuse}>
                  <Button
                    disabled={copying()}
                    accessibilityLabel={copying()?'正在复制':'复制内容'}
                    onPress={selectBubbleCopy}
                    class={`flex-row items-center justify-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} rounded-lg hover:bg-muted active:bg-accent disabled:opacity-45 ${focusRingClass}`}
                    activeStyle={copying()?undefined:pressScale()}
                    style={{minHeight:mobileTouchSize()??40,borderRadius:radius.md,...pressTransition()}}>
                    <Glyph name={copied()?'check':'copy'} size={15} tone={copied()?'success':'default'}/>
                    <Text class={`${typeClass.label} text-foreground`}>
                      {copying()?'正在复制':'复制'}
                    </Text>
                  </Button>
                </If>
                <If when={!!p.onReuse}>
                  <>
                    <If when={!!p.body}>
                      <View accessible={false} class="bg-border/75" style={{width:1,height:16}}/>
                    </If>
                    <Button
                      disabled={reuseDisabled()}
                      accessibilityLabel="放入输入框编辑"
                      onPress={selectBubbleReuse}
                      class={`flex-row items-center justify-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} rounded-lg hover:bg-muted active:bg-accent disabled:opacity-45 ${focusRingClass}`}
                      activeStyle={reuseDisabled()?undefined:pressScale()}
                      style={{minHeight:mobileTouchSize()??40,borderRadius:radius.md,...pressTransition()}}>
                      <Glyph name="reuse" size={15} tone={reuseDisabled()?'muted':'default'}/>
                      <Text class={typeClass.label} classList={{'text-muted-foreground':reuseDisabled(),'text-foreground':!reuseDisabled()}}>
                        填入草稿
                      </Text>
                    </Button>
                  </>
                </If>
              </View>
            </AppPopover>
          </If>
        </View>
      </View>
      <If when={!p.mobile || !!p.meta || !!p.time || !!p.footerEnd}>
        <View testID={tid('message-outgoing-footer')} class="flex-row flex-wrap items-center justify-end gap-2" style={{maxWidth:'100%',minWidth:0,minHeight:p.mobile?16:24}}>
          <If when={!p.mobile}>{actionBar()}</If>
          <If when={p.meta}>{meta=><Text class="text-muted-foreground" style={{...chatType.meta,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{meta()}</Text>}</If>
          <If when={p.time}>{time=><Text testID={tid('message-outgoing-time')} class="shrink-0 text-muted-foreground" style={metaTabular}>{time()}</Text>}</If>
          <If when={!!p.footerEnd}>
            <View class="shrink-0">{p.footerEnd?.()}</View>
          </If>
        </View>
      </If>
    </View>
  </If>;
}
