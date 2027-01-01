import {untracked} from 'nsh';
import {
  GIT_ROUTES,
  GITHUB_ROUTES,
  type GitBranchDeleteRequest,
  type GitBranchesResponse,
  type GitCheckoutRequest,
  type GitCommitDiffRequest,
  type GitCommitDiffResponse,
  type GitCommitRequest,
  type GitCommitResponse,
  type GitDiffRequest,
  type GitDiffResponse,
  type GitDiscardRequest,
  type GitFetchRequest,
  type GitFileReadRequest,
  type GitFileReadResponse,
  type GitHubAuthConfigRequest,
  type GitHubAuthStatus,
  type GitHubAuthStatusRequest,
  type GitHubBranchStatusRequest,
  type GitHubBranchStatusResponse,
  type GitHubIssueDetailRequest,
  type GitHubIssueDetailResponse,
  type GitHubIssuesRequest,
  type GitHubIssuesResponse,
  type GitHubPullDetailRequest,
  type GitHubPullDetailResponse,
  type GitHubPullsRequest,
  type GitHubPullsResponse,
  type GitHubRepoRequest,
  type GitHubRepoResponse,
  type GitLogRequest,
  type GitLogResponse,
  type GitPullRequest,
  type GitPushRequest,
  type GitStageRequest,
  type GitStatusResponse,
  type GitStatusResult,
  type GitUnstageRequest
} from '../../shared/git';
import type {RequestFn,RequestOptions} from '../../shared/request';

export type OptionalRoot<T extends {root:string}>=Omit<T,'root'> & {root?:string};

export type GitStoreOptions={
  request:RequestFn;
  activeRepo?:()=>string;
  requirement?:()=>string;
  onMutated?:(root:string)=>void;
};

function extractRootArg(input?:string|{root?:string}):string|undefined{
  if(typeof input==='string')return input;
  return input?.root;
}

export function createGitStore(options:GitStoreOptions){
  const {request}=options;

  function resolveRoot(explicit?:string):string{
    const root=explicit?.trim() || (options.activeRepo?untracked(options.activeRepo).trim():'');
    if(!root)throw new Error('未选择 Git 仓库');
    return root;
  }

  function resolveRequirement(explicitRoot:string|undefined,explicitRequirement:string|undefined):string{
    if(explicitRequirement!==undefined)return explicitRequirement.trim();
    if(!options.requirement)return '';
    const activeRoot=options.activeRepo?untracked(options.activeRepo).trim():'';
    if(explicitRoot && activeRoot && explicitRoot.trim()!==activeRoot)return '';
    return untracked(options.requirement).trim();
  }

  function notifyMutated(root:string){
    options.onMutated?.(root);
  }

  async function status(input?:string|{root?:string},reqOptions?:RequestOptions):Promise<GitStatusResponse>{
    const root=resolveRoot(extractRootArg(input));
    return request<GitStatusResponse>(GIT_ROUTES.status,{root},reqOptions);
  }

  async function diff(input:OptionalRoot<GitDiffRequest>={},reqOptions?:RequestOptions):Promise<GitDiffResponse>{
    const root=resolveRoot(input.root);
    const body:GitDiffRequest={
      root,
      ...(input.path!==undefined?{path:input.path}:{}),
      ...(input.staged!==undefined?{staged:input.staged}:{}),
      ...(input.untracked!==undefined?{untracked:input.untracked}:{})
    };
    return request<GitDiffResponse>(GIT_ROUTES.diff,body,reqOptions);
  }

  async function file(input:OptionalRoot<GitFileReadRequest>,reqOptions?:RequestOptions):Promise<GitFileReadResponse>{
    const root=resolveRoot(input.root);
    const rid=resolveRequirement(input.root,input.requirement);
    const body:GitFileReadRequest={
      root,
      path:input.path,
      ...(rid?{requirement:rid}:{})
    };
    return request<GitFileReadResponse>(GIT_ROUTES.file,body,reqOptions);
  }

  async function stage(input:OptionalRoot<GitStageRequest>,reqOptions?:RequestOptions):Promise<GitStatusResult>{
    const root=resolveRoot(input.root);
    const body:GitStageRequest={
      root,
      ...(input.paths!==undefined?{paths:input.paths}:{}),
      ...(input.all!==undefined?{all:input.all}:{})
    };
    const res=await request<GitStatusResult>(GIT_ROUTES.stage,body,reqOptions);
    notifyMutated(root);
    return res;
  }

  async function unstage(input:OptionalRoot<GitUnstageRequest>,reqOptions?:RequestOptions):Promise<GitStatusResult>{
    const root=resolveRoot(input.root);
    const body:GitUnstageRequest={
      root,
      ...(input.paths!==undefined?{paths:input.paths}:{}),
      ...(input.all!==undefined?{all:input.all}:{})
    };
    const res=await request<GitStatusResult>(GIT_ROUTES.unstage,body,reqOptions);
    notifyMutated(root);
    return res;
  }

  async function discard(input:OptionalRoot<GitDiscardRequest>,reqOptions?:RequestOptions):Promise<GitStatusResult>{
    const root=resolveRoot(input.root);
    const body:GitDiscardRequest={root,paths:input.paths};
    const res=await request<GitStatusResult>(GIT_ROUTES.discard,body,reqOptions);
    notifyMutated(root);
    return res;
  }

  async function commit(input:OptionalRoot<GitCommitRequest>,reqOptions?:RequestOptions):Promise<GitCommitResponse>{
    const root=resolveRoot(input.root);
    const body:GitCommitRequest={
      root,
      message:input.message,
      ...(input.stageAll!==undefined?{stageAll:input.stageAll}:{})
    };
    const res=await request<GitCommitResponse>(GIT_ROUTES.commit,body,reqOptions);
    notifyMutated(root);
    return res;
  }

  async function branches(input?:string|{root?:string},reqOptions?:RequestOptions):Promise<GitBranchesResponse>{
    const root=resolveRoot(extractRootArg(input));
    return request<GitBranchesResponse>(GIT_ROUTES.branches,{root},reqOptions);
  }

  async function checkout(input:OptionalRoot<GitCheckoutRequest>,reqOptions?:RequestOptions):Promise<GitStatusResult>{
    const root=resolveRoot(input.root);
    const body:GitCheckoutRequest={
      root,
      branch:input.branch,
      ...(input.create!==undefined?{create:input.create}:{}),
      ...(input.startPoint!==undefined?{startPoint:input.startPoint}:{})
    };
    const res=await request<GitStatusResult>(GIT_ROUTES.checkout,body,reqOptions);
    notifyMutated(root);
    return res;
  }

  async function branchDelete(input:OptionalRoot<GitBranchDeleteRequest>,reqOptions?:RequestOptions):Promise<GitStatusResult>{
    const root=resolveRoot(input.root);
    const body:GitBranchDeleteRequest={
      root,
      branch:input.branch,
      ...(input.force!==undefined?{force:input.force}:{})
    };
    const res=await request<GitStatusResult>(GIT_ROUTES.branchDelete,body,reqOptions);
    notifyMutated(root);
    return res;
  }

  async function fetch(input:OptionalRoot<GitFetchRequest>={},reqOptions?:RequestOptions):Promise<GitStatusResult>{
    const root=resolveRoot(input.root);
    const body:GitFetchRequest={
      root,
      ...(input.remote!==undefined?{remote:input.remote}:{})
    };
    const res=await request<GitStatusResult>(GIT_ROUTES.fetch,body,reqOptions);
    notifyMutated(root);
    return res;
  }

  async function pull(input:OptionalRoot<GitPullRequest>={},reqOptions?:RequestOptions):Promise<GitStatusResult>{
    const root=resolveRoot(input.root);
    const body:GitPullRequest={
      root,
      ...(input.remote!==undefined?{remote:input.remote}:{})
    };
    const res=await request<GitStatusResult>(GIT_ROUTES.pull,body,reqOptions);
    notifyMutated(root);
    return res;
  }

  async function push(input:OptionalRoot<GitPushRequest>={},reqOptions?:RequestOptions):Promise<GitStatusResult>{
    const root=resolveRoot(input.root);
    const body:GitPushRequest={
      root,
      ...(input.remote!==undefined?{remote:input.remote}:{}),
      ...(input.setUpstream!==undefined?{setUpstream:input.setUpstream}:{})
    };
    const res=await request<GitStatusResult>(GIT_ROUTES.push,body,reqOptions);
    notifyMutated(root);
    return res;
  }

  async function log(input:OptionalRoot<GitLogRequest>={},reqOptions?:RequestOptions):Promise<GitLogResponse>{
    const root=resolveRoot(input.root);
    const body:GitLogRequest={
      root,
      ...(input.limit!==undefined?{limit:input.limit}:{}),
      ...(input.skip!==undefined?{skip:input.skip}:{}),
      ...(input.branch!==undefined?{branch:input.branch}:{})
    };
    return request<GitLogResponse>(GIT_ROUTES.log,body,reqOptions);
  }

  async function commitDiff(input:OptionalRoot<GitCommitDiffRequest>,reqOptions?:RequestOptions):Promise<GitCommitDiffResponse>{
    const root=resolveRoot(input.root);
    const body:GitCommitDiffRequest={
      root,
      sha:input.sha,
      ...(input.file!==undefined?{file:input.file}:{})
    };
    return request<GitCommitDiffResponse>(GIT_ROUTES.commitDiff,body,reqOptions);
  }

  const github={
    authStatus(input:GitHubAuthStatusRequest={},reqOptions?:RequestOptions):Promise<GitHubAuthStatus>{
      const body:GitHubAuthStatusRequest={
        ...(input.forceRefresh!==undefined?{forceRefresh:input.forceRefresh}:{})
      };
      return request<GitHubAuthStatus>(GITHUB_ROUTES.authStatus,body,reqOptions);
    },
    authConfig(input:GitHubAuthConfigRequest,reqOptions?:RequestOptions):Promise<GitHubAuthStatus>{
      const body:GitHubAuthConfigRequest={
        ...(input.pat!==undefined?{pat:input.pat}:{})
      };
      return request<GitHubAuthStatus>(GITHUB_ROUTES.authConfig,body,reqOptions);
    },
    repo(input:OptionalRoot<GitHubRepoRequest>={},reqOptions?:RequestOptions):Promise<GitHubRepoResponse>{
      const root=resolveRoot(input.root);
      const body:GitHubRepoRequest={
        root,
        ...(input.remote!==undefined?{remote:input.remote}:{})
      };
      return request<GitHubRepoResponse>(GITHUB_ROUTES.repo,body,reqOptions);
    },
    pulls(input:OptionalRoot<GitHubPullsRequest>={},reqOptions?:RequestOptions):Promise<GitHubPullsResponse>{
      const root=resolveRoot(input.root);
      const body:GitHubPullsRequest={
        root,
        ...(input.remote!==undefined?{remote:input.remote}:{}),
        ...(input.state!==undefined?{state:input.state}:{}),
        ...(input.page!==undefined?{page:input.page}:{}),
        ...(input.perPage!==undefined?{perPage:input.perPage}:{}),
        ...(input.forceRefresh!==undefined?{forceRefresh:input.forceRefresh}:{})
      };
      return request<GitHubPullsResponse>(GITHUB_ROUTES.pulls,body,reqOptions);
    },
    pullDetail(input:OptionalRoot<GitHubPullDetailRequest>,reqOptions?:RequestOptions):Promise<GitHubPullDetailResponse>{
      const root=resolveRoot(input.root);
      const body:GitHubPullDetailRequest={
        root,
        number:input.number,
        ...(input.remote!==undefined?{remote:input.remote}:{}),
        ...(input.forceRefresh!==undefined?{forceRefresh:input.forceRefresh}:{})
      };
      return request<GitHubPullDetailResponse>(GITHUB_ROUTES.pullDetail,body,reqOptions);
    },
    issues(input:OptionalRoot<GitHubIssuesRequest>={},reqOptions?:RequestOptions):Promise<GitHubIssuesResponse>{
      const root=resolveRoot(input.root);
      const body:GitHubIssuesRequest={
        root,
        ...(input.remote!==undefined?{remote:input.remote}:{}),
        ...(input.state!==undefined?{state:input.state}:{}),
        ...(input.page!==undefined?{page:input.page}:{}),
        ...(input.perPage!==undefined?{perPage:input.perPage}:{}),
        ...(input.forceRefresh!==undefined?{forceRefresh:input.forceRefresh}:{})
      };
      return request<GitHubIssuesResponse>(GITHUB_ROUTES.issues,body,reqOptions);
    },
    issueDetail(input:OptionalRoot<GitHubIssueDetailRequest>,reqOptions?:RequestOptions):Promise<GitHubIssueDetailResponse>{
      const root=resolveRoot(input.root);
      const body:GitHubIssueDetailRequest={
        root,
        number:input.number,
        ...(input.remote!==undefined?{remote:input.remote}:{}),
        ...(input.forceRefresh!==undefined?{forceRefresh:input.forceRefresh}:{})
      };
      return request<GitHubIssueDetailResponse>(GITHUB_ROUTES.issueDetail,body,reqOptions);
    },
    branchStatus(input:OptionalRoot<GitHubBranchStatusRequest>={},reqOptions?:RequestOptions):Promise<GitHubBranchStatusResponse>{
      const root=resolveRoot(input.root);
      const body:GitHubBranchStatusRequest={
        root,
        ...(input.remote!==undefined?{remote:input.remote}:{}),
        ...(input.branch!==undefined?{branch:input.branch}:{}),
        ...(input.sha!==undefined?{sha:input.sha}:{}),
        ...(input.forceRefresh!==undefined?{forceRefresh:input.forceRefresh}:{})
      };
      return request<GitHubBranchStatusResponse>(GITHUB_ROUTES.branchStatus,body,reqOptions);
    }
  };

  return {
    status,
    diff,
    file,
    stage,
    unstage,
    discard,
    commit,
    branches,
    checkout,
    branchDelete,
    fetch,
    pull,
    push,
    log,
    commitDiff,
    github
  };
}

export type GitStore=ReturnType<typeof createGitStore>;
