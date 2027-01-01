export function deferEffect(run:()=>void){
  let active=true;
  queueMicrotask(()=>{if(active)run();});
  return ()=>{active=false;};
}
