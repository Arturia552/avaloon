import {expect,test} from 'nsh/test';
import {estimateTokenCost,type TokenCostModel} from './TokenCost';

const usage:TokenCostModel={
  provider:'codex',model:'m',input:1_000_000,cached:250_000,uncached:750_000,output:125_000,unincludedThought:0,recorded:true,records:1
};
const key=JSON.stringify(['codex','m']);
const price={input:2,cached:0.5,output:8};
const prices={[key]:price};

test('ordinary input excludes cached tokens and same-name models use provider-specific prices',()=>{
  const other={...usage,provider:'antigravity',cached:usage.input,uncached:0,output:0};
  const result=estimateTokenCost([usage,other],{
    ...prices,[JSON.stringify(['antigravity','m'])]:{...price,cached:0.25}
  });
  expect(result.rows.map(row=>row.cost)).toEqual([2.625,0.25]);
  expect(result.total).toBe(2.875);
});
