import {Path2D,type CanvasRenderingContext2D} from 'nsh';

const {sin,cos,round,floor,abs,min,max,PI}=Math;
const TAU=2*PI;

// Based on aurora-cat-pixel-motion v1, in source pixels relative to the paws.
export const PIXEL_CAT_FPS=16;
export const PIXEL_CAT_FRAMES={
  idle:96,walk:16,run:12,turn:48,jump:36,wash:72,nap:96,celebrate:48,
  perch:96,stretch:48,bristle:32,dragged:32,peek:48
} as const;

export type PixelCatAction=keyof typeof PIXEL_CAT_FRAMES;

export type PixelCatOptions={
  action:PixelCatAction;
  frameIndex:number;
  anchorX:number;
  anchorY:number;
  facing:number;
  scale?:number;
  dpr?:number;
  alpha?:number;
  dark?:boolean;
  useLift?:boolean;
  shadow?:boolean;
  gaze?:{x:number;y:number};
  patFrame?:number;
  accessories?:readonly string[];
  languageHint?:string;
};

function clamp(x:number,a=0,b=1){
  return min(b,max(a,x));
}

function curve(t:number,...keys:number[]){
  for(let i=2;i<keys.length;i+=2){
    if(t<=keys[i]){
      const u=clamp((t-keys[i-2])/(keys[i]-keys[i-2]));
      return keys[i-1]+(keys[i+1]-keys[i-1])*u;
    }
  }
  return keys[keys.length-1];
}

function pulse(t:number,a:number,b:number,c:number){
  return curve(t,a,0,b,1,c,0);
}

function pose(action:PixelCatAction,t:number){
  const wave=sin(TAU*t/32);
  const p={
    t,action,direction:1,lean:0,squash:0,wide:0,lift:0,face:0,eyes:0,up:0,blink:0,earL:0,earR:0,
    tail:1,tailY:round(2*wave),flame:floor(t/3)%4,hind:[[0,0],[0,0]],front:[[0,0],[0,0]],
    open:0,happy:0,nap:0,curl:0,lick:0,heart:0,spark:0,dust:0
  };
  const [farHind,nearHind]=p.hind;
  const [farFront,nearFront]=p.front;
  if(action==='idle'||action==='perch'){
    p.squash=curve(t,0,0,14,-1,23,-1,36,1,46,0,62,-1,71,-1,83,1,96,0);
    p.eyes=curve(t,0,0,11,0,13,-1,34,-1,37,0,58,0,60,1,73,1,77,0);
    p.face=curve(t,0,0,14,0,19,-1,34,-1,41,0,61,0,65,1,76,1,82,0);
    p.earL=3*pulse(t,15,17,20)+1.8*pulse(t,21,22,24);
    p.earR=3*pulse(t,63,64,68);
    p.blink=max(pulse(t,4,6,8),pulse(t,42,44,46),pulse(t,47,48,50),pulse(t,84,86,88));
    p.lean=curve(t,0,0,22,0,27,-1,33,-1,39,0);
    if(action==='idle')nearFront[1]=2*pulse(t,27,31,35);
    if(action==='perch'){
      p.squash+=2;
      p.wide=1;
      p.tailY+=6;
      farFront[0]=2;
      nearFront[0]=2;
      nearHind[0]=-2;
    }
  }else if(action==='walk'||action==='run'){
    // Contact travels opposite to world motion at 1 px/frame walking, 2 running.
    const run=action==='run',cycle=PIXEL_CAT_FRAMES[action];
    function stride(offset:number){
      const r=(t+offset)%cycle;
      if(run){
        const step=curve(r,0,-4,4,4,5,5,7,3,10,-4,11,-5,12,-4);
        return [step,[0,0,0,0,0,2,4,5,5,4,3,1][r]];
      }
      const step=curve(r,0,-5,10,5,11,5,15,-5,16,-5);
      return [step,[0,0,0,0,0,0,0,0,0,0,0,1,3,4,3,1][r]];
    }
    // The hind foot leads its forefoot by a quarter cycle at a walk.
    p.front=[stride(cycle/2),stride(0)];
    p.hind=run?[stride(0),stride(6)]:[stride(12),stride(4)];
    const r=t%(cycle/2);
    p.squash=run?[0,1,1,0,-1,-1][r]:[0,0,1,1,0,0,-1,-1][r];
    p.lean=run?-2:-1;
    p.face=run?-2:-1;
    p.eyes=-1;
    p.tailY=run?7+2*sin(TAU*(t-2)/6):2+2*sin(TAU*(t-2)/16);
    p.earL=run?2+p.squash*.45:1+p.squash*.6;
    p.earR=run?3+p.squash*.45:p.squash*.4;
    p.dust=run&&r<4?r+1:0;
  }else if(action==='turn'){
    const s=t<24?1:-1,u=t%24;
    p.eyes=s*curve(u,0,-1,4,-1,6,1);
    p.face=s*curve(u,0,-1,4,-1,10,2,17,1);
    p.direction=s*curve(u,0,1,5,1,11,0,18,-1);
    p.tail=s*curve(u,0,1,10,1,15,0,21,-1);
    p.squash=2*pulse(u,6,9,12)-pulse(u,10,13,15)+pulse(u,14,16,19);
    const first=pulse(u,5,8,11),second=pulse(u,11,14,17);
    farFront[1]=nearHind[1]=3*first;
    nearFront[1]=farHind[1]=3*second;
    farFront[0]=nearHind[0]=2*s*first;
    nearFront[0]=farHind[0]=2*s*second;
    p.earL=2*pulse(u,5,7,10);
    p.earR=2*pulse(u,8,10,12);
    p.blink=pulse(u,8,9,11);
    p.tailY=2*sin(TAU*u/24)+4*pulse(u,12,16,20);
  }else if(action==='jump'||action==='celebrate'){
    const joy=action==='celebrate',u=joy?(t<18?t:t-18):t;
    const start=joy?5:9,end=joy?15:23,part=clamp((u-start)/(end-start)),air=4*part*(1-part);
    const land=pulse(u,end-1,end+1,end+4);
    p.lift=air*(joy?(t<18?8:5):15);
    p.squash=(joy?3:5)*pulse(u,start-6,start-2,start)-3*pulse(u,start-1,start+1,start+4)+4*land-1.7*pulse(u,end+3,end+5,end+9);
    p.wide=p.squash*.42;
    p.earL=p.earR=max(0,p.squash*.65)+2*pulse(u,start+1,start+3,start+6);
    p.tailY=curve(u,0,0,start-2,4,start+2,8,end-3,-4,end+1,1,end+3,6,end+6,-1,end+9,0);
    p.up=-pulse(u,0,start-1,end-3);
    p.blink=joy?0:max(pulse(u,start-4,start-2,start),land);
    farHind[1]=nearHind[1]=4*air;
    farHind[0]=-air;
    nearHind[0]=air;
    p.happy=joy?curve(t,0,0,3,1,36,1,41,0):0;
    p.open=joy?p.happy:air;
    farFront[1]=nearFront[1]=(joy?15:5)*air;
    farFront[0]=-2*air;
    nearFront[0]=(joy?10:-2)*air;
    p.dust=u>=end&&u<end+5?u-end+1:0;
    p.spark=joy?air:0;
    if(joy)p.heart=curve(t,0,0,3,1,31,1,38,0);
  }else if(action==='wash'){
    const u=t<64?t%32:0;
    const a=curve(u,0,0,5,1,14,1,20,0,32,0);
    const b=curve(u,0,0,14,0,19,1,22,1,29,0,32,0);
    p.face=-a-b;
    p.squash=2*a+b;
    p.lick=max(pulse(u,5,7,9),pulse(u,10,12,14));
    p.blink=max(.65*a,b);
    p.earL=3*b;
    p.lean=-b;
    nearFront[0]=curve(u,0,0,5,-1,14,-1,19,-7,22,-7,29,0);
    nearFront[1]=curve(u,0,0,5,12,14,12,19,19,22,19,29,0);
    p.tailY=3+wave*2;
  }else if(action==='nap'){
    p.nap=curve(t,0,0,5,.16,11,.72,17,1,78,1,86,.35,94,0);
    p.curl=curve(t,0,0,8,0,18,1,75,1,87,0);
    p.squash=p.nap*(8+sin((t-17)*TAU/32));
    p.wide=2*p.nap;
    p.blink=curve(t,0,0,4,.55,7,.35,11,1,80,1,83,.55,86,1,91,0);
    p.earR=3*p.nap+2*pulse(t,55,57,59);
    p.earL=3*p.nap;
    p.tailY=10*p.curl;
    p.tail=1-.9*p.curl;
    p.face=-p.nap;
    nearHind[0]=-3*p.nap;
    farFront[0]=3*p.nap;
  }else if(action==='stretch'){
    const reach=curve(t,0,0,6,.15,15,1,30,1,38,.2,47,0);
    p.squash=6*reach;
    p.wide=2*reach;
    p.lean=-2*reach;
    p.tailY=-4*reach;
    p.happy=reach;
    p.open=pulse(t,12,23,33);
    farFront[0]=-4*reach;
    nearFront[0]=-5*reach;
  }else if(action==='bristle'){
    p.squash=-2;
    p.wide=1;
    p.earL=p.earR=3;
    p.tailY=-4+sin(TAU*t/8);
    p.open=pulse(t,0,4,12);
  }else if(action==='dragged'){
    p.squash=-3;
    p.wide=-2;
    p.earL=p.earR=2;
    p.up=1;
    p.tailY=11+2*wave;
    p.open=1;
    farFront[1]=1+2*wave;
    nearFront[1]=1-2*wave;
    farHind[1]=1+2*wave;
    nearHind[1]=1-2*wave;
  }else if(action==='peek'){
    const lean=curve(t,0,0,7,1,35,1,47,0);
    p.lean=-2*lean;
    p.face=-2*lean;
    p.squash=3-2*lean;
    p.eyes=-1;
    p.earL=2*pulse(t,10,13,16);
    p.blink=pulse(t,28,30,32);
    farFront[0]=-2*lean;
  }
  return p;
}

type Pose=ReturnType<typeof pose>;

const pal:Record<string,string>={
  k:'#131329',s:'#24203c',b:'#343159',d:'#4b4774',v:'#70679c',l:'#a29acb',
  p:'#f39eb4',m:'#55ebcf',t:'#2896ac',a:'#adffda',w:'#fffce9',f:'#e0739a',
  g:'#b0a5e2',r:'#7561ae',e:'#ffd989',i:'#47375f'
};
const ears=[
  '..kk......','.klvk.....','.kvdbk....','kvssdbk...','kvpfsdbk..',
  'kdppffsbk.','kbsppfsbbk','kbsffvbbbk','kbbddbbbbk','kbbbbbbbbk','kbbbbbbbbk'
];
const paw=['.ddbbb.','kvdbbsk','kdbbbsk','ksbsbsk','.kkkkk.'];
const farPaw=['.bbsss.','kbssssk','kbssssk','ksbsssk','.kkkkk.'];
const pads=['..kkkk..','.kbdbbk.','kpbbpbpk','kbbppbbk','kbppppbk','ksbppbsk','.kkkkkk.'];
const fire=[
  '.....a.....','....ma.....','....ma...m.','...maam.mm.',
  '.m.maammam.','.mmmaaaaam.','..maawaamm.','.maawwwamt.',
  '.tmaawaamt.','..tmaammt..','...tmmtt...','....ttt....'
];
const quilt=[
  '....kkkkkkkkkkkkkkkkkkkkk..','..kkvddddddddbbbbbbbbbbbbkk',
  '.kmaaaaammmttvvddddbbbbbbsb','kmaawaaaammtvvddbbbbbbbbssb',
  'ktmaaaammmttvdddbbbbbbbsssk','.kttmmmttvvddbbbbbbssssssk.',
  '..kkkkkkkkkkkkkkkkkkkkkkk..'
];

const glasses=[
  '..maaaaaam..','.m........m.','m.w........m','m..........m','m..........m',
  'm..........m','m..........m','m..........m','.t........t.','..tmmmmmmt..'
];
const cap=[
  '......kkkkkk......','....kkgrrrrrkk....','..kkgrrwrrriikkk..',
  '.kgrrrwewrrrik.ak.','.krrrrrwrrrriikwwk',
  'kaaaaaaaaaaaaakak.','kwwwwwwwwwwwwwk...',
  '.kkkkkkkkkkkkk....'
];
const pin=['..a..','.ama.','amwma','.ama.','..a..'];

function sprite(p:Pose,accessories:readonly string[]){
  const rows=Array.from({length:48},()=>Array<string>(48).fill('.'));
  const pivot=round(23.5-3.5*clamp(p.tail,-1,1));
  function box(x:number,y:number,w:number,h:number,k:string){
    x=round(x)+pivot-19;
    y=round(y)+45;
    for(let j=max(0,y);j<min(48,y+h);j++){
      for(let i=max(0,x);i<min(48,x+w);i++)rows[j][i]=k;
    }
  }
  function put(x:number,y:number,lines:readonly string[],mirror=false){
    lines.forEach((line,j)=>{
      for(let i=0;i<line.length;i++){
        if(line[i]!=='.')box(x+(mirror?line.length-1-i:i),y+j,1,1,line[i]);
      }
    });
  }
  const squash=round(p.squash);
  const head=round(-3*p.direction+p.lean);
  const top=-33+squash,chin=top+20;
  const sit=p.action==='perch'?1:p.nap;
  const belly=-6+round(4*sit+clamp(squash,-2,2)/2);
  const back=-19+round(3*sit+clamp(squash,-2,2)/2);
  const dir=p.tail<0?-1:1,off=round(abs(p.tail)*22);
  const tip=19+dir*off,ty=-24+round(p.tailY);
  if(abs(p.tail)>.17){
    for(let pass=0;pass<2;pass++)for(let j=0;j<=32;j++){
      const u=j*PI/64,xx=round(19+dir*(12+(off-12)*sin(u))),yy=round(-10+(ty+10)*(1-cos(u)));
      if(!pass)box(xx-3,yy-3,7,7,'k');
      else{
        box(xx-2,yy-2,5,5,j>26?'v':j>20?'d':'s');
        box(xx+dir*2,yy-1,1,3,j>25?'m':'v');
      }
    }
    box(tip-2,ty+2,5,2,'d');
    box(tip-2,ty+2,3,1,'r');
    box(tip-dir*2,ty+3,1,2,'v');
    box(tip-1,ty+4,2,1,'l');
    const flames=fire.slice();
    if(p.flame===1||p.flame===3)flames.splice(0,4,'......m....','.....am....','....mam....','..m.maa.mm.');
    if(p.flame===2)flames.splice(0,4,'...........','...a.......','...mm...a..','...mam.mm..');
    put(tip-5,ty-10,flames,dir<0);
    if(p.flame!==2)box(tip+dir*3,ty-12-p.flame,1,1,'a');
    if(p.flame>1)box(tip-dir*3,ty-12,1,1,'m');
  }

  // Foot heights are distances above the support plane, independent of the head bob.
  const side=p.direction<0?-1:1;
  function leg(front:boolean,near:boolean,overFace=false){
    const [dx,lift]=(front?p.front:p.hind)[near?1:0];
    const raised=front && (p.action==='wash'||p.action==='celebrate') && lift>4;
    if(raised!==overFace)return;
    const root=19+side*((front?-7:7)+(near?3:-3));
    const x=19+side*((front?-8:8)+(near?4:-4))+round(dx);
    const bottom=-round(lift);
    const shoulder=front?min(-9,chin+1):back+5;
    const start=raised?chin:shoulder;
    const end=bottom-3;
    if(raised && abs(end-start)<2)box(min(root,x)-1,start,abs(x-root)+3,2,'b');
    for(let j=min(start,end);j<=max(start,end);j++){
      const u=(j-start)/(end-start||1);
      const bend=front?sin(PI*u):-1.5*sin(TAU*u);
      const center=round(root+(x-root)*u+side*bend);
      const radius=!front && u>.06 && u<.55?4:3;
      box(center-radius,j,2*radius+1,1,'k');
      box(center-radius+1,j,2*radius-1,1,near?'b':'s');
      if(near){
        box(center-radius+1,j,1,1,'d');
        box(center+radius-1,j,1,1,'s');
      }
    }
    const pixels=raised && p.action==='celebrate'?pads:near||raised?paw:farPaw;
    put(x-3,bottom-pixels.length,pixels,!front);
  }

  leg(false,false);
  leg(true,false);
  const body=19+round(2*p.direction);
  for(let y=back;y<=belly;y++){
    const u=y-back,z=belly-y;
    const inset=max([8,5,3,2,1,1][u]??0,[6,3,2,1][z]??0);
    const radius=14-inset+round(p.wide*.5);
    const x=body-radius;
    box(x,y,2*radius+1,1,'k');
    if(!u||!z)continue;
    box(x+1,y,2*radius-1,1,'s');
    if(z>2)box(x+2,y,2*radius-4,1,'b');
    if(u<4)box(x+3,y,2*radius-6,1,u===1?'v':'d');
    if(z>3 && u>=4)box(x+2,y,2,1,'d');
  }
  leg(false,true);
  leg(true,true);
  if(!accessories.includes('aurora-collar')){
    put(16+head,chin+1,['vddvddv','.vdvdv.','..ddd..','...v...']);
  }

  for(let i=0;i<2;i++){
    const fold=min(3,round(i?p.earR:p.earL)),x=(i?22:7)+head;
    for(let j=0;j<ears.length;j++){
      const shift=round(fold*max(0,1-j/6)*.56)*(i?1:-1);
      put(x+shift,top-6+fold+j,[ears[j]],i===1);
    }
  }
  for(let j=top;j<=chin;j++){
    const u=j-top,z=chin-j;
    const e=max([8,5,3,2,2,1,1][u]??0,[8,5,3,2,1,1][z]??0);
    const x=5+e+head,n=29-2*e;
    box(x,j,n,1,'k');
    if(!u||!z)continue;
    box(x+1,j,n-2,1,'s');
    if(z>2)box(x+1,j,n-3,1,'b');
    if(z>4)box(x+1,j,1,1,u<10?'v':'d');
    if(z>7&&u<13)box(x+2,j,1,1,'d');
    if(u<4)box(x+2,j,n-4,1,u<2?'v':'d');
    if(z===2)box(x+3,j,n-7,1,'d');
    if(u>8&&z>5)box(x+n-2,j,1,1,u%4?'d':'v');
  }
  put(10+head,top+3,['..vvllv','vvv....','v......']);
  const fx=head+round(p.face);
  const fy=top+11;
  const gem=p.flame===0?'w':'a';
  const hasGlasses=accessories.includes('code-glasses');
  const star=['...m...','...a...','..aaa..','maa'+gem+'aam','..aaa..','...a...','...m...'];
  put(16+fx,top+1,hasGlasses?star.slice(1,-1):star);
  for(let i=0;i<2;i++){
    const x=(i?22:10)+fx,eye=round(p.eyes);
    if(p.happy>.4)put(x,fy-1,['..aaa..','.ma.am.','mt...tm']);
    else if(p.action==='bristle')put(x,fy-3,['kk.....','kmkk...','kawkkk.','kaakaak','ktaaatk','.kkkkk.'],!!i);
    else if(p.blink>.74)put(x,fy,['m.....m','.aaaaa.']);
    else if(p.blink>.31)put(x,fy-2,['.kkkkk.','kmkkkmk','kawkkak','ktaaatk','.kkkkk.']);
    else{
      put(x,fy-4,['..kkk..','.kmmmk.','kmmammk','kaaaaak','kaaaaak','kaaaaak','ktaaamk','.ktttk.','..kkk..']);
      const px=x+2+eye,py=fy-2+round(p.up);
      box(px,py,3,5,'k');
      box(px+1,py+4,1,1,'t');
      box(px,py,2,1,'w');
      box(px,py+1,1,1,'w');
      if(p.flame===0)box(px+2,py+3,1,1,'t');
    }
    put(x+(i?2:0),fy+(p.blink>.3?3:4),['.ppp.','pfpfp'],!!i);
  }
  put(17+fx,fy+1,p.open>.45?['kkkkk','.kpfk','..pp.']:['..p..','k.k.k','.k.k.']);

  if(accessories.includes('aurora-collar')){
    const y=chin;
    const neck=19+round(head*.7);
    box(neck-8,y,17,2,'t');
    box(neck-7,y,15,1,p.flame===0?'a':'m');
    put(neck-2,y,['.kkk.','kewek','keiek','.kkk.']);
  }
  if(hasGlasses){
    put(8+fx,fy-5,glasses);
    put(20+fx,fy-5,glasses);
    box(18+fx,fy-1,3,1,'a');
  }
  const capped=accessories.includes('night-cap');
  if(accessories.includes('constellation-halo')){
    const y=max(-42,top-(capped?11:9));
    const x=19+head;
    for(const side of [-1,1]){
      box(x-7,y+side*2,15,1,'m');
      box(x-11,y+side,4,1,'t');
      box(x+8,y+side,4,1,'t');
      box(x+side*12,y,1,1,'m');
    }
    for(let i=0;i<3;i++){
      const a=TAU*(i/3+p.t/48);
      put(x+round(12*cos(a))-1,y+round(2*sin(a))-1,['.a.','awa','.a.']);
    }
  }
  if(capped)put(12+head,top-7,cap);
  if(accessories.includes('star-pin')){
    put((capped?10:8)+head,top+(capped?-3:-2+round(p.earL)),pin);
  }

  leg(true,false,true);
  leg(true,true,true);
  if(p.lick>.2)put(16+fx,fy+2,['..ppp.',p.lick>.6?'..pf..':'......']);
  if(p.curl>.05){
    const start=round(28*(1-p.curl));
    for(let j=0;j<quilt.length;j++)put(6+start,-7+j,[quilt[j].slice(0,28-start)]);
  }

  // Batch non-overlapping pixel runs into one native path per color.
  const paths=new Map<string,Path2D>();
  for(let j=0;j<48;j++){
    const row=rows[j];
    for(let i=0;i<48;){
      const key=row[i];
      let end=i+1;
      while(end<48 && row[end]===key)end++;
      if(key!=='.'){
        let path=paths.get(key);
        if(!path){
          path=new Path2D();
          paths.set(key,path);
        }
        path.rect(i-pivot,j-45,end-i,1);
      }
      i=end;
    }
  }
  return {paths,top,pose:p};
}

type Dot=(x:number,y:number,w:number,h:number,color:string)=>void;

function shadow(dot:Dot,lift:number,light:boolean){
  const r=round(15-lift*.38);
  dot(-r,0,r*2,1,light?'#938ca187':'#100e297a');
  dot(-r+4,1,2*r-8,1,light?'#938ca158':'#100e294f');
}

function glint(dot:Dot,x:number,y:number,size:number){
  dot(x-size,y,size*2+1,1,'#ffe1a0');
  dot(x,y-size,1,size*2+1,'#ffe1a0');
  if(size>1){
    dot(x-1,y-1,3,3,'#ffe1a0');
    dot(x,y,1,1,'#fffef1');
  }
}

const sleepMark=['aaaaa','...a.','..a..','.a...','aaaaa'];
const heart=['.pp.pp.','pwppppp','ppppppp','.pfffp.','..pfp..','...f...'];

function effects(dot:Dot,p:Pose,lift:number,light:boolean,halo:boolean){
  if(p.dust){
    const n=p.dust;
    for(const side of [-1,1]){
      if(p.action==='run' && side<0)continue;
      dot(side*(13+n*2),-n,2,1,light?'#8b8287':'#ecd7b3');
      if(n<4)dot(side*(14+n*2),-1,4-n,1,light?'#9e9aa0':'#f3dfb4');
    }
  }
  if(p.action==='nap' && p.nap>.85){
    const z=(p.t%28)/28;
    sleepMark.forEach((row,j)=>{
      for(let i=0;i<row.length;i++){
        if(row[i]==='a')dot(15+4*z+i,-31-z*9+j,1,1,light?'#4d6482':'#ecfff3');
      }
    });
  }
  if(p.heart>.2){
    heart.forEach((row,j)=>{
      for(let i=0;i<row.length;i++){
        if(row[i]!=='.')dot((halo?-25:-3)+i,-46-lift+j,1,1,pal[row[i]]);
      }
    });
  }
  if(p.spark>.15){
    for(const side of [-1,1])glint(dot,side*(21+p.spark*4),-31+p.spark*5-lift,round(p.spark*2));
  }
}

const badges:Record<string,string[]>={
  rust:['##.','#.#','##.','#.#','#.#'],
  typescript:['###.###','.#..#..','.#..###','.#....#','.#..###'],
  javascript:['..#.###','..#.#..','..#.###','#.#...#','###.###'],
  python:['##..#.#','#.#.#.#','##...#.','#....#.','#....#.'],
  go:['.##..#.','#...#.#','#.#.#.#','#.#.#.#','.##..#.'],
  sql:['###..#..#..','#...#.#.#..','###.#.#.#..','..#.##..#..','###..##.###'],
  code:['..#.#..','.#...#.','#.....#','.#...#.','..#.#..']
};

function badge(dot:Dot,hint:string,side:number,top:number){
  const name=hint.trim().toLowerCase();
  const glyph=Object.hasOwn(badges,name)?badges[name]:badges.code;
  const width=glyph[0].length;
  const x=side<0?-22-width:22;
  dot(x-1,top-1,width+2,7,pal.s);
  dot(x,top-2,width,1,pal.t);
  dot(x,top+6,width,1,pal.t);
  glyph.forEach((row,j)=>{
    for(let i=0;i<width;i++)if(row[i]==='#')dot(x+i,top+j,1,1,pal.a);
  });
}

export function createPixelCatRenderer(){
  let cached:ReturnType<typeof sprite>|undefined;
  let previousKey='';

  return function drawPixelCat(cx:CanvasRenderingContext2D,opts:PixelCatOptions){
    const alpha=clamp(opts.alpha??1);
    if(!alpha)return;
    const {action,accessories=[],gaze}=opts;
    const t=max(0,floor(opts.frameIndex))%PIXEL_CAT_FRAMES[action];
    // Source art faces left. Mirror around the paw anchor, never around the tail.
    const mirror=opts.facing<0?1:-1;
    const x=gaze?clamp(gaze.x,-1,1)*mirror:0;
    const eye=round(x),face=round(x*1.7),up=gaze?round(clamp(gaze.y,-1,1)):0;
    const pat=clamp(floor(opts.patFrame??0),0,16);
    const key=[action,t,gaze?eye:'',face,up,pat,...accessories].join('|');
    if(!cached || previousKey!==key){
      const p=pose(action,t);
      if(gaze){
        p.eyes=eye;
        p.face=face;
        p.up=up;
      }
      if(pat>0){
        p.heart=p.happy=p.open=1;
        p.earL=2*pulse(pat,1,5,10);
        p.earR=2*pulse(pat,6,9,14);
        p.squash+=round(2*sin(PI*pat/16));
        p.blink=0;
      }
      cached=sprite(p,accessories);
      previousKey=key;
    }

    const {paths,top,pose:p}=cached;
    const hasDpr=typeof opts.dpr==='number' && Number.isFinite(opts.dpr) && opts.dpr>0;
    const rawScale=typeof opts.scale==='number' && Number.isFinite(opts.scale) && opts.scale>0
      ? opts.scale
      : 1;
    // Align scale and anchor to physical pixels when dpr is known so rows have no seams.
    const scale=hasDpr?max(1,round(rawScale*opts.dpr!))/opts.dpr!:rawScale;
    const anchorX=hasDpr?round(opts.anchorX*opts.dpr!)/opts.dpr!:round(opts.anchorX);
    const anchorY=hasDpr?round(opts.anchorY*opts.dpr!)/opts.dpr!:round(opts.anchorY);
    const lift=opts.useLift===false?0:p.lift;
    const light=!opts.dark;
    const dot:Dot=(x,y,w,h,color)=>{
      cx.fillStyle=color;
      cx.fillRect(round(x),round(y),w,h);
    };
    cx.save();
    cx.globalAlpha=alpha;
    cx.translate(anchorX,anchorY);
    cx.scale(scale,scale);
    const showShadow=action!=='dragged' && !(action==='jump' && opts.useLift===false && p.lift>0);
    if(opts.shadow??showShadow)shadow(dot,round(lift),light);
    if(opts.languageHint && action!=='nap' && action!=='dragged' && action!=='peek'){
      const offset=action==='celebrate'?13:7;
      if(action==='turn')cx.globalAlpha=alpha*abs(p.tail);
      badge(dot,opts.languageHint,p.tail<0?mirror:-mirror,top+offset-round(lift));
      cx.globalAlpha=alpha;
    }
    cx.scale(mirror,1);
    cx.save();
    cx.translate(0,-round(lift));
    for(const [key,path] of paths){
      cx.fillStyle=pal[key];
      cx.fill(path);
    }
    cx.restore();
    effects(dot,p,lift,light,accessories.includes('constellation-halo'));
    cx.restore();
  };
}
