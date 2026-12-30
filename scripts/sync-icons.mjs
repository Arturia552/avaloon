import fs from 'node:fs';
import {fileURLToPath} from 'node:url';

const root=new URL('../', import.meta.url);
const {icons,brand}=JSON.parse(fs.readFileSync(new URL('scripts/icons.manifest.json',root),'utf8'));
const write=(file,content)=>fs.writeFileSync(new URL(file,root),content+'\n');
const groups={};
const definitions=[];
fs.mkdirSync(new URL('assets/icons/',root),{recursive:true});
fs.mkdirSync(new URL('assets/brand/',root),{recursive:true});
if(brand.head.replace(/\d+/g,'')!==brand.orb.replace(/\d+/g,''))
  throw new Error('Cat and core must have matching control points');

for(const [name,{label,category,...icon}] of Object.entries(icons)){
  if(!/^[a-z][a-zA-Z]+$/.test(name) || !icon.d.startsWith('M') || !icon.motion)
    throw new Error('Invalid icon '+name);
  (groups[category]??={})[name]=[label,icon.d,icon.detail??'',icon.motion];
  definitions.push(`  ${name}: ${JSON.stringify(icon)}`);
  const paths=[icon.d,icon.detail].filter(Boolean).map(d=>`  <path d="${d}"/>`).join('\n');
  write(`assets/icons/${name}.svg`,`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24" fill="${icon.fill?'currentColor':'none'}" stroke="currentColor" stroke-width="${icon.weight??1.75}" stroke-linecap="round" stroke-linejoin="round">
${paths}
</svg>`);
}

write('assets/brand/avaloon.svg',`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1254 1254" fill="#0d1019">
  <title>Avaloon</title>
  <style>
    @media (prefers-reduced-motion:no-preference) {
      .eyes {transform-origin:426px 375px;animation:blink 5.2s infinite}
      .tail {transform-origin:690px 1080px;stroke-dasharray:1;animation:wake .54s ease-out,sway 5.2s ease-in-out infinite}
    }
    @keyframes blink {0%,47%,51%,100%{transform:scaleY(1)}49%{transform:scaleY(.04)}}
    @keyframes wake {from{stroke-dashoffset:1}to{stroke-dashoffset:0}}
    @keyframes sway {25%{transform:rotate(3deg)}75%{transform:rotate(-3deg)}}
  </style>
  <path d="${brand.body}"/>
  <path class="tail" pathLength="1" d="${brand.tail}" fill="none" stroke="#0d1019" stroke-width="89" stroke-linecap="round"/>
  <path d="${brand.head} ${brand.whiskers}"/>
  <path fill="#4ce9c4" d="${brand.nose}"/>
  <g class="eyes">
    <path fill="#4ce9c4" d="${brand.eyes}"/>
    <g transform="rotate(13 426 355)">
      <ellipse cx="426" cy="354" rx="13" ry="35"/>
      <ellipse cx="583" cy="355" rx="9" ry="28"/>
    </g>
  </g>
</svg>`);

const adaptiveTransform='translate(26.481 20.855) scale(0.05115)';
const parseBrandSubpaths=d=>{
  const tokens=d.match(/[a-zA-Z]|[-+]?(?:\d+\.?\d*|\.\d+)/g)??[];
  const subpaths=[];
  let i=0,cx=0,cy=0,sx=0,sy=0,cur=null;
  const num=()=>Number(tokens[i++]);
  while(i<tokens.length){
    const cmd=tokens[i++];
    if(cmd==='M'){
      cx=num();cy=num();sx=cx;sy=cy;
      cur={start:[cx,cy],segs:[]};
      subpaths.push(cur);
      while(i<tokens.length&&!/[a-zA-Z]/.test(tokens[i])){const x=num(),y=num();cur.segs.push(['L',cx,cy,x,y]);cx=x;cy=y;}
    }else if(cmd==='L'){
      while(i<tokens.length&&!/[a-zA-Z]/.test(tokens[i])){const x=num(),y=num();cur.segs.push(['L',cx,cy,x,y]);cx=x;cy=y;}
    }else if(cmd==='Q'){
      while(i<tokens.length&&!/[a-zA-Z]/.test(tokens[i])){const x1=num(),y1=num(),x2=num(),y2=num();cur.segs.push(['Q',cx,cy,x1,y1,x2,y2]);cx=x2;cy=y2;}
    }else if(cmd==='C'){
      while(i<tokens.length&&!/[a-zA-Z]/.test(tokens[i])){const x1=num(),y1=num(),x2=num(),y2=num(),x3=num(),y3=num();cur.segs.push(['C',cx,cy,x1,y1,x2,y2,x3,y3]);cx=x3;cy=y3;}
    }else if(cmd==='Z'||cmd==='z'){
      if(cx!==sx||cy!==sy)cur.segs.push(['L',cx,cy,sx,sy]);
      cx=sx;cy=sy;
    }else throw new Error('Unsupported brand path command: '+cmd);
  }
  return subpaths;
};
const subpathSignedArea=sp=>{
  const pts=[sp.start];
  for(const s of sp.segs){
    if(s[0]==='L')pts.push([s[3],s[4]]);
    else if(s[0]==='Q'){
      for(let k=1;k<=24;k++){const t=k/24,u=1-t;pts.push([u*u*s[1]+2*u*t*s[3]+t*t*s[5],u*u*s[2]+2*u*t*s[4]+t*t*s[6]]);}
    }else if(s[0]==='C'){
      for(let k=1;k<=24;k++){const t=k/24,u=1-t;pts.push([u*u*u*s[1]+3*u*u*t*s[3]+3*u*t*t*s[5]+t*t*t*s[7],u*u*u*s[2]+3*u*u*t*s[4]+3*u*t*t*s[6]+t*t*t*s[8]]);}
    }
  }
  let area=0;
  for(let i=0;i<pts.length;i++){const [x0,y0]=pts[i],[x1,y1]=pts[(i+1)%pts.length];area+=x0*y1-x1*y0;}
  return area/2;
};
const toCutoutPath=d=>parseBrandSubpaths(d).map(sp=>{
  const rev=subpathSignedArea(sp)>0;
  const segs=rev?[...sp.segs].reverse():sp.segs;
  const last=sp.segs[sp.segs.length-1];
  const start=rev?(last[0]==='L'?[last[3],last[4]]:last[0]==='Q'?[last[5],last[6]]:[last[7],last[8]]):sp.start;
  let out=`M${start[0]} ${start[1]}`;
  for(const s of segs){
    if(!rev)out+=s[0]==='L'?`L${s[3]} ${s[4]}`:s[0]==='Q'?`Q${s[3]} ${s[4]} ${s[5]} ${s[6]}`:`C${s[3]} ${s[4]} ${s[5]} ${s[6]} ${s[7]} ${s[8]}`;
    else out+=s[0]==='L'?`L${s[1]} ${s[2]}`:s[0]==='Q'?`Q${s[3]} ${s[4]} ${s[1]} ${s[2]}`:`C${s[5]} ${s[6]} ${s[3]} ${s[4]} ${s[1]} ${s[2]}`;
  }
  return out+'Z';
}).join('');
const monoCutouts=`${toCutoutPath(brand.eyes)} ${toCutoutPath(brand.nose)}`;

write('assets/brand/android-adaptive-foreground.svg',`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 108 108" width="432" height="432" fill="#0d1019">
  <title>Avaloon</title>
  <g transform="${adaptiveTransform}">
    <path d="${brand.body}"/>
    <path d="${brand.tail}" fill="none" stroke="#0d1019" stroke-width="89" stroke-linecap="round"/>
    <path d="${brand.head} ${brand.whiskers}"/>
    <path fill="#4ce9c4" d="${brand.nose}"/>
    <path fill="#4ce9c4" d="${brand.eyes}"/>
    <g transform="rotate(13 426 355)">
      <ellipse cx="426" cy="354" rx="13" ry="35"/>
      <ellipse cx="583" cy="355" rx="9" ry="28"/>
    </g>
  </g>
</svg>`);

write('assets/brand/android-adaptive-monochrome.svg',`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 108 108" width="432" height="432" fill="#ffffff">
  <title>Avaloon</title>
  <g transform="${adaptiveTransform}">
    <path d="${brand.body}"/>
    <path d="${brand.tail}" fill="none" stroke="#ffffff" stroke-width="89" stroke-linecap="round"/>
    <path d="${brand.head} ${brand.whiskers} ${monoCutouts}"/>
    <g transform="rotate(13 426 355)">
      <ellipse cx="426" cy="354" rx="13" ry="35"/>
      <ellipse cx="583" cy="355" rx="9" ry="28"/>
    </g>
  </g>
</svg>`);

write('assets/brand/core.svg',`<svg xmlns="http://www.w3.org/2000/svg" viewBox="-100 -100 200 200">
  <title>Avaloon AI</title>
  <style>
    @media (prefers-reduced-motion:no-preference) {
      .weave {animation:turn 5.2s linear infinite;transform-origin:50% 50%}
    }
    @keyframes turn {to{transform:rotate(360deg)}}
  </style>
  <circle r="66" fill="#0d1019"/>
  <g class="weave" fill="none" stroke-width="3">
${Array.from({length:8},(_,i)=>`    <ellipse rx="92" ry="${38+i*3}" stroke="${i%2?'#4ce9c4':'#32b69c'}" transform="rotate(${i*22.5})"/>`).join('\n')}
  </g>
  <path fill="#87ffe0" transform="scale(2.1) translate(-11.5 -12.5)" d="${icons.skill.d}"/>
</svg>`);

const header='// Generated by scripts/sync-icons.mjs from scripts/icons.manifest.json.';
write('shared/ui/icons.generated.ts',`${header}
export interface IconDef {
  d:string;
  detail?:string;
  motion:string;
  fill?:boolean;
  weight?:number;
}
export const iconDefs = {
${definitions.join(',\n')}
} as const satisfies Record<string, IconDef>;
export type SymbolName = keyof typeof iconDefs;
export const brandPaths = ${JSON.stringify(brand,null,2)} as const;`);
write('docs/icon-lab/catalog.js',`${header}
const groups = ${JSON.stringify(groups,null,2)}
const brand = ${JSON.stringify(brand,null,2)}`);
console.log(`Synced ${definitions.length} symbols to ${fileURLToPath(new URL('assets/icons/',root))}, NSH and the preview.`);
