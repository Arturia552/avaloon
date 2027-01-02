import {computed,Text,View} from 'nsh';
import {Button} from 'nsh/base';
import type {CandidateReviewTarget} from '../../shared/request';
import {
  Action,AppCheckbox,Glyph,captionClass,codeFont,focusRingClass,formatDuration,hapticImpact,
  mobileControlMetrics,pressTransition,tabular,tooltip,typeClass
} from '../../shared/ui';
import {CoordinatorAction} from './CoordinatorAction';
import {canReviewCandidate,visibleCandidateReview,type DiffSide,type RepoStore,type Requirement} from '../store/repoStore';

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
  const delivered=computed(()=>{
    const current=req();
    const exec=current?.executionState??current?.state;
    return exec==='merged' || exec==='applied' || current?.state==='merged' || current?.state==='applied';
  });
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
  const canSelect=()=>!delivered() && req()?.state==='artifact_ready' && (req()?.executionState??req()?.state)==='artifact_ready' && findings().length>0;
  const unavailable=()=>r.busy() || !canSelect() || !!req()?.plan || r.disconnected();
  const editable=()=>canSelect() && !submission() && !r.readOnly() && !req()?.plan;
  const hasSelection=()=>editable() && selectedFindings().length>0;
  const submissionFailed=()=>submission()?.status==='failed';
  const submissionPending=()=>submission()?.status==='pending';
  const submitting=()=>r.actionBusy('submit-findings');
  const canRetrySubmit=()=>!unavailable() && selectedFindings().length>0;

  async function submit(){
    const current=target();
    const ids=selectedFindings();
    if(!current || unavailable() || !ids.length || (submission() && !submissionFailed()))return;
    const key=reviewKey();
    r.setCandidateReviewState(key,{lastSubmittedCount:0});
    const ok=await r.submitFindings(current,ids);
    if(!ok || current.root!==r.activeRepo() || key!==reviewKey())return;
    r.setCandidateReviewState(key,{lastSubmittedCount:ids.length,editedFindings:[]});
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
    const titleText=()=>findings().length
      ? `${delivered()?'审查记录':'审查建议'} (${findings().length})`
      : '审查记录';
    const optionalHint=()=>{
      const rev=review();
      if(!rev || delivered() || !p.canMerge)return '';
      if(rev.status==='failed')return '核对改动后仍可手动合并到目标分支';
      if(!submission() && findings().length>0)return '可选，未勾选也可直接合并';
      return '';
    };
    return <If when={review()}>{rev=>
      <View testID="unified-candidate-review" class="gap-1.5" style={{minWidth:0}}>
        <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
          <View class="flex-row items-center gap-1.5 flex-1" style={{minWidth:0}}>
            <Text class={`${typeClass.caption} font-semibold text-foreground`}
              style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {titleText()}
            </Text>
            <If when={duration()}>{time=>
              <Text class={`shrink-0 ${typeClass.micro} text-muted-foreground`} style={{...tabular,numberOfLines:1}}>
                {'· 用时 '+time()}
              </Text>
            }</If>
          </View>
          <If when={!delivered() && !r.readOnly() && rev().status!=='running' && canReviewCandidate(req())}>
            <View class="shrink-0">
              <CoordinatorAction repo={r} action="review" variant="ghost" size="sm" compact={!r.mobile} centered label="重审"/>
            </View>
          </If>
        </View>
        <If when={detail()}>{message=>
          <Text class={captionClass} style={{userSelect:'text'}}>{message()}</Text>
        }</If>
        <If when={optionalHint()}>{hint=>
          <Text class={`${typeClass.micro} text-muted-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{hint()}</Text>
        }</If>
        <If when={findings().length>0}>
          <View style={{minWidth:0}}>
            <Each of={findings()} key={f=>reviewKey()+'\0'+f.id}>{(item,idx)=>{
              const location=computed(()=>findingLocation(item()));
              const jumpTarget=computed(()=>target()?.candidate?findingTarget(item()):null);
              function FindingContent(){
                return <View class="gap-0.5" style={{minWidth:0,flexShrink:1}}>
                  <Text class={`${typeClass.label} text-foreground`}
                    style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
                    {item().title}
                  </Text>
                  <If when={!jumpTarget()}>
                    <Text class={captionClass}
                      style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {location()}
                    </Text>
                  </If>
                  <Text class={`${typeClass.caption} text-muted-foreground`}
                    style={{minWidth:0,userSelect:'text'}}>
                    {item().body}
                  </Text>
                </View>;
              }
              return <View
                class={idx()>0?'border-t border-border/70 py-1.5 gap-1':'pt-0.5 pb-1.5 gap-1'}
                style={{minWidth:0}}>
                <If when={editable()} else={<FindingContent/>}>
                  <AppCheckbox align="start" compact touch={r.mobile} accessibilityLabel={item().title}
                    accessibilityHint={location()+' '+item().body} checked={selectedFindingSet().has(item().id)}
                    disabled={unavailable()}
                    onChange={e=>{
                      const id=item().id;
                      const current=selectedFindings();
                      r.setCandidateReviewState(reviewKey(),{
                        editedFindings:e.checked?(selectedFindingSet().has(id)?current:[...current,id]):current.filter(v=>v!==id)
                      });
                    }}
                    class="px-1 py-0.5">
                    <FindingContent/>
                  </AppCheckbox>
                </If>
                <If when={jumpTarget()}>{jump=>
                  <View class="flex-row items-center" style={{paddingLeft:editable()?30:0,minWidth:0}}>
                    <Button testID={'candidate-review-finding-jump-'+item().id}
                      accessibilityLabel={'在代码改动中定位 '+location()}
                      tooltip={tooltip(location())}
                      onPress={()=>{
                        hapticImpact('light');
                        p.openDiff(jump().path,jump().line,'new');
                      }}
                      class={`flex-row items-center gap-1 px-1.5 py-0.5 rounded-[5px] hover:bg-hit active:bg-accent ${focusRingClass}`}
                      style={{minHeight:r.mobile?mobileControlMetrics.sm.minHeight:24,maxWidth:'100%',minWidth:0,...pressTransition()}}>
                      <View class="shrink-0"><Glyph name="fileDiff" size={12} tone="link" animate={false}/></View>
                      <Text class={`${typeClass.caption} text-link font-medium`}
                        style={{...codeFont,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {location()}
                      </Text>
                    </Button>
                  </View>
                }</If>
              </View>;
            }}</Each>
          </View>
        </If>
        <If when={editable()}>
          <View class={r.mobile?'pt-1':'pt-1 flex-row items-center justify-end'} style={{minWidth:0}}>
            <Action size="sm" shape="card" variant={hasSelection() && p.canMerge?'primary':'secondary'}
              centered touch={r.mobile} fullWidth={r.mobile}
              label={'提交所选问题 ('+selectedFindings().length+')'} hint="提交给协调员"
              disabled={unavailable() || !selectedFindings().length} busy={submitting()} busyLabel="正在提交"
              onPress={()=>void submit()}/>
          </View>
        </If>
      </View>
    }</If>;
  }

  return {
    review,
    findings,
    hasSelection,
    submissionFailed,
    submissionPending,
    submitting,
    canRetrySubmit,
    submit,
    ReviewDetails
  };
}
