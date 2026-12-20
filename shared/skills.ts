import {
  getNativeSkillCatalog,
  getNativeTextEngine,
  type NativeSkillCatalog,
  type NativeSkillCatalogConstructor,
  type NativeSkillCatalogEntryInput
} from './nativeEngines';

export type SkillWorkflow={name:string;description:string;deprecated:boolean};
export type ChatSkill={name:string;description:string;workflows?:SkillWorkflow[]};
export type SkillMention={name:string;start:number;end:number};
export type SkillCaretMatch={start:number;end:number;query:string};
export type OutgoingSkillHit={skill:ChatSkill;start:number};
export type OutgoingSkillExtension={name:string;pattern:string};
export type PreparedOutgoingSkills={
  markdown:string;
  byToken:Map<string,OutgoingSkillHit>;
  extensions:OutgoingSkillExtension[];
};
export const skillCatalogTtlMs=30000;

let cachedSkillCatalogCtor:NativeSkillCatalogConstructor|null=null;
let skillCatalogCache=new WeakMap<readonly ChatSkill[],NativeSkillCatalog>();

function getNativeSkillCatalogHandle(catalog:readonly ChatSkill[]):NativeSkillCatalog|null{
  const Ctor=getNativeSkillCatalog();
  if(!Ctor)return null;
  if(Ctor!==cachedSkillCatalogCtor){
    cachedSkillCatalogCtor=Ctor;
    skillCatalogCache=new WeakMap<readonly ChatSkill[],NativeSkillCatalog>();
  }
  let handle=skillCatalogCache.get(catalog);
  if(!handle){
    handle=new Ctor(catalog as NativeSkillCatalogEntryInput[]);
    skillCatalogCache.set(catalog,handle);
  }
  return handle;
}

function isAsciiAlnumCode(code:number):boolean{
  return (code>=48 && code<=57) || (code>=65 && code<=90) || (code>=97 && code<=122);
}

function isSkillNameCode(code:number):boolean{
  return isAsciiAlnumCode(code) || code===95 || code===46 || code===58 || code===45;
}

function isMentionPrevBlockedCode(code:number):boolean{
  return isAsciiAlnumCode(code) || code===95 || code===36 || code===92;
}

/** Extracts `$skill` mentions from prose while ignoring code blocks, inline code, and escaped literals. */
export function skillMentions(text:string):SkillMention[]{
  if(!text || !text.includes('$'))return [];
  const native=getNativeTextEngine();
  if(native)return native.skillMentions(text);
  const mentions:SkillMention[]=[];
  const pattern=/```[\s\S]*?(?:```|$)|`[^`\n]*(?:`|(?=\n|$))|(?<![\w$\\])\$([a-zA-Z0-9][\w.:-]*)/g;
  for(const match of text.matchAll(pattern)){
    if(!match[1])continue;
    const name=match[1].replace(/[.:]+$/,'');
    mentions.push({name,start:match.index,end:match.index+1+name.length});
  }
  return mentions;
}

/** Returns the active `$skill` prefix at a collapsed caret position, or `null` if none applies. */
export function skillAtCaret(text:string,start:number,end:number):SkillCaretMatch|null{
  if(start!==end || start<=0 || start>text.length || !Number.isSafeInteger(start))return null;
  let nameStart=start;
  while(nameStart>0 && isSkillNameCode(text.charCodeAt(nameStart-1)))nameStart--;
  if(nameStart===0 || text.charCodeAt(nameStart-1)!==36)return null;
  const dollar=nameStart-1;
  if(dollar>0 && isMentionPrevBlockedCode(text.charCodeAt(dollar-1)))return null;
  if(nameStart<start && !isAsciiAlnumCode(text.charCodeAt(nameStart)))return null;
  const native=getNativeTextEngine();
  if(native)return native.skillAtCaret(text,start,end);
  const before=text.slice(0,start);
  // Use the same literal/code rules as sending, including a just-typed '$'.
  const probe=before+'x';
  if(!skillMentions(probe).some(m=>m.start===dollar && m.end===probe.length))return null;
  let tailEnd=start;
  while(tailEnd<text.length && isSkillNameCode(text.charCodeAt(tailEnd)))tailEnd++;
  return {start:dollar,end:tailEnd,query:text.slice(nameStart,start)};
}

export function mentionedSkillNames(text:string){
  if(!text || !text.includes('$'))return new Set<string>();
  return new Set(skillMentions(text).map(m=>m.name));
}

export function removeSkillMention(text:string,name:string):string{
  if(!text || !name || !text.includes('$'))return text;
  const targets=skillMentions(text).filter(m=>m.name===name);
  if(!targets.length)return text;
  let out='',pos=0;
  for(const m of targets){
    let start=m.start,end=m.end;
    if(text[end]===' ')end++;
    else if(start>pos && text[start-1]===' ')start--;
    out+=text.slice(pos,start);
    pos=end;
  }
  return (out+text.slice(pos)).replace(/^[ \t]+/,'');
}

const leadingSkillPattern=/\$([a-zA-Z0-9][\w.:-]*)(?:\s+|$)/y;
const leadingCandidatePattern=/^\$[a-zA-Z0-9][\w.:-]*(?:\s|[.:]$)/;

export function hasLeadingSkillMention(text:string):boolean{
  return text.startsWith('$') && /^\$[a-zA-Z0-9][\w.:-]*\s/.test(text);
}

export function splitLeadingSkills<T extends ChatSkill>(text:string,catalog:T[]):{skills:T[];prefix:string;body:string}{
  if(!text || text[0]!=='$' || !catalog.length || !leadingCandidatePattern.test(text)){
    return {skills:[],prefix:'',body:text};
  }
  const catalogHandle=getNativeSkillCatalogHandle(catalog);
  if(catalogHandle){
    const result=catalogHandle.splitLeadingSkills(text);
    if(!result.indices.length)return {skills:[],prefix:result.prefix,body:result.body};
    const skills:T[]=[];
    for(const idx of result.indices){
      const matched=catalog[idx];
      if(matched)skills.push(matched);
    }
    return {skills,prefix:result.prefix,body:result.body};
  }
  const native=getNativeTextEngine();
  if(native){
    const input=catalog.some(s=>s.description || s.workflows!==undefined)
      ? catalog.map(s=>({name:s.name,description:''}))
      : catalog;
    const result=native.splitLeadingSkills(text,input);
    if(!result.skills.length)return {skills:[],prefix:result.prefix,body:result.body};
    if(result.skills.length===1){
      const target=result.skills[0].name;
      for(let i=catalog.length-1;i>=0;i--){
        if(catalog[i].name===target)return {skills:[catalog[i]],prefix:result.prefix,body:result.body};
      }
      return {skills:[],prefix:result.prefix,body:result.body};
    }
    const byName=new Map(catalog.map(s=>[s.name,s]));
    const skills:T[]=[];
    for(const item of result.skills){
      const matched=byName.get(item.name);
      if(matched)skills.push(matched);
    }
    return {skills,prefix:result.prefix,body:result.body};
  }
  const byName=new Map(catalog.map(s=>[s.name,s]));
  const skills:T[]=[];
  const seen=new Set<string>();
  let pos=0;
  while(pos<text.length){
    leadingSkillPattern.lastIndex=pos;
    const match=leadingSkillPattern.exec(text);
    if(!match)break;
    const name=match[1].replace(/[.:]+$/,'');
    const skill=byName.get(name);
    if(!skill)break;
    if(match[0].length===1+name.length && pos+match[0].length===text.length)break;
    if(!seen.has(name)){seen.add(name);skills.push(skill);}
    pos+=match[0].length;
  }
  return {skills,prefix:text.slice(0,pos),body:text.slice(pos)};
}

export function applyPickedSkill(text:string,tok:{start:number;end:number},name:string,catalog:ChatSkill[]){
  const {skills,prefix}=splitLeadingSkills(text,catalog);
  const dropPrevSpace=tok.start>prefix.length && text[tok.start-1]===' ' && (tok.end===text.length || text[tok.end]===' ');
  const cutStart=dropPrevSpace?tok.start-1:tok.start;
  const cleaned=text.slice(0,cutStart)+text.slice(tok.end);
  const already=skills.some(s=>s.name===name) || mentionedSkillNames(cleaned).has(name);
  if(already)return {text:cleaned,caret:cutStart,workflowStart:cutStart};
  const added='$'+name+' ';
  const next=prefix+added+cleaned.slice(prefix.length).replace(/^ /,'');
  const delta=next.length-cleaned.length;
  const workflowStart=prefix.length+added.length;
  return {text:next,caret:Math.max(workflowStart,cutStart+delta),workflowStart};
}

export function selectSkills<T extends ChatSkill>(names:ReadonlySet<string>,catalog:T[]):T[]{
  if(!names.size)return [];
  const byName=new Map(catalog.map(skill=>[skill.name,skill]));
  const selected:T[]=[];
  for(const name of names){
    const skill=byName.get(name);
    if(skill)selected.push(skill);
  }
  return selected;
}

export function filterSkills<T extends ChatSkill>(catalog:T[],query:string):T[]{
  if(!catalog.length)return catalog;
  const q=query.trim();
  if(!q)return catalog;
  const catalogHandle=getNativeSkillCatalogHandle(catalog);
  if(catalogHandle){
    const indices=catalogHandle.filterSkills(q);
    if(!indices.length)return [];
    const out:T[]=[];
    for(const idx of indices){
      const matched=catalog[idx];
      if(matched)out.push(matched);
    }
    return out;
  }
  const native=getNativeTextEngine();
  if(native){
    const input=catalog.some(s=>s.workflows!==undefined)
      ? catalog.map(s=>({name:s.name,description:s.description??''}))
      : catalog;
    const filtered=native.filterSkills(input,q);
    if(!filtered.length)return [];
    const single=new Map<string,T>();
    let dupes:Map<string,T[]>|null=null;
    for(const skill of catalog){
      const key=skill.name+'\0'+(skill.description??'');
      const existing=single.get(key);
      if(existing===undefined && !dupes?.has(key)){
        single.set(key,skill);
      }else{
        if(!dupes)dupes=new Map<string,T[]>();
        let list=dupes.get(key);
        if(!list){
          list=existing!==undefined?[existing]:[];
          single.delete(key);
          dupes.set(key,list);
        }
        list.push(skill);
      }
    }
    const offsets=dupes?new Map<string,number>():null;
    const out:T[]=[];
    for(const item of filtered){
      const key=item.name+'\0'+(item.description??'');
      const one=single.get(key);
      if(one!==undefined){
        out.push(one);
        continue;
      }
      const list=dupes?.get(key);
      if(!list || !offsets)continue;
      const idx=offsets.get(key)??0;
      if(idx<list.length){
        out.push(list[idx]);
        offsets.set(key,idx+1);
      }
    }
    return out;
  }
  const lower=q.toLowerCase();
  const ranked:{skill:T;rank:number}[]=[];
  for(const skill of catalog){
    const name=skill.name.toLowerCase();
    let rank=-1;
    if(name===lower)rank=0;
    else if(name.startsWith(lower))rank=1;
    else if(name.split(/[-_.:]+/).some(part=>part.startsWith(lower)))rank=2;
    else if(name.includes(lower))rank=3;
    else if((skill.description??'').toLowerCase().includes(lower))rank=4;
    if(rank>=0)ranked.push({skill,rank});
  }
  return ranked.sort((a,b)=>a.rank-b.rank).map(item=>item.skill);
}

export function prepareOutgoingSkills(body:string,skills?:ChatSkill[]):PreparedOutgoingSkills|null{
  if(!skills?.length || !body || !body.includes('$'))return null;
  const catalogHandle=getNativeSkillCatalogHandle(skills);
  if(catalogHandle){
    const prepared=catalogHandle.prepareOutgoingSkills(body);
    if(!prepared)return null;
    const byToken=new Map<string,OutgoingSkillHit>();
    for(const hit of prepared.tokens){
      const matched=skills[hit.skillIndex];
      if(matched)byToken.set(hit.token,{skill:matched,start:hit.start});
    }
    return {markdown:prepared.markdown,byToken,extensions:prepared.extensions};
  }
  const native=getNativeTextEngine();
  if(native){
    const input=skills.some(s=>s.description || s.workflows!==undefined)
      ? skills.map(s=>({name:s.name,description:''}))
      : skills;
    const prepared=native.prepareOutgoingSkills(body,input);
    if(!prepared)return null;
    const byName=new Map(skills.map(skill=>[skill.name,skill]));
    const byToken=new Map<string,OutgoingSkillHit>();
    for(const hit of prepared.tokens){
      const matched=byName.get(hit.skill.name);
      if(matched)byToken.set(hit.token,{skill:matched,start:hit.start});
    }
    return {markdown:prepared.markdown,byToken,extensions:prepared.extensions};
  }
  const byName=new Map(skills.map(skill=>[skill.name,skill]));
  const hits:{skill:ChatSkill;start:number;end:number}[]=[];
  for(const m of skillMentions(body)){
    const skill=byName.get(m.name);
    if(skill)hits.push({skill,start:m.start,end:m.end});
  }
  if(!hits.length)return null;
  let prefix='SKM';
  while(body.includes(prefix))prefix+='X';
  const byToken=new Map<string,OutgoingSkillHit>();
  let offset=0,markdown='';
  for(let i=0;i<hits.length;i++){
    const hit=hits[i];
    const token=prefix+i+'Z';
    byToken.set(token,{skill:hit.skill,start:hit.start});
    markdown+=body.slice(offset,hit.start)+token;
    offset=hit.end;
  }
  markdown+=body.slice(offset);
  const extensions:OutgoingSkillExtension[]=[{name:'skill-mention',pattern:prefix+'[0-9]+Z'}];
  return {markdown,byToken,extensions};
}

export function inferCaret(prev:string,next:string,sel:{start:number;end:number}){
  const start=Math.max(0,Math.min(sel.start,prev.length));
  const end=Math.max(start,Math.min(sel.end,prev.length));
  const tail=prev.length-end;
  const pos=next.length-tail;
  if(pos>=start && prev.slice(0,start)===next.slice(0,start) && prev.slice(end)===next.slice(pos)){
    return {start:pos,end:pos};
  }
  if(start===end && next.length<prev.length){
    const removed=prev.length-next.length;
    const back=start-removed;
    if(back>=0 && prev.slice(0,back)===next.slice(0,back) && prev.slice(end)===next.slice(back)){
      return {start:back,end:back};
    }
    if(prev.slice(0,start)===next.slice(0,start) && prev.slice(start+removed)===next.slice(start)){
      return {start,end:start};
    }
  }
  let prefix=0,min=Math.min(prev.length,next.length);
  while(prefix<min && prev[prefix]===next[prefix])prefix++;
  let suffix=0;
  while(suffix<min-prefix && prev[prev.length-1-suffix]===next[next.length-1-suffix])suffix++;
  const inferred=next.length-suffix;
  return {start:inferred,end:inferred};
}
