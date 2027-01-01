import {Animated,createAnimatedValue,effect,Image,reduceMotion,Text,View,type CompositeAnimation} from 'nsh';
import {Button} from 'nsh/base';
import {Action,AppProgress,Glyph,focusRingClass,hapticImpact,layoutSpace,mobileTouchSize,motion,pressScale,pressTransition,radius,softShadow,space,spring,tabular,tooltip,typeClass} from '../../shared/ui';
import {
  buildDraftAttachmentViewModel,buildDraftPreviewRequest,
  type OpenPreviewFn
} from '../store/mediaPlayback';

export function ComposerUploadStatus(p:{
  active:()=>boolean;
  status:()=>string;
  touch:()=>boolean;
  onCancel:()=>void;
}){
  const label=()=>p.status()||'附件上传中';
  return <If when={p.active()}>
    <View testID="composer-upload-status" class={`flex-row items-center ${layoutSpace.inlineGap} rounded-xl bg-secondary ${layoutSpace.rowPad}`} style={{minWidth:0}}>
      <View class="flex-1 gap-1" style={{minWidth:0}}>
        <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} font-medium text-foreground`}
          style={{...tabular,numberOfLines:1,textOverflow:'ellipsis'}}>
          {label().replace(/^正在/,'')}
        </Text>
        <AppProgress indeterminate tone="primary" accessibilityLabel={label()} class="w-full"/>
      </View>
      <View style={{flexShrink:0}}>
        <Action variant="ghost" size={p.touch()?'md':'sm'} centered touch={p.touch()} label="取消上传" onPress={p.onCancel}/>
      </View>
    </View>
  </If>;
}

export function ComposerAttachments(p:{
  files:()=>string[];
  limit?:number;
  previews:()=>Record<string,string>;
  compact:()=>boolean;
  disabled:()=>boolean;
  onPreview:OpenPreviewFn;
  onRemove:(file:string)=>void;
}){
  function openDraftPreview(targetFile:string){
    const req=buildDraftPreviewRequest(p.files(),p.previews(),targetFile);
    if(req)p.onPreview(req.images,req.initialIndex);
  }
  const thumbSize=()=>p.compact()?68:60;
  const touch=mobileTouchSize();
  const badgeSize=()=>touch??(p.compact()?22:20);
  const badgeInset=()=>p.compact()?space.sm:space.xs;
  const touchSlop=()=>touch?undefined:p.compact()
    ? {top:4,bottom:4,left:2,right:4}
    : {top:3,bottom:3,left:2,right:3};
  const visibleFiles=()=>p.limit===undefined?p.files():p.files().slice(0,p.limit);
  return <If when={visibleFiles().length>0}>
    <View testID="composer-attachments" class="flex-row flex-wrap items-center gap-1" style={{maxWidth:'100%'}}>
      <Each of={visibleFiles()} key={file=>file}>
        {(file,index)=>{
          const vm=()=>buildDraftAttachmentViewModel(file(),p.previews()[file()]);
          const isImg=()=>vm().kind==='image';
          const isMedia=()=>vm().kind==='audio' || vm().kind==='video';
          const chipOpacity=createAnimatedValue(1);
          const chipScale=createAnimatedValue(1);
          let entered=false;
          effect(()=>{
            if(entered)return;
            entered=true;
            if(reduceMotion())return;
            let active=true;
            let anim:CompositeAnimation|null=null;
            queueMicrotask(()=>{
              if(!active)return;
              chipOpacity.set(0);chipScale.set(0.88);
              anim=Animated.parallel([
                Animated.timing(chipOpacity,{toValue:1,duration:motion.reveal,easing:'easeOut'}),
                Animated.spring(chipScale,{toValue:1,...spring.snappy})
              ]);
              void anim.start();
            });
            return ()=>{active=false;anim?.stop();};
          });
          const chipMotion=()=>reduceMotion()?{}:{opacity:chipOpacity,transform:[{scale:chipScale}]};
          return <If when={isImg()} else={
            <If when={isMedia()} else={
              <View class="flex-row items-center gap-1 bg-secondary"
                style={{
                  maxWidth:'100%',
                  minHeight:p.compact()?28:26,
                  paddingLeft:space.sm,paddingRight:space.xs,paddingVertical:touch?0:space.xs,
                  borderRadius:radius.composerInner,
                  ...chipMotion()
                }}>
                <View accessible={false} style={{flexShrink:0}}><Glyph name="file" size={13} tone="muted"/></View>
                <Text class={`${typeClass.caption} font-medium text-foreground/90`}
                  style={{flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {vm().name}
                </Text>
                <Button accessibilityLabel={vm().removeLabel} accessibilityHint={vm().removeHint}
                  tooltip={tooltip(vm().removeLabel)} disabled={p.disabled()} hitSlop={touchSlop()}
                  onPress={()=>{if(!p.disabled()){hapticImpact('light');p.onRemove(file());}}}
                  class={'items-center justify-center rounded-full hover:bg-accent active:bg-accent disabled:opacity-45 '+focusRingClass}
                  activeStyle={pressScale(true)}
                  style={{width:badgeSize(),height:badgeSize(),flexShrink:0,...pressTransition(true)}}>
                  <Glyph name="close" size={11} tone="muted"/>
                </Button>
              </View>
            }>
              <View testID={'composer-media-chip-'+index()}
                class="flex-row items-center gap-1 bg-secondary border border-border/70"
                style={{
                  maxWidth:touch?'100%':p.compact()?252:276,
                  minHeight:p.compact()?40:36,
                  paddingLeft:space.xs,paddingRight:space.xs,paddingVertical:touch?0:space.xs,
                  borderRadius:radius.composerInner,
                  ...chipMotion()
                }}>
                <Button
                  testID={'composer-media-preview-'+index()}
                  accessibilityLabel={vm().accessibilityLabel}
                  tooltip={tooltip(vm().accessibilityLabel)}
                  onPress={()=>openDraftPreview(file())}
                  class={'flex-1 flex-row items-center gap-2 px-1 py-1 rounded-lg hover:bg-accent/70 active:bg-accent '+focusRingClass}
                  activeStyle={pressScale()}
                  style={{minWidth:touch??0,minHeight:touch,...pressTransition()}}>
                  <View class="items-center justify-center rounded-lg bg-action-soft"
                    style={{width:p.compact()?30:26,height:p.compact()?30:26,flexShrink:0}}>
                    <Glyph name={vm().icon} size={p.compact()?15:14} tone="action-soft"/>
                  </View>
                  <View class="flex-1" style={{minWidth:0}}>
                    <Text class={`${typeClass.caption} font-medium text-foreground`}
                      style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {vm().name}
                    </Text>
                    <If when={vm().metaLabel}>
                      <Text class={`${typeClass.micro} text-muted-foreground`}
                        style={{...tabular,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {vm().metaLabel}
                      </Text>
                    </If>
                  </View>
                  <View style={{flexShrink:0,paddingRight:space.xs}}>
                    <Glyph name="play" size={10} tone="muted"/>
                  </View>
                </Button>
                <Button accessibilityLabel={vm().removeLabel} accessibilityHint={vm().removeHint}
                  tooltip={tooltip(vm().removeLabel)} disabled={p.disabled()} hitSlop={touchSlop()}
                  onPress={()=>{if(!p.disabled()){hapticImpact('light');p.onRemove(file());}}}
                  class={'items-center justify-center rounded-full hover:bg-accent active:bg-accent disabled:opacity-45 '+focusRingClass}
                  activeStyle={pressScale(true)}
                  style={{width:badgeSize(),height:badgeSize(),flexShrink:0,...pressTransition(true)}}>
                  <Glyph name="close" size={11} tone="muted"/>
                </Button>
              </View>
            </If>
          }>
            <View class={touch?'flex-row items-center gap-1 rounded-xl bg-secondary':'relative'}
              style={{...(touch?{}:{paddingTop:badgeInset(),paddingRight:badgeInset()}),...chipMotion()}}>
              <Button class={'rounded-[10px] bg-secondary overflow-hidden '+focusRingClass}
                accessibilityLabel={vm().accessibilityLabel}
                onPress={()=>openDraftPreview(file())} activeStyle={pressScale()}
                style={{width:thumbSize(),height:thumbSize(),...pressTransition()}}>
                <If when={vm().preview} else={
                  <View class="flex-1 w-full items-center justify-center gap-1 p-1">
                    <Glyph name="image" size={p.compact()?20:18} tone="muted"/>
                    <Text class={`w-full text-center ${typeClass.micro} text-muted-foreground`}
                      style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {vm().name}
                    </Text>
                  </View>
                }>
                  {src=><Image src={src()} style={{width:thumbSize(),height:thumbSize(),objectFit:'cover'}}/>}
                </If>
              </Button>
              <Button accessibilityLabel={vm().removeLabel} accessibilityHint={vm().removeHint}
                tooltip={tooltip(vm().removeLabel)} disabled={p.disabled()} hitSlop={touchSlop()}
                onPress={()=>{if(!p.disabled()){hapticImpact('light');p.onRemove(file());}}}
                class={'items-center justify-center rounded-full disabled:opacity-45 '+focusRingClass}
                classList={{'active:bg-accent':!!touch,'bg-primary hover:bg-primary-hover active:bg-primary-active':!touch}}
                activeStyle={pressScale(true)}
                style={{
                  ...(touch?{}:{position:'absolute' as const,top:0,right:0,boxShadow:softShadow()}),
                  width:badgeSize(),height:badgeSize(),
                  ...pressTransition(true)
                }}>
                <Glyph name="close" size={p.compact()?11:10} tone={touch?'muted':'primary'}/>
              </Button>
            </View>
          </If>;
        }}
      </Each>
    </View>
  </If>;
}
