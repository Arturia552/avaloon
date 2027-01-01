import {computed,Text,View,type ViewStyle} from 'nsh';
import {Button} from 'nsh/base';
import type {CandidateReviewTarget} from '../../shared/request';
import {
  Action,AppCheckbox,Glyph,StatusDot,captionClass,chatType,codeFont,color,
  focusRingClass,formatDuration,hapticImpact,layoutSpace,mobileMinimalCardSurface,mobileTouchSize,
  pressScale,pressTransition,space,tabular,typeClass,typeScale,type SemanticTone
} from '../../shared/ui';
import {cardActionRow,CoordinatorAction} from './CoordinatorAction';
import {canReviewCandidate,candidateReviewLabel,type DiffSide,type RepoStore,type Requirement} from '../store/repoStore';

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

function CandidateReviewHeading(p:{repo:RepoStore;review:CandidateReviewRecord;now:()=>number;canMerge:boolean;compact:boolean;canReview:boolean}){
  const tone=():SemanticTone=>p.review.status==='failed'?'danger':p.review.findings.length?'primary':'success';
  const duration=()=>p.review.startedAt
    ? formatDuration(Math.max(0,(p.review.finishedAt??p.now())-p.review.startedAt),false)
    : '';
  return <View class="gap-1">
    <View class="flex-row flex-wrap items-center justify-between gap-x-2 gap-y-1" style={{minWidth:0}}>
      <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
        <View style={{flexShrink:0}}><StatusDot tone={tone()}/></View>
        <Text class="flex-1 text-foreground" style={{...chatType.role,...tabular,minWidth:0}}>{candidateReviewLabel(p.review)}</Text>
      </View>
      <If when={!!duration() || p.canReview}>
        <View class="flex-row items-center gap-2" style={{flexShrink:0}}>
          <If when={!!duration()}>
            <Text class={captionClass} style={{...tabular,flexShrink:0}}>{'用时 '+duration()}</Text>
          </If>
          <If when={p.canReview}>
            <CoordinatorAction repo={p.repo} action="review" variant={p.repo.mobile?'secondary':'chip'} size={p.repo.mobile?'md':'sm'} compact={!p.repo.mobile} centered touch={p.repo.mobile} label="重审"/>
          </If>
        </View>
      </If>
    </View>
    <If when={p.review.status==='failed' && p.canMerge}>
      <Text class="text-foreground" style={chatType.body}>核对改动后仍可手动合并到目标分支</Text>
    </If>
  </View>;
}

export type ReviewCardProps={
  now:()=>number;
  compact:boolean;
  canMerge:boolean;
  openDiff?:(file?:string,line?:number,side?:DiffSide)=>void;
};

/** Creates a reactive advisory AI candidate code-review card with selective finding submission. */
export function createCandidateReviewCard(repo:RepoStore){
  const entries=computed(()=>{
    const req=repo.selectedRequirement();
    if(!req?.candidateReview)return [];
    const target:CandidateReviewTarget={
      root:repo.activeRepo(),
      requirement:req.id,
      candidate:req.candidate,
      expectedRev:req.rev,
      candidateVersion:req.candidateReview.version
    };
    const key=JSON.stringify({
      root:target.root,
      requirement:target.requirement,
      candidate:target.candidate,
      candidateVersion:target.candidateVersion
    });
    return [{key,target,review:req.candidateReview}];
  });
  return (p:ReviewCardProps)=><Each of={entries()} key={entry=>entry.key}>{entry=><CandidateReview
    repo={repo} target={entry().target} review={entry().review}
    now={p.now} compact={p.compact} canMerge={p.canMerge} openDiff={p.openDiff}/>}</Each>;
}

function CandidateReview(p:ReviewCardProps & {
  target:CandidateReviewTarget;
  review:CandidateReviewRecord;
  repo:RepoStore;
}){
  const r=p.repo;
  const reviewKey=computed(()=>candidateReviewStateKey(p.target));
  const submission=()=>p.review.submission??null;
  const editedFindings=computed(()=>r.candidateReviewState(reviewKey()).editedFindings);
  const selectedFindings=computed(()=>submission()?.findingIds??editedFindings());
  const selectedFindingSet=computed(()=>new Set(selectedFindings()));
  const findings=computed(()=>p.review.status==='succeeded'?p.review.findings:[]);
  const status=()=>p.review.status;
  const detail=()=>status()==='failed'?p.review.error:p.review.summary;
  const isBuilding=()=>(r.selectedRequirement()?.executionState??r.selectedRequirement()?.state)==='building';
  const canSelect=()=>r.selectedRequirement()?.state==='artifact_ready' && findings().length>0;
  const unavailable=()=>r.busy() || !canSelect() || !!r.selectedRequirement()?.plan;
  const totalSelected=computed(()=>selectedFindings().length);
  const lastSubmittedCount=computed(()=>r.candidateReviewState(reviewKey()).lastSubmittedCount);
  const submittedTotal=computed(()=>{
    const result=submission();
    if(!result)return lastSubmittedCount();
    return result.status==='failed'?0:result.findingIds.length;
  });
  const showIssues=()=>!submission() && findings().length>0;
  const showSubmit=()=>showIssues() && canSelect();
  const canReview=()=>canReviewCandidate(r.selectedRequirement());

  const isRunningHidden=()=>status()==='running' && isBuilding();
  const isRunningVisible=()=>status()==='running' && !isBuilding();
  const isCleanPass=()=>
    status()==='succeeded'
    && findings().length===0
    && !submission();
  const cleanDuration=(rev:CandidateReviewRecord)=>rev.startedAt
    ? formatDuration(Math.max(0,(rev.finishedAt??p.now())-rev.startedAt),status()==='running')
    : '';
  const isErrorState=()=>status()==='failed' || submission()?.status==='failed';
  const reviewInsetStyle=():ViewStyle=>{
    if(r.mobile){
      return mobileMinimalCardSurface({tone:isErrorState()?'danger':'muted',radius:14,shadow:false});
    }
    if(isErrorState()){
      return {
        backgroundColor:color.tintDanger,
        borderWidth:1,
        borderColor:color.tintDangerBorder
      };
    }
    return {};
  };
  const desktopNeutralInset=()=>!r.mobile && !isErrorState();
  const compactInsetStyle=():ViewStyle=>r.mobile?mobileMinimalCardSurface({tone:'muted',radius:14,shadow:false}):{};

  async function submit(){
    const count=totalSelected();
    if(unavailable() || count===0)return;
    const key=reviewKey();
    r.setCandidateReviewState(key,{lastSubmittedCount:0});
    const ok=await r.submitFindings(p.target,selectedFindings());
    if(ok){
      r.setCandidateReviewState(key,{lastSubmittedCount:count,editedFindings:[]});
    }
  }

  return <If when={!isRunningHidden()}>
    <If when={isRunningVisible()} else={
      <If when={isCleanPass()} else={
        <View testID="unified-candidate-review"
          class={`gap-2 ${r.mobile?'':`rounded-lg${desktopNeutralInset()?' bg-sidebar/55 border border-border/70':''} `}${layoutSpace.cardPadDesktop}`}
          style={{minWidth:0,...reviewInsetStyle()}}>
          <CandidateReviewHeading repo={r} review={p.review} now={p.now} canMerge={p.canMerge} compact={p.compact} canReview={canReview()}/>
          <If when={detail()}>
            {message=><Text accessibilityLiveRegion={isErrorState()?'polite':undefined} class={isErrorState()?`${typeClass.caption} text-foreground`:captionClass} style={{userSelect:'text'}}>{message()}</Text>}
          </If>

          <If when={submittedTotal()>0}>
            <Text accessibilityLiveRegion="polite" class={captionClass}>{'已向协调员提交 '+submittedTotal()+' 个问题'}</Text>
          </If>
          <If when={submission()?.status==='failed'}>
            <Action size={r.mobile?'md':'sm'} variant="secondary" touch={r.mobile} label="重新提交" disabled={unavailable()}
              busy={r.actionBusy('submit-findings')} busyLabel="正在重新提交" onPress={()=>void submit()}/>
          </If>
          <If when={showIssues()}>
            <View class="gap-1">
              <Each of={findings()} key={f=>f.id}>{item=>{
                const checked=computed(()=>selectedFindingSet().has(item().id));
                const location=computed(()=>findingLocation(item()));
                const jumpTarget=computed(()=>p.openDiff && p.target.candidate?findingTarget(item()):null);
                const jumpHitSlop=()=>{
                  const target=mobileTouchSize();
                  if(!target)return undefined;
                  const y=Math.max(8,Math.ceil((target-28)/2));
                  return {top:y,bottom:y,left:4,right:4};
                };
                return <View class="gap-1" style={{minWidth:0}}>
                  <AppCheckbox align="start" touch={r.mobile} accessibilityLabel={item().title} accessibilityHint={location()+' '+item().body} checked={checked()} disabled={unavailable()}
                    onChange={e=>{
                      const id=item().id;
                      const current=selectedFindings();
                      r.setCandidateReviewState(reviewKey(),{
                        editedFindings:e.checked?(selectedFindingSet().has(id)?current:[...current,id]):current.filter(v=>v!==id)
                      });
                    }}
                    class={jumpTarget()?'pt-2 pb-1':'py-2'}
                    style={r.mobile?undefined:{minHeight:38}}>
                    <View class="flex-1 gap-1" style={{minWidth:0}}>
                      <Text class={`${typeClass.label} text-foreground`} style={{minWidth:0}}>{item().title}</Text>
                      <If when={!jumpTarget()}>
                        <Text class={captionClass} style={{...codeFont,minWidth:0}}>{location()}</Text>
                      </If>
                      <Text class="text-foreground" style={{...typeScale.label,fontWeight:400,minWidth:0}}>{item().body}</Text>
                    </View>
                  </AppCheckbox>
                  <If when={jumpTarget()}>{target=>
                    <View class="flex-row items-center pb-2" style={{paddingLeft:space.gutter,minWidth:0}}>
                      <Button testID={'candidate-review-finding-jump-'+item().id}
                        accessibilityLabel={'在代码改动中定位 '+location()}
                        accessibilityHint={'跳转到 '+location()}
                        hitSlop={jumpHitSlop()}
                        onPress={()=>{
                          hapticImpact('light');
                          p.openDiff?.(target().path,target().line,'new');
                        }}
                        class={`flex-row items-center gap-1 px-2 py-1 rounded-[7px] bg-card border border-border/70 hover:bg-muted active:bg-accent ${focusRingClass}`}
                        activeStyle={pressScale()}
                        style={{minHeight:r.mobile?28:24,maxWidth:'100%',minWidth:0,...pressTransition()}}>
                        <View style={{flexShrink:0}}><Glyph name="fileDiff" size={12} tone="link"/></View>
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
          <If when={showSubmit()}>
            <If when={p.compact} else={
              <View class={cardActionRow} style={{minWidth:0}}>
                <Action size="md" shape="card" variant="primary" centered touch={r.mobile} label={'提交所选问题 ('+totalSelected()+')'}
                  hint="提交给协调员"
                  disabled={unavailable() || totalSelected()===0} busy={r.actionBusy('submit-findings')} busyLabel="正在提交问题" onPress={()=>void submit()}/>
              </View>
            }>
              <View class="gap-2 pt-1" style={{minWidth:0,width:'100%'}}>
                <Action size={r.mobile?'lg':'md'} shape="card" variant="primary" centered touch={r.mobile} fullWidth label={'提交所选问题 ('+totalSelected()+')'}
                  hint="提交给协调员"
                  disabled={unavailable() || totalSelected()===0} busy={r.actionBusy('submit-findings')} busyLabel="正在提交问题" onPress={()=>void submit()}/>
              </View>
            </If>
          </If>
        </View>
      }>
        <View testID="unified-candidate-review"
          class={`flex-row items-center justify-between gap-2 ${r.mobile?'':'rounded-lg bg-sidebar/55 border border-border/70 '}${layoutSpace.rowPad}`}
          style={{minWidth:0,...compactInsetStyle()}}>
          <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
            <View style={{flexShrink:0}}><Glyph name="check" size={13} tone="success"/></View>
            <Text class={`${typeClass.caption} font-medium text-success`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
              {candidateReviewLabel(p.review)}
            </Text>
          </View>
          <If when={!!cleanDuration(p.review) || canReview()}>
            <View class="flex-row items-center gap-2" style={{flexShrink:0}}>
              <If when={!!cleanDuration(p.review)}>
                <Text class={captionClass} style={{...tabular,flexShrink:0}}>{cleanDuration(p.review)}</Text>
              </If>
              <If when={canReview()}>
                <CoordinatorAction repo={r} action="review" variant={r.mobile?'secondary':'chip'} size={r.mobile?'md':'sm'} compact={!r.mobile} centered touch={r.mobile} label="重审"/>
              </If>
            </View>
          </If>
        </View>
      </If>
    }>
      <View testID="unified-candidate-review"
        class={`flex-row items-center justify-between gap-2 ${r.mobile?'':'rounded-lg bg-sidebar/55 border border-border/70 '}${layoutSpace.rowPad}`}
        style={{minWidth:0,...compactInsetStyle()}}>
        <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
          <View style={{flexShrink:0}}><StatusDot tone="primary" pulse/></View>
          <Text class={`${typeClass.caption} text-muted-foreground`} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
            {p.review.step?.trim()?candidateReviewLabel(p.review)+' · '+p.review.step.trim():candidateReviewLabel(p.review)}
          </Text>
        </View>
        <View class="flex-row items-center gap-2" style={{flexShrink:0}}>
          <If when={!!cleanDuration(p.review)}>
            <Text class={captionClass} style={{...tabular,flexShrink:0}}>{cleanDuration(p.review)}</Text>
          </If>
          <CoordinatorAction repo={r} action="stop-review" variant={r.mobile?'danger':'danger-chip'} size={r.mobile?'md':'sm'} compact={!r.mobile} centered touch={r.mobile}
            label="停止"/>
        </View>
      </View>
    </If>
  </If>;
}
