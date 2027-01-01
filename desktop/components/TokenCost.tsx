import {cleanup,computed,effect,platform,signal,Storage,Text,View} from 'nsh';
import {Action,AppInput,AppProgress,captionClass,chatType,createDelayedReveal,layoutSpace,mobileMinimalCardSurface,scaledLineHeight,tabular,typeClass,typeScale} from '../../shared/ui';

export type TotalSource='reported'|'legacy_derived'|'mixed';
export type TokenCostModel={
  provider:string|null;
  model:string|null;
  input:number|null;
  cached:number|null;
  uncached?:number|null;
  output:number|null;
  thought?:number|null;
  cachedWrite?:number|null;
  unincludedThought?:number|null;
  knownThought?:number|null;
  knownCachedWrite?:number|null;
  recorded?:boolean;
  records?:number;
  missingRecords?:number;
  snapshotRecords?:number;
  ambiguousCacheRecords?:number;
  legacyRecords?:number;
  unrecoverableRawRecords?:number;
  totalSource?:TotalSource|null;
};

export type TokenPrice={input:number;cached:number;output:number;cachedWrite?:number};
export type TokenPrices=Record<string,TokenPrice>;
const storageKey='token-prices-usd/v1';
const decimal=/^(\d+(\.\d*)?|\.\d+)(e[+-]?\d+)?$/i;
type BasePriceKey='input'|'cached'|'output';
type PriceKey=BasePriceKey|'cachedWrite';
const baseFields:{key:BasePriceKey;label:string}[]=[
  {key:'input',label:'普通输入'},
  {key:'cached',label:'缓存输入'},
  {key:'output',label:'输出'}
];
const allFields:{key:PriceKey;label:string}[]=[...baseFields,{key:'cachedWrite',label:'缓存写入'}];

export function hasThoughtTokens(row?:{thought?:number|null;knownThought?:number|null}|null):boolean{
  return !!row && ((row.thought!=null && row.thought>0) || (row.knownThought!=null && row.knownThought>0));
}

export function hasCachedWriteTokens(row?:{cachedWrite?:number|null;knownCachedWrite?:number|null}|null):boolean{
  return !!row && ((row.cachedWrite!=null && row.cachedWrite>0) || (row.knownCachedWrite!=null && row.knownCachedWrite>0));
}

function validPriceNumber(value:unknown):value is number{
  return typeof value==='number' && Number.isFinite(value) && value>=0;
}

function validBasePrice(price:TokenPrice|undefined):price is TokenPrice{
  return !!price && baseFields.every(({key})=>validPriceNumber(price[key]));
}

function validCount(value:number|null|undefined):value is number{
  return value!=null && Number.isSafeInteger(value) && value>=0;
}

export function estimateTokenCost(byModel:readonly TokenCostModel[],prices:TokenPrices){
  const rows=byModel.map(item=>{
    const {
      provider,model,input,cached,uncached,output,cachedWrite,unincludedThought,
      recorded,records,missingRecords,snapshotRecords,ambiguousCacheRecords
    }=item;
    const key=JSON.stringify([provider,model]);
    const label=(provider || '未知提供方')+' / '+(model || '未知模型');
    const editable=!!provider && !!model;
    const price=editable && validBasePrice(prices[key])?prices[key]:undefined;
    const hasCachedWrite=hasCachedWriteTokens(item);
    const hasCachedWritePrice=!!price && validPriceNumber(price.cachedWrite);
    const issues:string[]=[];
    if(!editable)issues.push('提供方或模型缺失');
    else if(!price)issues.push('未配置单价');
    else if(hasCachedWrite && !hasCachedWritePrice)issues.push('未配置缓存写入单价');

    const hasGap=(missingRecords??0)>0
      || (snapshotRecords??0)>0
      || (ambiguousCacheRecords??0)>0;
    const hasThought=hasThoughtTokens(item);
    const thoughtIncomplete=unincludedThought===undefined?hasThought:!validCount(unincludedThought);
    const extraThought=validCount(unincludedThought)?unincludedThought:0;

    let cost:number|null=null;
    if(
      recorded===false
      || records===0
      || hasGap
      || !validCount(input)
      || !validCount(cached)
      || !validCount(output)
      || !validCount(uncached)
      || uncached!==input-cached
      || ((cachedWrite!=null || hasCachedWrite) && !validCount(cachedWrite))
    ){
      issues.push('用量不完整');
    }else if(thoughtIncomplete){
      issues.push(hasThought?'用量不完整（思考归属不明）':'用量不完整');
    }else if(price && (!hasCachedWrite || hasCachedWritePrice)){
      const writeTokens=hasCachedWrite && validCount(cachedWrite)?cachedWrite:0;
      const writePrice=hasCachedWrite && validPriceNumber(price.cachedWrite)?price.cachedWrite:0;
      const amount=(
        uncached*price.input
        + cached*price.cached
        + writeTokens*writePrice
        + (output+extraThought)*price.output
      )/1_000_000;
      if(Number.isFinite(amount))cost=amount;
      else issues.push('费用超出范围');
    }
    return {key,label,editable,needsCachedWrite:hasCachedWrite,price,cost,issue:issues.join(' / ')};
  });
  let total=0;
  for(const row of rows){
    if(row.cost===null)return {rows,total:null};
    total+=row.cost;
  }
  return {rows,total:rows.length && Number.isFinite(total)?total:null};
}

export function formatTokenCost(cost:number|null,issue='无法完整估算'){
  if(cost===null)return issue;
  if(cost>0 && cost<0.000001)return '< $0.000001';
  return '$'+cost.toFixed(6).replace(/(\.\d{2}\d*?)0+$/,'$1');
}

export function TokenCost(p:{
  byModel:readonly TokenCostModel[]|null|undefined;
  compact?:boolean;
  onPricesChange?:(prices:TokenPrices)=>void;
}){
  const prices=signal<TokenPrices|null>(null);
  const retryState=signal<'failed'|'retrying'|null>(null);
  const saving=signal(false);
  const estimate=computed(()=>estimateTokenCost(p.byModel??[],prices()??{}));
  let closed=false;
  let loadSeq=0;
  cleanup(()=>{closed=true;loadSeq++;});

  async function load(){
    if(closed)return;
    const seq=++loadSeq;
    if(retryState())retryState.set('retrying');
    try{
      const raw=await Storage.getItem(storageKey);
      if(closed || seq!==loadSeq)return;
      const saved=raw==null?{}:JSON.parse(raw);
      if(!saved || typeof saved!=='object' || Array.isArray(saved))throw Error();
      prices.set(saved);
      retryState.set(null);
    }catch{
      if(!closed && seq===loadSeq)retryState.set('failed');
    }
  }
  effect(()=>{queueMicrotask(()=>{if(!closed)void load();});});

  function sessionText(){
    if(!estimate().rows.length)return '缺少模型用量明细';
    if(retryState())return '本机单价读取失败';
    return formatTokenCost(estimate().total);
  }

  const loadingPrices=()=>estimate().rows.length>0 && !retryState() && !prices();
  const showLoading=createDelayedReveal(loadingPrices);
  const touch=!platform.desktop;

  return <View testID="token-cost"
    class={p.compact
      ? `gap-2 ${layoutSpace.cardPadMobile}`
      : `gap-2 ${layoutSpace.cardPadDesktop} rounded-lg bg-sidebar/55 border border-border/70`}
    style={p.compact?mobileMinimalCardSurface({tone:'muted',radius:14}):undefined}>
    <View class="flex-row flex-wrap items-center justify-between gap-2">
      <Text class="text-foreground" style={chatType.role}>预估费用 (USD)</Text>
      <If when={loadingPrices()} else={
        <Text accessibilityLiveRegion={retryState()?'polite':undefined}
          class={`${typeClass.heading} ${retryState()?'text-destructive':'text-foreground'}`}
          style={tabular}>{sessionText()}</Text>
      }>
        <View class="w-16 justify-center" style={{minHeight:scaledLineHeight(typeScale.heading)}}>
          <If when={showLoading()}>
            <AppProgress class="w-full" indeterminate accessibilityLabel="正在读取单价"/>
          </If>
        </View>
      </If>
      <If when={!!retryState()}>
        <Action size={touch?'md':'sm'} centered touch={touch} label="重试"
          busy={retryState()==='retrying'} busyLabel="重试中" onPress={()=>void load()}/>
      </If>
    </View>
    <If when={prices()}>
      <Each of={estimate().rows} key={row=>row.key}>{row=>{
        const editing=signal(false);
        const draft=signal<Record<PriceKey,string>>({input:'',cached:'',output:'',cachedWrite:''});
        const error=signal('');
        const activeFields=():{key:PriceKey;label:string}[]=>row().needsCachedWrite?allFields:baseFields;
        function edit(){
          const price=row().price;
          draft.set({
            input:String(price?.input??''),
            cached:String(price?.cached??''),
            output:String(price?.output??''),
            cachedWrite:price && validPriceNumber(price.cachedWrite)?String(price.cachedWrite):''
          });
          error.set('');
          editing.set(true);
        }
        async function save(){
          if(closed || saving())return;
          const values=draft();
          const currentFields=activeFields();
          const next:TokenPrices={...prices()};
          if(currentFields.every(({key})=>!values[key].trim())){
            delete next[row().key];
          }else{
            const price:TokenPrice={
              input:Number(values.input),
              cached:Number(values.cached),
              output:Number(values.output)
            };
            const existingPrice=row().price;
            if(row().needsCachedWrite){
              price.cachedWrite=Number(values.cachedWrite);
            }else if(existingPrice && validPriceNumber(existingPrice.cachedWrite)){
              price.cachedWrite=existingPrice.cachedWrite;
            }
            if(
              currentFields.some(({key})=>!decimal.test(values[key].trim()))
              || !validBasePrice(price)
              || (price.cachedWrite!==undefined && !validPriceNumber(price.cachedWrite))
            ){
              error.set('各项单价均须非负，免费填 0');
              return;
            }
            next[row().key]=price;
          }
          error.set('');
          saving.set(true);
          try{
            await Storage.setItem(storageKey,JSON.stringify(next));
            if(closed)return;
            prices.set(next);
            p.onPricesChange?.(next);
            editing.set(false);
          }catch{
            if(!closed)error.set('单价保存失败，请重试');
          }finally{
            if(!closed)saving.set(false);
          }
        }
        return <View class="gap-2">
          <View class="flex-row flex-wrap items-center gap-2">
            <Text class={`${typeClass.label} text-foreground`} style={{flexGrow:1,flexShrink:1,flexBasis:120,minWidth:0}}>{row().label}</Text>
            <Text class={captionClass} style={tabular}>{formatTokenCost(row().cost,row().issue)}</Text>
            <If when={row().editable && !editing()}>
              <Action size={touch?'md':'sm'} centered touch={touch} variant="ghost" label={row().price?'修改单价':'设置单价'} onPress={edit}/>
            </If>
          </View>
          <If when={editing()}>
            <Text class={captionClass}>每百万 Token 的美元单价仅存本机。清空全部单价后保存可移除配置。</Text>
            <View class="flex-row flex-wrap gap-2">
              <Each of={activeFields()} key={field=>field.key}>{field=>
                <View class="flex-1 gap-1" style={{minWidth:90}}>
                  <Text class={captionClass}>{field().label}</Text>
                  <AppInput keyboardType="decimal-pad" autoCorrect={false} spellCheck={false} accessibilityLabel={row().label+' '+field().label+'单价'} readonly={saving()}
                    value={draft()[field().key]} onChange={e=>draft.set({...draft(),[field().key]:e.value})}/>
                </View>
              }</Each>
            </View>
            <If when={error()}><Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>{error()}</Text></If>
            <View class="flex-row flex-wrap items-center justify-end gap-2">
              <Action size={touch?'md':'sm'} centered touch={touch} variant="ghost" label="取消" disabled={saving()} onPress={()=>editing.set(false)}/>
              <Action size={touch?'md':'sm'} centered touch={touch} variant="primary" label="保存单价" busy={saving()} busyLabel="保存中" onPress={()=>void save()}/>
            </View>
          </If>
        </View>;
      }}</Each>
    </If>
  </View>;
}
