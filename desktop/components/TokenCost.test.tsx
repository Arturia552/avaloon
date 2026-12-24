import {expect,test} from 'nsh/test';
import {estimateTokenCost,formatTokenCost,type TokenCostModel} from './TokenCost';

const usage:TokenCostModel={
  provider:'codex',model:'m',input:1_000_000,cached:250_000,output:125_000,recorded:true,records:1
};
const key=JSON.stringify(['codex','m']);
const price={input:2,cached:0.5,output:8};
const prices={[key]:price};

test('ordinary input excludes cached tokens and same-name models use provider-specific prices',()=>{
  const other={...usage,provider:'antigravity',cached:usage.input,output:0};
  const result=estimateTokenCost([usage,other],{
    ...prices,[JSON.stringify(['antigravity','m'])]:{...price,cached:0.25}
  });
  expect(result.rows.map(row=>row.cost)).toEqual([2.625,0.25]);
  expect(result.total).toBe(2.875);
});

test('normalized high-cache antigravity usage bills uncached input and cached reads separately',()=>{
  const agyKey=JSON.stringify(['antigravity','gemini-3-pro']);
  const agyUsage:TokenCostModel={
    provider:'antigravity',model:'gemini-3-pro',
    input:862_051,cached:775_969,output:8_633,recorded:true,records:1
  };
  const uncachedOnly=estimateTokenCost([agyUsage],{[agyKey]:{input:1,cached:0,output:0}});
  expect(uncachedOnly.rows[0].issue).toBe('');
  expect(uncachedOnly.total).toBe(86_082/1_000_000);

  const cachedOnly=estimateTokenCost([agyUsage],{[agyKey]:{input:0,cached:1,output:0}});
  expect(cachedOnly.total).toBe(775_969/1_000_000);

  const combined=estimateTokenCost([agyUsage],{[agyKey]:{input:2,cached:0.5,output:8}});
  const expected=(86_082*2+775_969*0.5+8_633*8)/1_000_000;
  expect(combined.rows[0].issue).toBe('');
  expect(combined.rows[0].cost).toBe(expected);
  expect(combined.total).toBe(expected);
});

test('explicit zero counts and free prices are distinct from missing usage and prices',()=>{
  const zero={...usage,input:0,cached:0,output:0};
  expect(estimateTokenCost([zero],prices).total).toBe(0);
  expect(estimateTokenCost([usage],{[key]:{input:0,cached:0,output:0}}).total).toBe(0);
  expect(estimateTokenCost([zero],{}).total).toBe(null);
  expect(estimateTokenCost([],prices).total).toBe(null);
});

test('unknown, zero and sub-microdollar estimates have distinct labels',()=>{
  const tiny=estimateTokenCost([{...usage,input:1,cached:1,output:0}],prices);
  expect(formatTokenCost(tiny.total)).toBe('< $0.000001');
  expect(formatTokenCost(0)).toBe('$0.00');
  expect(formatTokenCost(null)).toBe('无法完整估算');
  expect(formatTokenCost(null,'未配置单价')).toBe('未配置单价');
});

test('an unpriced model leaves known estimates visible without reporting a partial session total',()=>{
  const result=estimateTokenCost([usage,{...usage,model:'other'}],prices);
  expect(result.rows.map(row=>row.cost)).toEqual([2.625,null]);
  expect(result.rows[1].issue).toBe('未配置单价');
  expect(result.total).toBe(null);
  expect(estimateTokenCost([{...usage,model:null}],prices).total).toBe(null);
  expect(estimateTokenCost([{...usage,provider:null}],prices).total).toBe(null);
});

test('missing or invalid counts invalidate the estimate even if all rates are known',()=>{
  for(const patch of [
    {input:null},{cached:null},{output:null},{recorded:false},{records:0},
    {cached:1_000_001},{cached:-1},{input:1.5},{output:Number.MAX_SAFE_INTEGER+1}
  ]){
    const result=estimateTokenCost([{...usage,...patch}],prices);
    expect(result.rows[0].issue).toBe('用量不完整');
    expect(result.total).toBe(null);
  }
});

test('invalid stored prices and overflowing calculations never produce a numeric total',()=>{
  const partial=JSON.parse('{"input":2,"output":8}');
  expect(estimateTokenCost([usage],{[key]:partial}).total).toBe(null);
  for(const input of [-1,NaN,Infinity,Number.MAX_VALUE]){
    expect(estimateTokenCost([usage],{[key]:{...price,input}}).total).toBe(null);
  }
});
