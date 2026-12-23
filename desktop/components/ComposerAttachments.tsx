import {Animated,createAnimatedValue,effect,Image,reduceMotion,Text,View,type CompositeAnimation} from 'nsh';
import {Button} from 'nsh/base';
import {draftAttachmentName,isDraftImageAttachment,mobileUploadPrefix,repoFilePrefix} from '../../shared/chat';
import {Action,AppProgress,Glyph,focusRingClass,hapticImpact,layoutSpace,mobileTouchSize,pressScale,pressTransition,radius,softShadow,space,spring,tabular,tooltip,typeClass} from '../../shared/ui';
import type {OpenPreviewFn,PreviewImage} from './AttachmentPreviewDialog';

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
        <Action variant="ghost" size="sm" centered touch={p.touch()} label="取消上传" onPress={p.onCancel}/>
      </View>
    </View>
  </If>;
}

export function ComposerAttachments(p:{
  files:()=>string[];
  previews:()=>Record<string,string>;
  compact:()=>boolean;
  disabled:()=>boolean;
  onPreview:OpenPreviewFn;
  onRemove:(file:string)=>void;
}){
  function openDraftImagePreview(targetFile:string){
    const previews=p.previews();
    const images:PreviewImage[]=p.files()
      .filter(f=>isDraftImageAttachment(f) || !!previews[f])
      .map(f=>({name:draftAttachmentName(f),path:f,thumbnail:previews[f]}));
    const index=images.findIndex(img=>img.path===targetFile);
    if(index>=0)p.onPreview(images,index);
  }
  const thumbSize=()=>p.compact()?68:60;
  const badgeSize=()=>p.compact()?22:20;
  const badgeInset=()=>p.compact()?space.sm:space.xs;
  const touchSlop=()=>{
    const touch=mobileTouchSize();
    return touch
      ? {top:6,bottom:4,left:4,right:6}
      : p.compact()
        ? {top:4,bottom:4,left:2,right:4}
        : {top:3,bottom:3,left:2,right:3};
  };
  return <If when={p.files().length>0}>
    <View testID="composer-attachments" class="flex-row flex-wrap items-center gap-2 px-1 py-1">
      <Each of={p.files()} key={file=>file}>
        {file=>{
          const name=()=>draftAttachmentName(file());
          const hintPath=()=>file().startsWith(repoFilePrefix) || file().startsWith(mobileUploadPrefix)?name():file();
          const isImg=()=>isDraftImageAttachment(file()) || !!p.previews()[file()];
          const preview=()=>p.previews()[file()];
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
                Animated.timing(chipOpacity,{toValue:1,duration:150,easing:'easeOut'}),
                Animated.spring(chipScale,{toValue:1,...spring.snappy})
              ]);
              void anim.start();
            });
            return ()=>{active=false;anim?.stop();};
          });
          const chipMotion=()=>reduceMotion()?{}:{opacity:chipOpacity,transform:[{scale:chipScale}]};
          return <If when={isImg()} else={
            <View class="flex-row items-center gap-1 bg-secondary"
              style={{
                maxWidth:'100%',
                minHeight:p.compact()?28:26,
                paddingLeft:space.sm,paddingRight:space.xs,paddingVertical:space.xs,
                borderRadius:radius.composerInner,
                ...chipMotion()
              }}>
              <Glyph name="file" size={13} tone="muted"/>
              <Text tooltip={tooltip(hintPath())} class={`${typeClass.caption} font-medium text-foreground/90`}
                style={{flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                {name()}
              </Text>
              <Button accessibilityLabel={'移除 '+name()} accessibilityHint={'从草稿中移除 '+hintPath()}
                tooltip={tooltip('移除 '+name())} disabled={p.disabled()} hitSlop={touchSlop()}
                onPress={()=>{if(!p.disabled()){hapticImpact('light');p.onRemove(file());}}}
                class={'items-center justify-center rounded-full hover:bg-accent active:bg-accent disabled:opacity-45 '+focusRingClass}
                activeStyle={pressScale(true)}
                style={{width:badgeSize(),height:badgeSize(),flexShrink:0,...pressTransition(true)}}>
                <Glyph name="close" size={11} tone="muted"/>
              </Button>
            </View>
          }>
            <View class="relative" style={{paddingTop:badgeInset(),paddingRight:badgeInset(),...chipMotion()}}>
              <Button class={'rounded-[10px] bg-secondary overflow-hidden '+focusRingClass}
                accessibilityLabel={'预览图片 '+name()} tooltip={tooltip('预览图片 '+name())}
                onPress={()=>openDraftImagePreview(file())} activeStyle={pressScale()}
                style={{width:thumbSize(),height:thumbSize(),...pressTransition()}}>
                <If when={preview()} else={
                  <View class="flex-1 w-full items-center justify-center gap-1 p-1">
                    <Glyph name="image" size={p.compact()?20:18} tone="muted"/>
                    <Text class={`w-full text-center ${typeClass.micro} text-muted-foreground`}
                      style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {name()}
                    </Text>
                  </View>
                }>
                  {src=><Image src={src()} style={{width:thumbSize(),height:thumbSize(),objectFit:'cover'}}/>}
                </If>
              </Button>
              <Button accessibilityLabel={'移除 '+name()} accessibilityHint={'移除图片 '+name()}
                tooltip={tooltip('移除 '+name())} disabled={p.disabled()} hitSlop={touchSlop()}
                onPress={()=>{if(!p.disabled()){hapticImpact('light');p.onRemove(file());}}}
                class={'items-center justify-center rounded-full bg-primary hover:bg-primary-hover active:bg-primary-active disabled:opacity-45 '+focusRingClass}
                activeStyle={pressScale(true)}
                style={{
                  position:'absolute',top:0,right:0,
                  width:badgeSize(),height:badgeSize(),
                  boxShadow:softShadow(),
                  ...pressTransition(true)
                }}>
                <Glyph name="close" size={p.compact()?11:10} tone="primary"/>
              </Button>
            </View>
          </If>;
        }}
      </Each>
    </View>
  </If>;
}
