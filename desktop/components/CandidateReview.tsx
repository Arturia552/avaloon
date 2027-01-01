import {computed,Text,View} from 'nsh';
import {Button} from 'nsh/base';
import type {CandidateReviewTarget} from '../../shared/request';
import {
  Action,AppCheckbox,Glyph,captionClass,codeFont,controlMetrics,
  focusRingClass,formatDuration,hapticImpact,mobileTouchSize,
  pressScale,pressTransition,space,tabular,typeClass,typeScale
} from '../../shared/ui';
import {cardActionRow,CoordinatorAction} from './CoordinatorAction';
import {canReviewCandidate,candidateReviewLabel,visibleCandidateReview,type DiffSide,type RepoStore,type Requirement} from '../store/repoStore';

export type CandidateReviewRecord=NonNullable<Requirement['candidateReview']>;

export function candidateReviewStateKey(
  target:Pick<CandidateReviewTarget,'requirement'|'candidate'|'candidateVersion'>
):string{
  const candidateKey=[target.candidate||'',target.candidateVersion||''].filter(Boolean).join(':');
  return `${target.requirement}\u0000${candidateKey}`;
}

function findingLocation(item:{path:string;startLine:number;endLine:number}):string{
  return item.path+':'+item.startLine+(item.endLine>item.startLine?'-'+item.endLine:'');
}

function findingTarget(item:{path:string;startLine:number}):{path:string;line:number}|null{
  const path=item.path.trim().replace(/\\/g,'/').replace(/^\.\//,'');
  const line=Number.isFinite(item.startLine) && item.startLine>=1?Math.trunc(item.startLine):0;
  return path && line>=1?{path,line}:null;
}

export function createCandidateReviewCard(r:RepoStore){
  const req=r.selectedRequirement;
  const review=computed(()=>visibleCandidateReview(req()));
  const target=computed<CandidateReviewTarget|null>(()=>{
    const current=req();
    const rev=review();
    if(!current || !rev)return null;
    return {
      root:r.activeRepo(),requirement:current.id,candidate:current.candidate,
      expectedRev:current.rev,candidateVersion:rev.version
    };
  });
  const reviewKey=computed(()=>{
    const current=target();
    return current?candidateReviewStateKey(current):'';
  });
  const state=()=>r.candidateReviewState(reviewKey());
  const submission=()=>review()?.submission;
  const selectedFindings=computed(()=>submission()?.findingIds??state().editedFindings);
  const selectedFindingSet=computed(()=>new Set(selectedFindings()));
  const findings=computed(()=>{
    const rev=review();
    if(rev?.status!=='succeeded')return [];
    return submission()?rev.findings.filter(item=>selectedFindingSet().has(item.id)):rev.findings;
  });
  const canSelect=()=>req()?.state==='artifact_ready' && findings().length>0;
  const unavailable=()=>r.busy() || !canSelect() || !!req()?.plan || r.disconnected();
  const editable=()=>canSelect() && !submission() && !r.readOnly();
  const hasSelection=()=>editable() && !req()?.plan && selectedFindings().length>0;
  const failed=()=>submission()?.status==='failed';
  const submitting=()=>r.actionBusy('submit-findings');
  const summary=computed(()=>{
    const rev=review();
    if(!rev)return '';
    const result=rev.submission;
    if(result?.status==='pending')return '正在处理 '+result.findingIds.length+' 个审查问题，暂不可合并';
    if(result?.status==='failed')return '审查问题提交失败';
    if(result?.status==='submitted')return '已向协调员提交 '+result.findingIds.length+' 个问题';
    if(rev.status==='running')return '候选审查中，暂不可合并';
    if(rev.status==='succeeded' && rev.findings.length){
      return state().lastSubmittedCount?'已向协调员提交 '+state().lastSubmittedCount+' 个问题':'';
    }
    return candidateReviewLabel(rev);
  });

  async function submit(){
    const current=target();
    const ids=selectedFindings();
    if(!current || unavailable() || !ids.length || (submission() && !failed()))return;
    const key=reviewKey();
    r.setCandidateReviewState(key,{lastSubmittedCount:0});
    const ok=await r.submitFindings(current,ids);
    if(!ok || current.root!==r.activeRepo() || key!==reviewKey())return;
    r.setCandidateReviewState(key,{lastSubmittedCount:ids.length,editedFindings:[]});
  }

  function ReviewSummary(p:{prioritizeRetry:boolean}){
    return <If when={summary()}>{message=>
      <View class={cardActionRow} style={{minWidth:0}}>
        <Text accessibilityLiveRegion="polite"
          class={failed() || review()?.status==='failed'?`${typeClass.caption} text-destructive`:captionClass}
          style={{minWidth:0,flexShrink:1}}>{message()}</Text>
        <If when={review()?.status==='running'}>
          <CoordinatorAction repo={r} action="stop-review" label="停止审查"
            variant="danger-text" size={r.mobile?'lg':'sm'} centered/>
        </If>
        <If when={failed()}>
          <Action size={r.mobile?'lg':'sm'} variant={p.prioritizeRetry?'tonal':'secondary'} centered touch={r.mobile}
            label="重新提交" accessibilityLabel="重新提交审查问题" disabled={unavailable() || !selectedFindings().length}
            busy={submitting()} busyLabel="正在重新提交" onPress={()=>void submit()}/>
        </If>
      </View>
    }</If>;
  }

  function ReviewDetails(p:{now:()=>number;canMerge:boolean;openDiff:(file?:string,line?:number,side?:DiffSide)=>void}){
    const duration=()=>{
      const rev=review();
      return rev?.startedAt?formatDuration(Math.max(0,(rev.finishedAt??p.now())-rev.startedAt),rev.status==='running'):'';
    };
    const detail=()=>{
      const rev=review();
      return rev?.status==='failed'?rev.error:rev?.status==='running'?rev.step:rev?.summary;
    };
    return <If when={review()}>{rev=>
      <View testID="unified-candidate-review" class="gap-2" style={{minWidth:0}}>
        <View class="flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
          <Text class={`${typeClass.label} font-semibold text-foreground`}>
            {findings().length?'审查建议 ('+findings().length+')':'审查记录'}
          </Text>
          <If when={duration()}>{time=><Text class={captionClass} style={tabular}>{'用时 '+time()}</Text>}</If>
          <If when={rev().status!=='running' && canReviewCandidate(req())}>
            <CoordinatorAction repo={r} action="review" variant="ghost" size={r.mobile?'lg':'sm'} centered label="重审"/>
          </If>
        </View>
        <If when={detail()}>{message=>
          <Text class={captionClass} style={{userSelect:'text'}}>{message()}</Text>
        }</If>
        <If when={p.canMerge && (rev().status==='failed' || (!submission() && findings().length>0))}>
          <Text class={captionClass}>{rev().status==='failed'?'核对改动后仍可手动合并到目标分支':'审查建议可选，未采纳也可合并。'}</Text>
        </If>
        <Each of={findings()} key={f=>reviewKey()+'\0'+f.id}>{item=>{
          const location=computed(()=>findingLocation(item()));
          const jumpTarget=computed(()=>target()?.candidate?findingTarget(item()):null);
          function FindingContent(){
            return <View class="gap-1" style={{minWidth:0,flexShrink:1}}>
              <Text class={`${typeClass.label} text-foreground`}>{item().title}</Text>
              <If when={!jumpTarget()}>
                <Text class={captionClass} style={codeFont}>{location()}</Text>
              </If>
              <Text class="text-foreground" style={{...typeScale.label,fontWeight:400}}>{item().body}</Text>
            </View>;
          }
          return <View class="gap-1" style={{minWidth:0}}>
            <If when={editable()} else={<FindingContent/>}>
              <AppCheckbox align="start" touch={r.mobile} accessibilityLabel={item().title}
                accessibilityHint={location()+' '+item().body} checked={selectedFindingSet().has(item().id)}
                disabled={unavailable()}
                onChange={e=>{
                  const id=item().id;
                  const current=selectedFindings();
                  r.setCandidateReviewState(reviewKey(),{
                    editedFindings:e.checked?(selectedFindingSet().has(id)?current:[...current,id]):current.filter(v=>v!==id)
                  });
                }}
                class={jumpTarget()?'pt-2 pb-1':'py-2'}
                style={r.mobile?undefined:{minHeight:controlMetrics.lg.minHeight}}>
                <FindingContent/>
              </AppCheckbox>
            </If>
            <If when={jumpTarget()}>{jump=>
              <View class="flex-row items-center" style={{paddingLeft:editable()?space.gutter:0,minWidth:0}}>
                <Button testID={'candidate-review-finding-jump-'+item().id}
                  accessibilityLabel={'在代码改动中定位 '+location()}
                  onPress={()=>{
                    hapticImpact('light');
                    p.openDiff(jump().path,jump().line,'new');
                  }}
                  class={`flex-row items-center gap-1 px-2 py-1 rounded-md hover:bg-muted active:bg-accent ${focusRingClass}`}
                  activeStyle={pressScale()}
                  style={{minHeight:mobileTouchSize()??controlMetrics.sm.minHeight,maxWidth:'100%',minWidth:mobileTouchSize()??0,...pressTransition()}}>
                  <Glyph name="fileDiff" size={12} tone="link"/>
                  <Text class={`${typeClass.caption} text-link font-medium`}
                    style={{...codeFont,flexShrink:1,minWidth:0}}>{location()}</Text>
                </Button>
              </View>
            }</If>
          </View>;
        }}</Each>
        <If when={editable()}>
          <View class={cardActionRow} style={{minWidth:0}}>
            <Action size={r.mobile?'lg':'md'} shape="card" variant={hasSelection() && p.canMerge?'primary':'secondary'}
              centered touch={r.mobile} label={'提交所选问题 ('+selectedFindings().length+')'} hint="提交给协调员"
              disabled={unavailable() || !selectedFindings().length} busy={submitting()} busyLabel="正在提交问题"
              onPress={()=>void submit()}/>
          </View>
        </If>
      </View>
    }</If>;
  }

  return {review,hasSelection,ReviewSummary,ReviewDetails};
}
