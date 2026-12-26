import {colorScheme,computed,linkedSignal,reduceMotion,Text,View} from 'nsh';
import {
  Area,Bar,Grid,Line,Pie,Plot,PlotAxis,Sankey,Treemap,
  type ColorScale,type Curve,type PlotMotion,type Scale
} from 'nsh/base/plot';
import {prepareChartSpec,type NormalizedChartSpec} from '../../../shared/canvas';
import {
  Action,AppScroll,Glyph,
  captionClass,codeFont,color,elevatedShadow,focusRingClass,motion,space,spring,tabular,typeClass,withAlpha
} from '../../../shared/ui';

export type ChartCanvasViewProps={
  content:string;
  compact?:boolean;
  bottomInset?:number;
  onSwitchToSource?:()=>void;
  onReportError?:(message:string)=>void;
};

const chartPlotMotion:PlotMotion={
  pointer:spring.snappy,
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

function pivotBarData(spec:NormalizedChartSpec):{rows:Record<string,unknown>[];seriesKeys:string[]}{
  const xField=spec.xField??'x';
  const yField=spec.yField??'y';
  const seriesField=spec.seriesField;
  if(!seriesField || spec.seriesNames.length<=1){
    return {rows:spec.data,seriesKeys:[yField]};
  }
  const byCat=new Map<string,Record<string,unknown>>();
  const ordered:Record<string,unknown>[]=[];
  const keys=spec.seriesNames.map((_,idx)=>`__s${idx}`);
  const seriesToKey=new Map(spec.seriesNames.map((name,idx)=>[name,keys[idx]]));
  for(const row of spec.data){
    const cat=String(row[xField]??'');
    let target=byCat.get(cat);
    if(!target){
      target={[xField]:cat};
      byCat.set(cat,target);
      ordered.push(target);
    }
    const sKey=seriesToKey.get(String(row[seriesField]??''));
    if(sKey && typeof row[yField]==='number')target[sKey]=row[yField];
  }
  return {rows:ordered,seriesKeys:keys};
}

function groupRowsBySeries(spec:NormalizedChartSpec):Array<{name:string;rows:Record<string,unknown>[]}>{
  const seriesField=spec.seriesField;
  if(!seriesField || spec.seriesNames.length<=1){
    return [{name:spec.yField??'数值',rows:spec.data}];
  }
  const groups=new Map<string,Record<string,unknown>[]>();
  for(const name of spec.seriesNames)groups.set(name,[]);
  for(const row of spec.data){
    const key=String(row[seriesField]??'');
    const bucket=groups.get(key);
    if(bucket)bucket.push(row);
  }
  return [...groups.entries()].filter(([,rows])=>rows.length>0).map(([name,rows])=>({name,rows}));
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

  const barPivot=computed(()=>spec().chartType==='bar'?pivotBarData(spec()):{rows:spec().data,seriesKeys:[]});
  const lineGroups=computed(()=>spec().chartType==='line' || spec().chartType==='area'?groupRowsBySeries(spec()):[]);

  const plotData=computed(()=>{
    const s=spec();
    if(s.chartType==='bar')return barPivot().rows;
    if((s.chartType==='line' || s.chartType==='area') && lineGroups().length>1){
      return lineGroups()[0]?.rows??s.data;
    }
    return s.data;
  });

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

  const stacked=()=>Boolean(spec().options.stacked);
  const curve=()=>resolveCurve(spec().options);
  const showCartesian=()=>spec().chartType==='bar' || spec().chartType==='line' || spec().chartType==='area';

  function formatRowTooltip(row:Record<string,unknown>):{title:string;lines:string[]}{
    const s=spec();
    if(s.chartType==='bar'){
      const xField=s.xField??'x';
      const title=String(row[xField]??'');
      if(s.seriesField && s.seriesNames.length>1){
        const lines=s.seriesNames.map((name,idx)=>{
          const v=row[`__s${idx}`];
          return `${name}：${typeof v==='number'?formatNum(v):'-'}`;
        });
        return {title,lines};
      }
      const yField=s.yField??'y';
      const val=row[yField];
      return {title,lines:[`${yField}：${typeof val==='number'?formatNum(val):String(val??'-')}`]};
    }
    if(s.chartType==='line' || s.chartType==='area'){
      const xField=s.xField??'x';
      const yField=s.yField??'y';
      const val=row[yField];
      const prefix=s.seriesField && row[s.seriesField]?`${String(row[s.seriesField])} · `:'';
      return {
        title:prefix+String(row[xField]??''),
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

  return <View class="gap-3">
    <View class="rounded-lg bg-card border border-border/70"
      style={{
        paddingTop:space.md,
        paddingRight:space.md,
        paddingBottom:showCartesian()?space.xxl:space.md,
        paddingLeft:showCartesian()?52:space.md
      }}>
      <Plot
        testID={`canvas-chart-plot-${spec().chartType}`}
        data={plotData()}
        x={spec().xScaleType==='linear'?(spec().xField??null):null}
        y={showCartesian() && !(spec().chartType==='bar' && spec().seriesNames.length>1)?(spec().yField??null):null}
        xScale={xScale()}
        yScale={yScale()}
        colorScale={ordinalScale()}
        interactive
        motion={plotMotion()}
        appearGeneration={`${spec().chartType}:${spec().renderedPointCount}`}
        accessibilityLabel={spec().title || `${spec().chartType} 图表`}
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
              return <View class="rounded-lg bg-popover border border-border px-3 py-2 gap-1"
                style={{boxShadow:elevatedShadow(),maxWidth:240}}>
                <Text class={`${typeClass.caption} font-semibold text-foreground`} style={{numberOfLines:1}}>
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
            labelClass="text-[11px] text-muted-foreground pr-2"
            lineClass="w-px bg-border/80"/>
          <PlotAxis placement="bottom"
            ticks={Math.min(6,Math.max(2,spec().xCategories.length || 5))}
            format={v=>{
              const s=spec();
              if(s.xScaleType==='linear')return formatNum(v);
              const idx=Math.round(v);
              return s.xCategories[idx]??String(idx);
            }}
            labelClass="text-[11px] text-muted-foreground pt-2"
            lineClass="h-px bg-border/80"/>
        </If>

        <If when={spec().chartType==='bar'}>
          <Each of={barPivot().seriesKeys} key="index">
            {(seriesKey,idx)=><Bar
              value={seriesKey()}
              stack={stacked() && barPivot().seriesKeys.length>1?'all':undefined}
              cornerRadii={{topLeft:4,topRight:4}}
              inactiveOpacity={0.35}
              style={{fill:palette()[idx()%palette().length]}}/>}
          </Each>
        </If>

        <If when={spec().chartType==='line'}>
          <Each of={lineGroups()} key="index">
            {(group,idx)=><Line
              data={lineGroups().length>1?group().rows:undefined}
              x={spec().xScaleType==='linear'?(spec().xField??undefined):undefined}
              y={spec().yField??'y'}
              curve={curve()}
              dot={group().rows.length<=24}
              dotClass="w-1.5 h-1.5 rounded-full bg-card border-2 border-primary"
              style={{stroke:palette()[idx()%palette().length],strokeWidth:2}}/>}
          </Each>
        </If>

        <If when={spec().chartType==='area'}>
          <Each of={lineGroups()} key="index">
            {(group,idx)=><Area
              data={lineGroups().length>1?group().rows:undefined}
              x={spec().xScaleType==='linear'?(spec().xField??undefined):undefined}
              y1={spec().yField??'y'}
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
            nodeLabelClass="text-[11px] text-muted-foreground px-1"
            valueLabelClass="text-[11px] font-medium text-foreground"/>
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
            labelClass="p-1 text-[11px] text-foreground data-dark:text-white"
            valueLabelClass="text-[10px] text-muted-foreground data-dark:text-white/80"
            groupLabelClass="px-1 text-[11px] font-medium text-muted-foreground"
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
        <View testID="canvas-chart-error" class="rounded-lg border border-destructive/30 bg-destructive/8 p-4 gap-2">
          <View class="flex-row items-center gap-2">
            <Glyph name="retro" size={16} tone="danger"/>
            <Text class={`${typeClass.heading} text-destructive`}>图表规范校验失败</Text>
          </View>
          <Text class={`${typeClass.caption} text-foreground`}>
            {prepared().error || '图表 JSON 格式不受支持'}
          </Text>
          <View class="flex-row flex-wrap items-center gap-2 pt-1">
            <If when={!!p.onReportError}>
              <Action size="sm" variant="tonal" leadingIcon="quote" label="带错返修"
                onPress={()=>p.onReportError!(prepared().error || '图表规范校验失败')}/>
            </If>
            <If when={!!p.onSwitchToSource}>
              <Action size="sm" variant="secondary" leadingIcon="fileCode" label="查看 JSON 源码"
                onPress={p.onSwitchToSource!}/>
            </If>
          </View>
        </View>

        <View class="rounded-lg border border-border bg-secondary/50 p-3">
          <Text class="text-foreground" style={{...codeFont,fontSize:12,lineHeight:18}}>
            {p.content.length>2000?p.content.slice(0,2000)+'\n...':p.content}
          </Text>
        </View>
      </AppScroll>
    }>
      {spec=><AppScroll class="flex-1" style={{minWidth:0,minHeight:0}}
        contentStyle={{padding:p.compact?space.md:space.lg,gap:space.md,paddingBottom:space.lg+(p.bottomInset??0)}}>
        <If when={!!spec().title || !!spec().subtitle || spec().downsampled}>
          <View class="gap-1">
            <View class="flex-row items-center justify-between gap-2">
              <If when={!!spec().title}>
                <Text class={`${typeClass.title} text-foreground`} style={{flexShrink:1}}>{spec().title}</Text>
              </If>
              <Text class={captionClass} style={tabular}>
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
          <View class="rounded-md bg-warning/10 border border-warning/25 px-3 py-1">
            <Text class={`${typeClass.micro} text-warning`}>{spec().warnings.join('；')}</Text>
          </View>
        </If>

        <RenderedPlot spec={spec()} compact={!!p.compact}/>
      </AppScroll>}
    </If>
  </View>;
}
