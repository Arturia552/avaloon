import type {TextViewRange} from 'nsh/base';

export function matchRanges(text:string,tokens:string[]){
  const lower=text.toLowerCase();
  const spans:TextViewRange[]=[];
  for(const token of tokens){
    if(!token)continue;
    let start=lower.indexOf(token);
    while(start>=0){
      const end=start+token.length;
      spans.push({start,end});
      start=lower.indexOf(token,end);
    }
  }
  spans.sort((a,b)=>a.start-b.start || b.end-a.end);
  const merged:TextViewRange[]=[];
  for(const span of spans){
    const prev=merged.at(-1);
    if(prev && span.start<=prev.end)prev.end=Math.max(prev.end,span.end);
    else merged.push(span);
  }
  return merged;
}
