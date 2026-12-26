import mermaidAssetUrl from '../mobile/assets/canvas/mermaid.min.js?url';

export const MERMAID_ASSET_URL=mermaidAssetUrl;

let cachedMermaidScript:string|null=null;
let inflightMermaidLoad:Promise<string>|null=null;

export function peekMermaidScript():string|null{
  return cachedMermaidScript;
}

export function resetMermaidScriptCache():void{
  cachedMermaidScript=null;
  inflightMermaidLoad=null;
}

function isLikelyMermaidBundle(text:string):boolean{
  const trimmed=text.trim();
  if(trimmed.length<128)return false;
  if(trimmed.startsWith('<!doctype') || trimmed.startsWith('<html'))return false;
  return trimmed.includes('mermaid');
}

export async function loadMermaidScript(options?:{signal?:AbortSignal}):Promise<string>{
  options?.signal?.throwIfAborted();
  if(cachedMermaidScript!==null)return cachedMermaidScript;
  if(!inflightMermaidLoad){
    inflightMermaidLoad=(async ()=>{
      if(!mermaidAssetUrl){
        throw new Error('离线 Mermaid 运行时资源路径不可用');
      }
      const res=await fetch(mermaidAssetUrl);
      if(!res.ok){
        throw new Error(`离线 Mermaid 运行时加载失败（HTTP ${res.status}）`);
      }
      const text=await res.text();
      if(!isLikelyMermaidBundle(text)){
        throw new Error('离线 Mermaid 运行时内容无效，请切换至源码视图查看');
      }
      cachedMermaidScript=text;
      return text;
    })().catch(err=>{
      inflightMermaidLoad=null;
      throw err;
    });
  }
  const script=await inflightMermaidLoad;
  options?.signal?.throwIfAborted();
  return script;
}
