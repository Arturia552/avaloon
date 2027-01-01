import {cleanup,computed,keyboardFrame,platform,signal,Text,untracked,View,type ViewStyle} from 'nsh';
import {Application} from 'nsh/desktop';
import {readFile,stat} from 'fs/promises';
import {MobileNative} from 'avaloon-mobile-native';
import type {RepoStore} from '../desktop/store/repoStore';
import {Action,captionClass,confirmAlert,layoutSpace,pushToast,space,tabular} from '../shared/ui';

async function readSharedText(path:string){
  if(platform.os==='android')return MobileNative.readAndroidSharedText(path);
  const file=path.replace(/^\/var\//,'/private/var/');
  if((await stat(file)).size>100_000)throw Error('分享文件过大');
  return readFile(file,'utf8');
}

export function createTextShares(){
  const pending=signal<{text:string;path?:string}[]>([]);
  const reading=new Set<string>();
  let queue=Promise.resolve(),closed=false;
  cleanup(()=>{closed=true;});
  function receive({text}:{text:string}){
    if(!text.trim())return;
    queue=queue.then(()=>{
      if(!closed)pending.update(items=>[...items,{text}]);
    });
  }
  function receiveFiles({paths}:{paths:readonly string[]}){
    for(const path of paths){
      if(reading.has(path) || untracked(pending).some(item=>item.path===path))continue;
      reading.add(path);
      queue=queue.then(async()=>{
        if(closed)return;
        try{
          const text=(await readSharedText(path)).replace(/^\uFEFF/,'');
          if(!text.trim() || text.includes('\0'))throw Error('无效的分享文本');
          if(!closed)pending.update(items=>[...items,{text,path}]);
        }catch{
          if(!closed)pushToast('无法读取分享文件，请选择 100 KB 以内的 UTF-8 文本','warning');
        }finally{
          reading.delete(path);
        }
      });
    }
  }
  if(platform.os==='android')cleanup(Application.on('openText',receive));
  if(platform.os==='android' || platform.os==='ios')cleanup(Application.on('openFiles',receiveFiles));
  return {pending,receive};
}

export type TextShares=ReturnType<typeof createTextShares>;

export function TextShareBar(p:{shares:TextShares;repo?:RepoStore;pcName?:string;choose?:()=>void}){
  const pending=()=>p.shares.pending();
  const repo=()=>p.repo;
  const keyboardOpen=computed(()=>keyboardFrame().height>0);
  let closed=false,reviewing=false;
  cleanup(()=>{closed=true;});
  function hint(){
    const currentRepo=repo();
    if(!currentRepo || currentRepo.disconnected())return '连接 PC 后可导入草稿';
    if(!currentRepo.repos().length)return '请先在 PC 上添加仓库';
    if(!currentRepo.activeRepo())return '请选择仓库和会话';
    if(currentRepo.readOnly())return '请选择可编辑的会话';
    if(!currentRepo.canAppendDraftText())return '当前会话暂不可用';
    return '可追加到当前会话草稿';
  }
  async function review(){
    const shares=p.shares;
    const item=shares.pending()[0];
    if(!item || reviewing)return;
    reviewing=true;
    try{
      const currentRepo=repo();
      const key=currentRepo?.canAppendDraftText()?currentRepo.draftKey():null;
      const target=key && currentRepo
        ? [p.pcName,currentRepo.activeRepo(),currentRepo.selectedRequirement()?.goal || '新会话','保留已有内容，不会自动发送。'].join('\n')
        : hint();
      const preview=item.text.length>300?item.text.slice(0,300)+'...':item.text;
      const result=await confirmAlert({
        title:'分享的文本',description:target+'\n\n'+preview,
        actions:[
          {id:'later',label:'稍后',role:'cancel'},
          {id:'discard',label:'丢弃',role:'destructive'},
          ...(key?[{id:'append',label:'追加到草稿'}]:[])
        ]
      });
      if(closed || p.shares!==shares || shares.pending()[0]!==item)return;
      if(result.action==='append' && key){
        const latestRepo=repo();
        if(latestRepo!==currentRepo || !latestRepo?.appendDraftText(key,item.text)){
          pushToast('会话状态已变化，请重新选择','warning');
          return;
        }
      }else if(result.action!=='discard')return;
      shares.pending.update(items=>items.slice(1));
    }catch{
      pushToast('无法处理分享，请重试','warning');
    }finally{
      reviewing=false;
    }
  }
  const barStyle=():ViewStyle=>repo()
    ? {paddingBottom:keyboardOpen()?space.sm:`calc(env(safe-area-inset-bottom) + ${space.sm}px)`}
    : {
      paddingLeft:`calc(env(safe-area-inset-left) + ${space.md}px)`,
      paddingRight:`calc(env(safe-area-inset-right) + ${space.md}px)`
    };
  return <If when={pending().length>0}>
    <View class={`flex-row flex-wrap items-center justify-between border-t border-border/60 bg-card ${layoutSpace.rowPad} ${layoutSpace.inlineGap}`}
      style={barStyle()}>
      <Text accessibilityLiveRegion="polite" class={`flex-1 ${captionClass}`} style={{...tabular,minWidth:140,maxWidth:'100%'}}>{`${pending().length} 条分享待处理，${hint()}`}</Text>
      <View class={`flex-row flex-wrap items-center ${layoutSpace.inlineGap}`} style={{flexShrink:0}}>
        <If when={!!p.choose && !!repo()?.repos().length}>
          <Action touch variant="ghost" label="选择会话" onPress={()=>p.choose?.()}/>
        </If>
        <Action touch variant="secondary" label="查看分享" onPress={()=>void review()}/>
      </View>
    </View>
  </If>;
}
