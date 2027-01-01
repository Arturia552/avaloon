import {cleanup,computed,linkedSignal,reduceMotion,signal,Text,untracked,View} from 'nsh';
import {Action} from './Button';
import {AppDialog,useConfirmQueue} from './Dialog';
import {AppInput,AppScroll} from './Primitives';
import {captionClass,dialogStyles,layoutSpace,motion} from './tokens';

type ConfirmRequest=ReturnType<ReturnType<typeof useConfirmQueue>['current']>[number];

export function ConfirmDialogHost(){
  const queue=useConfirmQueue();
  const head=computed<ConfirmRequest|null>(()=>queue.current()[0]??null);
  const waitingReopen=signal(false);
  let lastClosing:ConfirmRequest|null=null;
  const closingRequest=linkedSignal<ConfirmRequest|null>(()=>{
    const req=head();
    if(req && !waitingReopen()){
      lastClosing=req;
      return req;
    }
    return lastClosing;
  });
  function clearClosingRequest(){
    lastClosing=null;
    closingRequest.set(null);
  }
  let reopenTimer:ReturnType<typeof setTimeout>|undefined;
  let handlingOpenChange=false;
  let closedDuringOpenChange=false;
  let readDismissValue:(()=>string|null)|null=null;

  function clearReopenTimer(){
    if(reopenTimer!==undefined){
      clearTimeout(reopenTimer);
      reopenTimer=undefined;
    }
  }

  function releaseReopen(){
    clearReopenTimer();
    if(untracked(waitingReopen))waitingReopen.set(false);
  }

  const open=computed(()=>!!head() && !waitingReopen());
  const active=computed<ConfirmRequest|null>(()=>{
    const next=head();
    if(next && !waitingReopen())return next;
    return reduceMotion()?null:closingRequest();
  });

  cleanup(()=>clearReopenTimer());

  const dialogLabel=()=>{
    const opts=active()?.options;
    if(!opts)return '';
    return opts.title || opts.description || opts.input?.placeholder || opts.actions[0]?.label || '';
  };
  const dialogDescription=()=>{
    const opts=active()?.options;
    return opts?.title?opts.description??undefined:undefined;
  };
  const shownItems=computed(()=>{
    const req=active();
    return req?[req]:[];
  });

  return <AppDialog open={open()} role="alertdialog" testID="confirm-dialog" backdropTestID="confirm-backdrop"
    accessibilityLabel={dialogLabel()} accessibilityDescription={dialogDescription()}
    closeOnEscape={active()?.options.closeOnEscape??false}
    closeOnBackdropPress={active()?.options.closeOnBackdropPress??false}
    onOpenChange={e=>{
      if(e.open)return;
      const req=untracked(head);
      if(!req)return;
      clearReopenTimer();
      const value=readDismissValue?readDismissValue():null;
      handlingOpenChange=true;
      closedDuringOpenChange=false;
      try{
        // Keep open=false committed before opening a queued confirmation after native dismissal.
        waitingReopen.set(true);
        queue.finish(req,{action:null,value});
      }finally{
        handlingOpenChange=false;
      }
      if(untracked(head)){
        reopenTimer=setTimeout(releaseReopen,closedDuringOpenChange || reduceMotion()?0:motion.base);
      }else{
        waitingReopen.set(false);
        if(closedDuringOpenChange)clearClosingRequest();
      }
    }}
    onClose={()=>{
      if(handlingOpenChange){
        closedDuringOpenChange=true;
        return;
      }
      releaseReopen();
      if(!untracked(open) && !untracked(head)){
        clearClosingRequest();
      }
    }}
    cardStyle={{...dialogStyles.form,width:400,maxHeight:'100%'}}>
    <Each of={shownItems()}>{item=>{
      const request=item();
      const {title,description,input,actions}=request.options;
      const label=title || description || input?.placeholder || actions[0].label;
      const value=signal(input?.defaultValue??'');
      const missing=()=>!!input?.required && !value();
      const submit=actions.findLast(action=>!action.role || action.role==='default');
      const finish=(action:string|null)=>queue.finish(request,{action,value:input?value():null});
      const dismissValue=()=>input?untracked(value):null;
      readDismissValue=dismissValue;
      cleanup(()=>{if(readDismissValue===dismissValue)readDismissValue=null;});
      return <>
        <If when={title || description}>
          <AppScroll style={{flexShrink:1,minHeight:0}}>
            <View class={layoutSpace.tightGap}>
              <If when={title}><Text role="header" accessibilityLevel={2} class="text-foreground" style={{...dialogStyles.title,textAlign:'left'}}>{title}</Text></If>
              <If when={description}><Text class={captionClass} style={{...dialogStyles.description,textAlign:'left'}}>{description}</Text></If>
            </View>
          </AppScroll>
        </If>
        <If when={input}>
          <AppInput testID="confirm-input" accessibilityLabel={label} autoFocus selectTextOnFocus={input?.selectTextOnFocus}
            placeholder={input?.placeholder??undefined} value={value()} onChange={e=>value.set(e.value)}
            submitBehavior="submit" onSubmit={()=>{if(submit && !missing())finish(submit.id);}}/>
        </If>
        <View style={dialogStyles.actions}>
          <Each of={actions} key={a=>a.id}>{action=>
            <Action label={action().label} disabled={action().role!=='cancel' && missing()}
              variant={action().role==='cancel'?'ghost':action().role==='destructive'?'danger':action().id===submit?.id?'primary':'secondary'}
              onPress={()=>finish(action().id)}/>
          }</Each>
        </View>
      </>;
    }}</Each>
  </AppDialog>;
}
