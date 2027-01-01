import {Animated,batch,cleanup,computed,createAnimatedValue,createMotion,effect,keyboardFrame,lifecycle,linkedSignal,motions,reduceMotion,safeArea,signal,Text,untracked,View,windowSize,type CompositeAnimation,type JSX} from 'nsh';
import {Button} from 'nsh/base';
import {MobileNative} from 'avaloon-mobile-native';
import type {LanDiscoveredPeer} from '../shared/remote-protocol';
import {
  Action,AppInput,AppScroll,Collapsible,EmptyState,Spinner,StatusDot,StatusHint,captionClass,codeFont,createDelayedReveal,focusRingClass,hapticImpact,headingClass,layoutSpace,mobileControlMetrics,mobileMinimalCardSurface,mobileTouchSize,motion,pairingCodeType,pressScale,pressTransition,space,spring,tabular,textScale,typeClass
} from '../shared/ui';
import {MobileActivity} from './MobileActivity';
import {parsePairingToken} from './pairing';

export type PairingStage=''|'scan'|'album'|'code'|'connecting'|'lan';

const fieldClass=`bg-background border border-input focus:border-ring rounded-[12px] ${layoutSpace.rowPad} ${typeClass.body} text-foreground`;
const pairingSteps={
  lan:{label:'正在申请配对',description:'请保持两端在同一局域网。'},
  connecting:{label:'正在连接 PC',description:'建立加密连接后请核对校验码。'},
  code:{label:'正在验证短码',description:'通过远端域名获取配对信息。'},
  album:{label:'正在识别二维码',description:'从所选图片读取配对信息。'}
};

export function PairingView(p:{pending:string;stage:PairingStage;message:string;scan:()=>void;album:()=>void;
  paired:(pc:string)=>boolean;nearby:(peer:LanDiscoveredPeer)=>void;
  scanner:(()=>JSX.Element)|null;cameraReady:boolean;cameraError:string;
  redeem:(domain:string,code:string)=>void;cancel:()=>void;cancelable:boolean;footer?:()=>JSX.Element}){
  const expanded=signal(false),domain=signal(''),code=signal(''),directToken=signal('');
  const discoveryActive=computed(()=>!p.stage && lifecycle()==='active');
  const peers=linkedSignal<LanDiscoveredPeer[]>(()=>{void discoveryActive();return [];});
  const discovering=linkedSignal(()=>{void discoveryActive();return false;});
  const discoveredOnce=linkedSignal(()=>{void discoveryActive();return false;});
  const discoveryError=signal(false);
  const nearby=()=>peers().filter(peer=>!p.paired(peer.pcId));
  const showInitialDiscovery=createDelayedReveal(()=>!discoveredOnce() && !discoveryError() && discovering());
  const refresh=signal(0);
  effect(()=>{
    if(!discoveryActive())return;
    refresh();
    let stopped=false,timer:ReturnType<typeof setTimeout>|undefined;
    async function discover(){
      if(stopped)return;
      discovering.set(true);
      try{
        const result=await MobileNative.discoverLanPeers();
        if(stopped)return;
        batch(()=>{peers.set(result);discoveryError.set(false);});
      }catch{
        if(stopped)return;
        batch(()=>{peers.set([]);discoveryError.set(true);});
      }finally{
        if(!stopped){
          batch(()=>{
            discovering.set(false);
            discoveredOnce.set(true);
          });
          timer=setTimeout(discover,8000);
        }
      }
    }
    queueMicrotask(()=>{void discover();});
    return ()=>{stopped=true;if(timer!==undefined)clearTimeout(timer);};
  });
  const fieldStyle=()=>({minHeight:mobileTouchSize()??44});
  const codeReady=()=>MobileNative.isValidShortCode(code());
  const canSubmit=()=>!p.stage && (!!directToken() || (!!domain() && codeReady()));
  const frameSize=()=>Math.min(296,windowSize().width-safeArea().left-safeArea().right-space.xl*2,Math.max(192,windowSize().height*0.4));
  const keyboardOpen=computed(()=>keyboardFrame().height>0);
  const fixedFooter=()=>!!p.footer && !p.stage && !keyboardOpen() && windowSize().height>windowSize().width;
  const frameFade=()=>({transitionProperty:'opacity',transitionDuration:reduceMotion()?0:motion.fast});
  const corner=()=>'absolute w-6 h-6 '+(p.pending?'border-warning':'border-muted-foreground');
  const sasScale=createAnimatedValue(1);
  const sasOpacity=createAnimatedValue(1);
  let lastPending=untracked(()=>p.pending);
  let sasDirty=false;
  let viewDisposed=false;
  let msgMotionActive=false;
  const msgMotion=createMotion();
  cleanup(()=>{
    viewDisposed=true;
    if(msgMotionActive){
      msgMotionActive=false;
      queueMicrotask(()=>msgMotion.stop());
    }
  });
  effect(()=>{
    const codeText=p.pending;
    const reduced=reduceMotion();
    if(!codeText){
      lastPending='';
      return;
    }
    if(reduced){
      if(codeText!==lastPending){
        lastPending=codeText;
        hapticImpact('rigid');
      }
      if(sasDirty){
        let active=true;
        queueMicrotask(()=>{
          if(!active || viewDisposed)return;
          sasDirty=false;
          sasScale.set(1);sasOpacity.set(1);
        });
        return ()=>{active=false;};
      }
      return;
    }
    if(codeText===lastPending)return;
    lastPending=codeText;
    hapticImpact('rigid');
    let active=true;
    let anim:CompositeAnimation|null=null;
    queueMicrotask(()=>{
      if(!active || viewDisposed)return;
      sasDirty=true;
      sasScale.set(0.92);sasOpacity.set(0);
      anim=Animated.parallel([
        Animated.timing(sasOpacity,{toValue:1,duration:motion.fast,easing:'easeOut'}),
        Animated.spring(sasScale,{toValue:1,...spring.snappy})
      ]);
      void anim.start();
    });
    return ()=>{active=false;anim?.stop();};
  });
  let lastMsg=untracked(()=>p.message);
  effect(()=>{
    const msg=p.message;
    const reduced=reduceMotion();
    if(!msg || reduced){
      if(!msg)lastMsg='';
      else lastMsg=msg;
      if(msgMotionActive){
        let active=true;
        queueMicrotask(()=>{
          if(!active || viewDisposed || !msgMotionActive)return;
          msgMotionActive=false;
          msgMotion.stop();
        });
        return ()=>{active=false;};
      }
      return;
    }
    if(msg===lastMsg)return;
    lastMsg=msg;
    let active=true;
    queueMicrotask(()=>{
      if(!active || viewDisposed)return;
      msgMotionActive=true;
      void msgMotion.play(motions.headShake,{duration:motion.base});
    });
    return ()=>{
      active=false;
      if(msgMotionActive){
        msgMotionActive=false;
        queueMicrotask(()=>msgMotion.stop());
      }
    };
  });

  function applyToken(raw:string):boolean{
    const trimmed=raw.trim();
    const parsed=parsePairingToken(trimmed);
    if(!parsed)return false;
    if(parsed.kind==='short_code'){
      batch(()=>{
        directToken.set('');
        domain.set(parsed.host);
        code.set(parsed.code);
      });
      return true;
    }
    batch(()=>{
      directToken.set(trimmed);
      domain.set(parsed.host);
      code.set(trimmed);
    });
    return true;
  }

  function onDomainChange(raw:string){
    if(applyToken(raw))return;
    batch(()=>{
      if(directToken())directToken.set('');
      domain.set(raw.trim());
    });
  }

  function onCodeChange(raw:string){
    if(applyToken(raw))return;
    const trimmed=raw.trim();
    const lower=trimmed.toLowerCase();
    // Keep raw token text intact while typing or pasting a unified pairing token before completion.
    const typingToken=trimmed.includes(':') || trimmed.includes('#') || trimmed.includes('/')
      || (lower.length>6 && ('avaloon1:'.startsWith(lower) || 'avaloon://pair'.startsWith(lower)));
    batch(()=>{
      directToken.set('');
      code.set(typingToken?trimmed:raw.replace(/\s+/g,'').toUpperCase().slice(0,6));
    });
  }

  const content=<AppScroll testID="pairing-scroll" class="flex-1 bg-background" style={{minHeight:0}} keyboardShouldPersistTaps="handled"
    contentStyle={{
      flexGrow:1,
      gap:space.lg,
      paddingTop:Math.max(safeArea().top+space.xl,(windowSize().height+safeArea().top-safeArea().bottom-frameSize())/2-(p.pending || p.stage==='scan'?50:210)),
      paddingBottom:fixedFooter()?space.sm:(keyboardOpen()?0:safeArea().bottom)+space.lg,
      paddingLeft:safeArea().left,
      paddingRight:safeArea().right
    }}>
    <View class={`px-5 ${layoutSpace.sectionGapMobile}`} style={{maxWidth:400,width:'100%',alignSelf:'center'}}>
      <Text role="header" accessibilityLevel={1} class={`text-center ${typeClass.display} text-foreground`}>
        {p.pending?'核对校验码':'连接 PC 工作台'}
      </Text>
      <View testID="pairing-frame" class="relative items-center justify-center"
        style={{width:frameSize(),minHeight:frameSize(),alignSelf:'center',...mobileMinimalCardSurface({radius:24})}}>
        <If when={p.pending}>{sas=><View style={reduceMotion()?undefined:{opacity:sasOpacity,transform:[{scale:sasScale}]}}>
          <Text accessibilityLabel={'校验码 '+sas().split('').join(' ')}
            class="text-foreground" style={{...codeFont,...tabular,...pairingCodeType,letterSpacing:2}}>
            {sas().slice(0,3)+' '+sas().slice(3)}
          </Text>
        </View>}</If>
        <If when={p.stage==='scan'}>
          <View testID="pairing-preview" class="absolute inset-2 rounded-[16px] overflow-hidden" style={{opacity:p.cameraReady?1:0,...frameFade()}}>
            <If when={p.scanner}>{render=>render()()}</If>
          </View>
          <View class={`absolute inset-2 items-center justify-center ${layoutSpace.inlineGap}`}
            accessibilityElementsHidden={p.cameraReady}
            importantForAccessibility={p.cameraReady?'no-hide-descendants':'auto'}
            style={{pointerEvents:'none',opacity:p.cameraReady?0:1,...frameFade()}}>
            <If when={!p.cameraReady}><Spinner size={22} tone="default" intensity="subtle"/></If>
            <Text accessibilityLiveRegion="polite" class={`${typeClass.title} text-foreground`}>正在打开相机</Text>
          </View>
        </If>
        <If when={!p.stage && !p.pending}>
          <If when={p.cameraError} else={
            <Button accessibilityLabel="扫码连接" accessibilityHint="在 PC 远程访问设置中生成二维码" onPress={p.scan}
              activeStyle={pressScale()}
              style={{flexGrow:1,...pressTransition()}}
              class={`self-stretch m-2 items-center justify-center ${layoutSpace.cardGap} px-6 py-4 rounded-[16px] active:bg-muted/60 ${focusRingClass}`}>
              <Text class={`${typeClass.display} text-foreground`}>扫码连接</Text>
              <Text class={`${captionClass} text-center`}>在 PC 远程访问设置中生成二维码。</Text>
            </Button>
          }>{reason=><View class={`items-center ${layoutSpace.cardGap} p-5`} style={{maxWidth:'100%'}}>
            <Text accessibilityLiveRegion="polite" class={`text-center ${typeClass.label} text-destructive`}>{reason()}</Text>
            <Action size="lg" touch centered variant="primary" label="重新扫码" onPress={p.scan}/>
          </View>}</If>
        </If>
        <If when={p.pending || !p.stage || p.stage==='scan'?null:pairingSteps[p.stage]}>{step=>
          <View class="w-full items-center px-5">
            <MobileActivity label={step().label} description={step().description}/>
          </View>
        }</If>
        <View accessible={false} style={{pointerEvents:'none'}} class={corner()+' top-3.5 left-3.5 border-t-[3px] border-l-[3px] rounded-tl-[10px]'}/>
        <View accessible={false} style={{pointerEvents:'none'}} class={corner()+' top-3.5 right-3.5 border-t-[3px] border-r-[3px] rounded-tr-[10px]'}/>
        <View accessible={false} style={{pointerEvents:'none'}} class={corner()+' bottom-3.5 left-3.5 border-b-[3px] border-l-[3px] rounded-bl-[10px]'}/>
        <View accessible={false} style={{pointerEvents:'none'}} class={corner()+' bottom-3.5 right-3.5 border-b-[3px] border-r-[3px] rounded-br-[10px]'}/>
      </View>
      <If when={p.pending} else={
        <View class={layoutSpace.inlineGap}>
          <Action size="lg" touch fullWidth centered label="从相册识别二维码" variant="secondary"
            busy={p.stage==='album'} busyLabel="正在识别" disabled={!!p.stage} onPress={p.album}/>
          <Collapsible open={expanded()} reveal revealSpring={spring.fluid} content={
            <View class="pt-2">
              <View class={`${layoutSpace.cardPadMobile} ${layoutSpace.sectionGapMobile}`} style={mobileMinimalCardSurface()}>
                <View class={layoutSpace.tightGap}>
                  <Text class={`${typeClass.label} text-muted-foreground`}>远端域名</Text>
                  <AppInput variant="plain" class={fieldClass} accessibilityLabel="远端域名" placeholder="pc.example.com 或粘贴配对口令"
                    readonly={!!p.stage} keyboardType="url" autoCapitalize="none" autoCorrect={false} spellCheck={false}
                    value={domain()} onChange={e=>onDomainChange(e.value)} style={fieldStyle()}/>
                </View>
                <View class={layoutSpace.tightGap}>
                  <View class={`flex-row items-center justify-between ${layoutSpace.inlineGap}`}>
                    <Text class={`${typeClass.label} text-muted-foreground`} style={{flexShrink:1,minWidth:0}}>六位短码或配对口令</Text>
                    <If when={!!directToken()} else={
                      <If when={!!code() && !codeReady()}>
                        <Text class={captionClass} style={{...tabular,flexShrink:0}}>{code().length+' / 6 位'}</Text>
                      </If>
                    }>
                      <Text class={`${typeClass.label} text-success`} style={{flexShrink:0}}>已识别口令</Text>
                    </If>
                  </View>
                  <AppInput variant="plain" class={fieldClass} accessibilityLabel="六位短码或配对口令" placeholder="A7K9M2 或 avaloon1:域名#短码"
                    readonly={!!p.stage} keyboardType="ascii-capable" autoCapitalize="characters" autoCorrect={false} spellCheck={false}
                    value={code()} onChange={e=>onCodeChange(e.value)}
                    style={{...fieldStyle(),letterSpacing:code().length<=6?2:0,...codeFont,...tabular}}/>
                </View>
                <Action size="lg" touch fullWidth centered label="发起配对" variant="secondary"
                  busy={p.stage==='code'} busyLabel="正在配对" disabled={!canSubmit()} onPress={()=>p.redeem(domain(),directToken()||code())}/>
              </View>
            </View>
          }>
            <Action size="md" touch fullWidth centered label="使用短码连接" variant="text" expanded={expanded()}
              trailingIcon={expanded()?'chevronUp':'chevronDown'} disabled={!!p.stage}
              onPress={()=>expanded.set(!expanded())}/>
          </Collapsible>
        </View>
      }>
        <Text class={`${captionClass} text-center`}>两端六位数字一致后，在 PC 上授权。</Text>
        <StatusHint label="等待 PC 授权" description="数字不一致时，请拒绝授权并重新配对。"
          style={{alignSelf:'center'}} trigger={
            <View class={`flex-row items-center justify-center ${layoutSpace.inlineGap}`} style={{minHeight:mobileControlMetrics.sm.minHeight}}>
              <StatusDot tone="warning" activity="waiting" intensity="strong"/>
              <Text accessibilityLiveRegion="polite" class={captionClass}>等待 PC 授权</Text>
            </View>
          }/>
      </If>
      <If when={p.message}>{msg=><View style={reduceMotion()?undefined:msgMotion.style}>
        <View class={layoutSpace.rowPad} style={mobileMinimalCardSurface({tone:'danger',radius:16})}>
          <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>{msg()}</Text>
        </View>
      </View>}</If>
      <If when={!p.stage}>
        <View class={layoutSpace.inlineGap}>
          <View class={`flex-row flex-wrap items-center justify-between ${layoutSpace.inlineGap}`}>
            <Text role="header" accessibilityLevel={2} class={headingClass} style={{minWidth:0,flexShrink:1}}>附近的 PC</Text>
            <Action touch centered variant="text" label="刷新" disabled={discovering()} busy={discoveredOnce() && discovering()} busyLabel="搜索中" onPress={()=>refresh.set(refresh()+1)}/>
          </View>
          <If when={nearby().length} else={
            <If when={discoveryError()} else={
              <If when={!discoveredOnce()} else={
                <View style={mobileMinimalCardSurface()}>
                  <EmptyState compact align="start" title="未找到附近的 PC" description="请接入同一局域网并开启 PC 远程访问。"/>
                </View>
              }>
                <If when={showInitialDiscovery()}>
                  <View class={`flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.cardPadMobile}`} style={mobileMinimalCardSurface()}>
                    <View class="shrink-0"><StatusDot tone="primary" activity="running"/></View>
                    <Text accessibilityLiveRegion="polite" class={captionClass} style={{minWidth:0,flexShrink:1}}>正在搜索附近的 PC</Text>
                  </View>
                </If>
              </If>
            }>
              <View class={`flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad}`} style={mobileMinimalCardSurface({tone:'danger',radius:16})}>
                <View class="shrink-0"><StatusDot tone="danger"/></View>
                <Text accessibilityLiveRegion="polite" class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0}}>搜索失败，请检查本地网络权限后刷新。</Text>
              </View>
            </If>
          }>
            <View class="px-4" style={mobileMinimalCardSurface()}>
              <Each of={nearby()} key={peer=>peer.pcId}>{(peer,idx)=>
                <View class={`flex-row flex-wrap items-center justify-end ${layoutSpace.inlineGap} py-3`} classList={{'border-t border-border/50':idx()>0}}>
                  <View class={layoutSpace.tightGap} style={{minWidth:0,flexGrow:1,flexShrink:1,flexBasis:Math.round(168*textScale())}}>
                    <Text class={headingClass}>{peer().name}</Text>
                    <Text class={captionClass} style={{...codeFont,...tabular}}>{new URL(peer().endpoint).host}</Text>
                    <Text class={captionClass} style={{...codeFont,...tabular}}>{'指纹 '+peer().pkFingerprint}</Text>
                  </View>
                  <Action touch centered variant="secondary" label="申请配对" hint={peer().name} onPress={()=>p.nearby(peer())}/>
                </View>}
              </Each>
            </View>
          </If>
        </View>
      </If>
      <If when={p.cancelable || !!p.stage || !!p.pending}>
        <Action size="md" touch fullWidth centered label={p.stage==='scan'?'取消扫码':'取消配对'} variant="text" onPress={p.cancel}/>
      </If>
    </View>
    <If when={!p.stage && !fixedFooter()}>{p.footer?.()}</If>
  </AppScroll>;
  return <>
    {content}
    <If when={fixedFooter()}>
      <View class="pt-2" style={{paddingBottom:safeArea().bottom+space.sm,paddingLeft:safeArea().left,paddingRight:safeArea().right}}>
        {p.footer?.()}
      </View>
    </If>
  </>;
}
