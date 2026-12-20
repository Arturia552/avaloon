import type {ReadonlyListSource} from 'nsh';

export type ListSplice=readonly [at:number,removed:number,inserted:number];

export class ThreadListSource implements ReadonlyListSource<string>{
  readonly messageKeys:readonly string[];
  readonly workflowKeys:readonly string[];
  readonly length:number;

  constructor(messageKeys:readonly string[],workflowKeys:readonly string[]){
    this.messageKeys=messageKeys;
    this.workflowKeys=workflowKeys;
    this.length=messageKeys.length+workflowKeys.length;
  }

  at(index:number):string{
    const split=this.messageKeys.length;
    return index<split?this.messageKeys[index]:this.workflowKeys[index-split];
  }

  spliceFrom(previous:readonly string[]|ReadonlyListSource<string>):ListSplice|undefined{
    if(!(previous instanceof ThreadListSource))return undefined;
    if(previous===this || (previous.messageKeys===this.messageKeys && previous.workflowKeys===this.workflowKeys)){
      return [0,0,0];
    }
    if(previous.messageKeys===this.messageKeys){
      const oldW=previous.workflowKeys;
      const newW=this.workflowKeys;
      const oldLen=oldW.length;
      const newLen=newW.length;
      const minLen=oldLen<newLen?oldLen:newLen;
      let prefix=0;
      while(prefix<minLen && oldW[prefix]===newW[prefix])prefix++;
      let suffix=0;
      const maxSuffix=minLen-prefix;
      while(suffix<maxSuffix && oldW[oldLen-1-suffix]===newW[newLen-1-suffix])suffix++;
      const removed=oldLen-prefix-suffix;
      const inserted=newLen-prefix-suffix;
      if(removed===0 && inserted===0)return [0,0,0];
      return [this.messageKeys.length+prefix,removed,inserted];
    }
    const oldLen=previous.length;
    const newLen=this.length;
    const minLen=oldLen<newLen?oldLen:newLen;
    let prefix=0;
    while(prefix<minLen && previous.at(prefix)===this.at(prefix))prefix++;
    const maxSuffix=minLen-prefix;
    let suffix=previous.workflowKeys===this.workflowKeys
      ?(this.workflowKeys.length<maxSuffix?this.workflowKeys.length:maxSuffix)
      :0;
    while(suffix<maxSuffix && previous.at(oldLen-1-suffix)===this.at(newLen-1-suffix))suffix++;
    const removed=oldLen-prefix-suffix;
    const inserted=newLen-prefix-suffix;
    if(removed===0 && inserted===0)return [0,0,0];
    return [prefix,removed,inserted];
  }
}

export function createThreadListSource(
  messageKeys:readonly string[],
  workflowKeys:readonly string[],
  previous?:ThreadListSource
):ThreadListSource{
  if(previous && previous.messageKeys===messageKeys && previous.workflowKeys===workflowKeys)return previous;
  return new ThreadListSource(messageKeys,workflowKeys);
}
