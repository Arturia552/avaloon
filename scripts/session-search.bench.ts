import {expect,open,test,type App} from 'nsh/test';

const input='label:搜索会话、仓库或命令';
const marks='甲乙丙丁戊己';

async function readRows(app:App,query:string,category:string){
  await app.host.send('inspect');
  await app.waitUntil(()=>{
    const data=JSON.parse(app.storage().rows??'{}');
    return data.query===query && data.category===category;
  });
  return JSON.parse(app.storage().rows).rows as string[][];
}

test('compare complete palette results and key-to-visible P95 on the shared SQLite fixture',async()=>{
  const reference=new Map<string,string[][]>();
  for(const mode of ['original','grouped','rust']){
    const options={platform:'windows' as const,width:1000,height:800,reducedMotion:true,host:{params:{}}};
    const app=mode==='original'?await open('./original.tsx',options)
      :mode==='grouped'?await open('./grouped.tsx',options):await open('./rust.tsx',options);
    async function compare(query:string,category:string,count:number){
      const rows=await readRows(app,query,category);
      expect(rows.length).toBe(count);
      const key=category+' '+query;
      if(mode==='original')reference.set(key,rows);
      else expect(rows).toEqual(reference.get(key));
    }
    await app.waitFor('会话 240');
    await compare('','all',8);
    await app.press('id:palette-cat-sessions');
    await app.waitFor('会话 240');
    await compare('','sessions',40);

    for(const [query,title,count] of [
      ['会话 早期回执 甲','会话 234',40],['早期回执 最后更新','会话 240',40],
      ['讨论中 MAIN','会话 240',40],['094','会话 094',1],['无此结果','没有匹配结果',0]
    ] as const){
      await app.clear(input);
      await app.type(input,query);
      await app.waitFor(title);
      await compare(query,'sessions',count);
    }

    const samples:number[]=[];
    for(let pass=0;pass<6;pass++){
      for(let i=0;i<marks.length;i++){
        await app.clear(input);
        await app.waitFor('会话 240');
        const start=performance.now();
        await app.type(input,marks[i]);
        await app.waitUntil(()=>app.shows('会话 '+(234+i)) && !app.shows('会话 240'));
        const elapsed=performance.now()-start;
        if(pass)samples.push(elapsed);
        else await compare(marks[i],'sessions',40);
      }
    }
    expect(app.storage().nativeFailure??'').toBe('');
    if(mode==='rust'){
      await app.host.send('inspect');
      await app.waitUntil(()=>JSON.parse(app.storage().rows??'{}').nativeReads>=samples.length);
    }
    samples.sort((a,b)=>a-b);
    const p95=samples[Math.ceil(samples.length*0.95)-1];
    console.log(mode+' key-to-visible P95 '+p95.toFixed(2)+' ms ('+samples.length+' samples)');
    app.dispose();
  }
},240000);
