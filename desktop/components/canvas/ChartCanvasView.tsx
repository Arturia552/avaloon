import {colorScheme,computed,linkedSignal,platform,reduceMotion,Text,View} from 'nsh';
import {
  Area,Bar,Grid,Line,Pie,Plot,PlotAxis,Sankey,Treemap,
  type ColorScale,type Curve,type PlotMotion,type Scale
} from 'nsh/base/plot';
import {prepareChartSpec,type NormalizedChartSpec} from '../../../shared/canvas';
import {
  Action,AppScroll,Glyph,
  captionClass,codeFont,color,focusRingClass,layoutSpace,mobileMinimalCardSurface,motion,popupSurface,space,spring,tabular,textScale,typeClass,withAlpha
} from '../../../shared/ui';

export type ChartCanvasViewProps={
  content:string;
  compact?:boolean;
  bottomInset?:number;
  onSwitchToSource?:()=>void;
  onReportError?:(message:string)=>void;
};

const chartPlotMotion:PlotMotion={
  pointer:spring.gentle,
  enter:{duration:motion.instant,easing:'easeOut'},
  exit:{duration:motion.instant,easing:'easeIn'},
  appear:{duration:motion.base,easing:'easeOut'},
  update:{duration:motion.base,easing:'easeOut'}
};

function chartPalette():string[]{
  void colorScheme();
  return [
    color.accent,
    color.success,
    color.waiting,
    color.link,
    color.error,
    color.leadInk
  ];
}

function formatNum(value:number):string{
  if(!Number.isFinite(value))return '-';
  if(Math.abs(value)>=1_000_000)return (value/1_000_000).toFixed(2)+'M';
  if(Math.abs(value)>=10_000)return (value/1_000).toFixed(1)+'k';
  if(Math.abs(value-Math.round(value))<1e-6)return String(Math.round(value));
  return value.toFixed(2).replace(/\.?0+$/,'');
}

function resolveCurve(options:Record<string,unknown>):Curve{
  const raw=options.curve;
  if(raw==='linear' || raw==='stepAfter' || raw==='natural')return raw;
  return 'natural';
}

function resolveInnerRadius(options:Record<string,unknown>):number|`${number}%`{
  const raw=options.innerRadius;
  if(typeof raw==='number' && Number.isFinite(raw) && raw>=0 && raw<1)return `${Math.round(raw*100)}%`;
  if(typeof raw==='string' && /^\d+%$/.test(raw.trim()))return raw.trim() as `${number}%`;
  return '45%';
}

export function pivotCartesianSeriesData(spec:NormalizedChartSpec):{rows:Record<string,unknown>[];seriesKeys:string[]}{
  const xField=spec.xField??'x';
  const yField=spec.yField??'y';
  const seriesField=spec.seriesField;
  if(!seriesField || spec.seriesNames.length<=1){
    return {rows:spec.data,seriesKeys:[yField]};
  }
  const keys=spec.seriesNames.map((_,idx)=>`__s${idx}`);
  const seriesToKey=new Map(spec.seriesNames.map((name,idx)=>[name,keys[idx]]));
  const linear=spec.xScaleType==='linear';
  const byX=new Map<number|string,Record<string,unknown>>();
  if(!linear){
    for(const cat of spec.xCategories){
      if(!byX.has(cat))byX.set(cat,{[xField]:cat});
    }
  }
  for(const row of spec.data){
    const rawX=row[xField];
    let xKey:number|string;
    if(linear){
      const xNum=typeof rawX==='number'?rawX:Number(rawX);
      if(!Number.isFinite(xNum))continue;
      xKey=Object.is(xNum,-0)?0:xNum;
    }else{
      const cat=String(rawX??'').trim();
      if(!cat)continue;
      xKey=cat;
    }
    let target=byX.get(xKey);
    if(!target){
      target={[xField]:xKey};
      byX.set(xKey,target);
    }
    const sKey=seriesToKey.get(String(row[seriesField]??'').trim());
    const yVal=row[yField];
    if(sKey && typeof yVal==='number' && Number.isFinite(yVal))target[sKey]=yVal;
  }
  const rows=linear
    ? [...byX.entries()].sort((a,b)=>(a[0] as number)-(b[0] as number)).map(([,row])=>row)
    : [...byX.values()];
  return {rows,seriesKeys:keys};
}

function ChartLegend(p:{names:string[];colors:string[]}){
  return <If when={p.names.length>0}>
    <View class="flex-row flex-wrap items-center gap-3 pt-1">
      <Each of={p.names} key="index">
        {(name,index)=><View class="flex-row items-center gap-1">
          <View style={{width:8,height:8,borderRadius:4,backgroundColor:p.colors[index()%p.colors.length]}}/>
          <Text class={captionClass}>{name()}</Text>
        </View>}
      </Each>
    </View>
  </If>;
}

function RenderedPlot(p:{spec:NormalizedChartSpec;compact:boolean}){
  const spec=()=>p.spec;
  const palette=computed(chartPalette);
  const hovered=linkedSignal<number|null>(()=>{
    void p.spec;
    return null;
  });
  const plotMotion=()=>reduceMotion()?undefined:chartPlotMotion;
  const plotHeight=()=>p.compact?220:280;
  const ordinalScale=computed<ColorScale>(()=>({
    type:'ordinal',
    domain:spec().seriesNames.length?spec().seriesNames:undefined,
    range:palette()
  }));

  const stacked=()=>Boolean(spec().options.stacked);
  const curve=()=>resolveCurve(spec().options);
  const showCartesian=()=>spec().chartType==='bar' || spec().chartType==='line' || spec().chartType==='area';
  const isMultiSeriesCartesian=computed(()=>showCartesian() && !!spec().seriesField && spec().seriesNames.length>1);
  const cartesianPivot=computed(()=>showCartesian()
    ? pivotCartesianSeriesData(spec())
    : {rows:spec().data,seriesKeys:[]});

  const plotData=computed(()=>showCartesian()?cartesianPivot().rows:spec().data);

  const hoveredRow=computed(()=>{
    const idx=hovered();
    const rows=plotData();
    return idx!==null && idx>=0 && idx<rows.length?rows[idx]:null;
  });

  const xScale=computed<Scale|undefined>(()=>{
    const s=spec();
    if(s.xScaleType==='linear')return {type:'linear',domain:s.xDomain};
    if(s.xScaleType==='band')return {type:'band',paddingInner:0.28,paddingOuter:0.14};
    if(s.xScaleType==='point')return {type:'point'};
    return undefined;
  });

  const yScale=computed<Scale|undefined>(()=>{
    const s=spec();
    if(s.yDomain)return {type:'linear',domain:s.yDomain};
    return undefined;
  });

  function formatRowTooltip(row:Record<string,unknown>):{title:string;lines:string[]}{
    const s=spec();
    if(s.chartType==='bar' || s.chartType==='line' || s.chartType==='area'){
      const xField=s.xField??'x';
      const xText=String(row[xField]??'');
      if(s.seriesField && s.seriesNames.length>1){
        const lines=s.seriesNames.map((name,idx)=>{
          const v=row[`__s${idx}`];
          return `${name}：${typeof v==='number' && Number.isFinite(v)?formatNum(v):'-'}`;
        });
        return {title:xText,lines};
      }
      const yField=s.yField??'y';
      const val=row[yField];
      const seriesLabel=s.seriesField?String(row[s.seriesField]??'').trim():'';
      const prefix=(s.chartType==='line' || s.chartType==='area') && seriesLabel?`${seriesLabel} · `:'';
      return {
        title:prefix+xText,
        lines:[`${yField}：${typeof val==='number'?formatNum(val):String(val??'-')}`]
      };
    }
    if(s.chartType==='pie'){
      const lf=s.labelField??'label';
      const vf=s.valueField??'value';
      const val=row[vf];
      return {title:String(row[lf]??''),lines:[typeof val==='number'?formatNum(val):String(val??'-')]};
    }
    if(s.chartType==='sankey'){
      const lf=s.labelField??'name';
      return {title:String(row[lf]??'节点'),lines:[]};
    }
    const lf=s.labelField??s.idField??'id';
    const vf=s.valueField??'value';
    const val=row[vf];
    return {
      title:String(row[lf]??''),
      lines:typeof val==='number'?[formatNum(val)]:[]
    };
  }

  const hoveredAccessibilityValue=computed(()=>{
    const row=hoveredRow();
    if(!row)return null;
    const info=formatRowTooltip(row);
    const text=[info.title,...info.lines].filter(Boolean).join('，');
    return text?{text}:null;
  });

  return <View class="gap-3">
    <View class={platform.desktop?'rounded-[10px] bg-card border border-border':undefined}
      style={{
        ...(platform.desktop?{}:mobileMinimalCardSurface({radius:14})),
        paddingTop:space.md,
        paddingRight:space.md,
        paddingBottom:showCartesian()?Math.round(space.xxl*textScale()):space.md,
        paddingLeft:showCartesian()?Math.round(52*textScale()):space.md
      }}>
      <Plot
        testID={`canvas-chart-plot-${spec().chartType}`}
        data={plotData()}
        x={spec().xScaleType==='linear'?(spec().xField??null):null}
        y={showCartesian() && !isMultiSeriesCartesian()?(spec().yField??null):null}
        xScale={xScale()}
        yScale={yScale()}
        colorScale={ordinalScale()}
        interactive
        motion={plotMotion()}
        appearGeneration={`${spec().chartType}:${spec().renderedPointCount}`}
        accessibilityLabel={spec().title || `${spec().chartType} 图表`}
        accessibilityValue={hoveredAccessibilityValue()}
        crossLineClass={showCartesian()?'w-px bg-primary/45':undefined}
        dotClass="w-2 h-2 rounded-full bg-primary border border-card"
        tooltipPlacement={showCartesian()?'top':'pointer'}
        tooltipOffset={8}
        onHoverChange={e=>hovered.set(e.index)}
        class={`w-full rounded ${focusRingClass}`}
        style={{height:plotHeight()}}
        tooltipContent={
          <If when={hoveredRow()}>
            {row=>{
              const info=computed(()=>formatRowTooltip(row()));
              return <View class="gap-1"
                style={popupSurface({paddingHorizontal:space.md,paddingVertical:space.sm,maxWidth:240})}>
                <Text class={`${typeClass.caption} font-semibold text-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {info().title}
                </Text>
                <Each of={info().lines} key="index">
                  {line=><Text class={captionClass} style={tabular}>{line()}</Text>}
                </Each>
              </View>;
            }}
          </If>
        }>
        <If when={showCartesian()}>
          <Grid ticks={4} class="stroke-border/60" style={{strokeWidth:1}}/>
          <PlotAxis placement="left" ticks={4} format={v=>formatNum(v)}
            labelClass={`${typeClass.micro} text-muted-foreground pr-2`}
            labelStyle={tabular}
            lineClass="w-px bg-border/80"/>
          <PlotAxis placement="bottom"
            ticks={Math.min(6,Math.max(2,spec().xCategories.length || 5))}
            format={v=>{
              const s=spec();
              if(s.xScaleType==='linear')return formatNum(v);
              const idx=Math.round(v);
              return s.xCategories[idx]??String(idx);
            }}
            labelClass={`${typeClass.micro} text-muted-foreground pt-2`}
            labelStyle={tabular}
            lineClass="h-px bg-border/80"/>
        </If>

        <If when={spec().chartType==='bar'}>
          <Each of={cartesianPivot().seriesKeys} key="index">
            {(seriesKey,idx)=><Bar
              value={seriesKey()}
              stack={stacked() && cartesianPivot().seriesKeys.length>1?'all':undefined}
              cornerRadii={{topLeft:4,topRight:4}}
              inactiveOpacity={0.35}
              style={{fill:palette()[idx()%palette().length]}}/>}
          </Each>
        </If>

        <If when={spec().chartType==='line'}>
          <Each of={cartesianPivot().seriesKeys} key="index">
            {(seriesKey,idx)=><Line
              x={spec().xScaleType==='linear'?(spec().xField??undefined):undefined}
              y={seriesKey()}
              curve={curve()}
              dot={cartesianPivot().rows.length<=24}
              dotClass="w-1.5 h-1.5 rounded-full bg-card border-2"
              dotStyle={{borderColor:palette()[idx()%palette().length]}}
              style={{stroke:palette()[idx()%palette().length],strokeWidth:2}}/>}
          </Each>
        </If>

        <If when={spec().chartType==='area'}>
          <Each of={cartesianPivot().seriesKeys} key="index">
            {(seriesKey,idx)=><Area
              x={spec().xScaleType==='linear'?(spec().xField??undefined):undefined}
              y1={seriesKey()}
              curve={curve()}
              style={{
                fill:withAlpha(palette()[idx()%palette().length],0.22),
                stroke:palette()[idx()%palette().length],
                strokeWidth:2
              }}/>}
          </Each>
        </If>

        <If when={spec().chartType==='pie'}>
          <Pie
            value={spec().valueField??'value'}
            color={spec().labelField??'label'}
            innerRadius={resolveInnerRadius(spec().options)}
            outerRadius="86%"
            padAngle={0.025}
            cornerRadius={4}
            hoverLift={6}
            hoverDim={0.35}
            sliceClass="stroke-card stroke-2"/>
        </If>

        <If when={spec().chartType==='sankey'}>
          <Sankey
            links={spec().links}
            nodeWidth={18}
            nodePadding={10}
            nodeCornerRadius={4}
            hoverDim={0.45}
            nodeLabel={spec().labelField??'name'}
            valueLabel={(_d,v)=>formatNum(v)}
            nodeClass={(_d,idx)=>idx%2===0?'fill-primary':'fill-success'}
            linkClass="fill-foreground/15"
            nodeLabelClass={`${typeClass.micro} text-muted-foreground px-1`}
            valueLabelClass={`${typeClass.micro} font-medium text-foreground`}
            valueLabelStyle={tabular}/>
        </If>

        <If when={spec().chartType==='treemap'}>
          <Treemap
            id={spec().idField??'id'}
            parent={spec().parentField??'parent'}
            value={spec().valueField??'value'}
            label={spec().labelField??spec().idField??'id'}
            groupLabel={spec().labelField??spec().idField??'id'}
            color={spec().parentField??spec().idField??'id'}
            cornerRadii={4}
            paddingInner={2}
            paddingOuter={2}
            paddingTop={18}
            inactiveOpacity={0.45}
            valueLabel={(_d,v)=>formatNum(v)}
            labelClass={`p-1 ${typeClass.micro} text-foreground data-dark:text-action-foreground`}
            valueLabelClass={`${typeClass.micro} text-muted-foreground data-dark:text-action-foreground/80`}
            valueLabelStyle={tabular}
            groupLabelClass={`px-1 ${typeClass.micro} font-medium text-muted-foreground`}
            groupClass="fill-secondary/65 stroke-border"/>
        </If>
      </Plot>
    </View>

    <ChartLegend names={spec().seriesNames} colors={palette()}/>
  </View>;
}

export function ChartCanvasView(p:ChartCanvasViewProps){
  const prepared=computed(()=>prepareChartSpec(p.content));
  const validSpec=computed<NormalizedChartSpec|null>(()=>{
    const res=prepared();
    return res.ok && res.spec?res.spec:null;
  });

  return <View testID="canvas-chart-view" class="flex-1" style={{minWidth:0,minHeight:0}}>
    <If when={validSpec()} else={
      <AppScroll class="flex-1" style={{minWidth:0,minHeight:0}}
        contentStyle={{padding:space.lg,gap:space.md,paddingBottom:space.lg+(p.bottomInset??0)}}>
        <View testID="canvas-chart-error"
          accessibilityLiveRegion="polite"
          class={platform.desktop?'rounded-[10px] bg-destructive/10 p-4 gap-2':'p-4 gap-2'}
          style={platform.desktop
            ? {borderWidth:1,borderColor:color.tintDangerBorder}
            : mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16})}>
          <View class="flex-row items-center gap-2">
            <Glyph name="retro" size={16} tone="danger" animate={false}/>
            <Text role="header" accessibilityLevel={2} class={`${typeClass.heading} text-destructive`}>无法渲染图表</Text>
          </View>
          <Text class={`${typeClass.caption} text-foreground`}>
            {prepared().error || '图表 JSON 格式不受支持'}
          </Text>
          <View class="flex-row flex-wrap items-center gap-2 pt-1">
            <If when={!!p.onReportError}>
              <Action size={platform.desktop?'sm':'md'} touch={!platform.desktop} variant="tonal" leadingIcon="quote" label="带错返修"
                onPress={()=>p.onReportError!(prepared().error || '图表 JSON 格式不受支持')}/>
            </If>
            <If when={!!p.onSwitchToSource}>
              <Action size={platform.desktop?'sm':'md'} touch={!platform.desktop} variant="secondary" leadingIcon="fileCode" label="查看源码"
                onPress={p.onSwitchToSource!}/>
            </If>
          </View>
        </View>

        <View class={platform.desktop?`rounded-lg border border-border/70 bg-sidebar/55 ${layoutSpace.cardPadDesktop}`:`${layoutSpace.cardPadMobile}`}
          style={platform.desktop?undefined:mobileMinimalCardSurface({level:'inset'})}>
          <Text class={`${typeClass.caption} text-foreground`} style={codeFont}>
            {p.content.length>2000?p.content.slice(0,2000)+'\n...':p.content}
          </Text>
        </View>
      </AppScroll>
    }>
      {spec=><AppScroll class="flex-1" style={{minWidth:0,minHeight:0}}
        contentStyle={{padding:p.compact?space.md:space.lg,gap:space.md,paddingBottom:space.lg+(p.bottomInset??0)}}>
        <If when={!!spec().title || !!spec().subtitle || spec().downsampled}>
          <View class="gap-1">
            <View class="flex-row flex-wrap items-center justify-between gap-2" style={{minWidth:0}}>
              <If when={!!spec().title}>
                <Text role="header" accessibilityLevel={2} class={`${typeClass.title} text-foreground`} style={{minWidth:0,flexShrink:1}}>{spec().title}</Text>
              </If>
              <Text class={`shrink-0 ${captionClass}`} style={tabular}>
                {spec().downsampled
                  ? `${spec().renderedPointCount} / ${spec().originalPointCount} 点（已降采样）`
                  : `${spec().renderedPointCount} 项`}
              </Text>
            </View>
            <If when={!!spec().subtitle}>
              <Text class={captionClass}>{spec().subtitle}</Text>
            </If>
          </View>
        </If>

        <If when={spec().warnings.length>0}>
          <View class="rounded-md bg-warning/10 px-3 py-1" style={{borderWidth:1,borderColor:color.tintWarningBorder}}>
            <Text class={`${typeClass.caption} text-warning`}>{spec().warnings.join('；')}</Text>
          </View>
        </If>

        <RenderedPlot spec={spec()} compact={!!p.compact}/>
      </AppScroll>}
    </If>
  </View>;
}
