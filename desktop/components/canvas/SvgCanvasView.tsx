import {Canvas,colorScheme,computed,Image,linkedSignal,platform,signal,Text,View} from 'nsh';
import {sanitizeSvg} from '../../../shared/canvas';
import {
  Action,AppScroll,AppTab,AppTabs,Glyph,IconButton,
  captionClass,color,hapticSelection,headingClass,mobileTouchSize,radius,space,tabular,textScale,typeClass
} from '../../../shared/ui';

type SvgBackdrop='light'|'dark'|'checker';

const ZOOM_MIN=50;
const ZOOM_MAX=300;
const ZOOM_STEP=25;

export type SvgCanvasViewProps={
  content:string;
  title?:string;
  bottomInset?:number;
  onSwitchToSource?:()=>void;
  onReportError?:(message:string)=>void;
  onRepairError?:(message:string)=>void;
};

function extractSvgAspect(svg:string):{width:number;height:number}{
  const vb=svg.match(/viewBox\s*=\s*["']\s*[-+]?\d*\.?\d+[\s,]+[-+]?\d*\.?\d+[\s,]+(\d*\.?\d+)[\s,]+(\d*\.?\d+)\s*["']/i);
  if(vb){
    const w=Number(vb[1]),h=Number(vb[2]);
    if(Number.isFinite(w) && Number.isFinite(h) && w>0 && h>0){
      return {width:Math.min(1200,Math.max(160,Math.round(w))),height:Math.min(1000,Math.max(120,Math.round(h)))};
    }
  }
  const wMatch=svg.match(/\bwidth\s*=\s*["']\s*(\d*\.?\d+)/i);
  const hMatch=svg.match(/\bheight\s*=\s*["']\s*(\d*\.?\d+)/i);
  const w=wMatch?Number(wMatch[1]):480;
  const h=hMatch?Number(hMatch[1]):320;
  return {
    width:Number.isFinite(w) && w>0?Math.min(1200,Math.max(160,Math.round(w))):480,
    height:Number.isFinite(h) && h>0?Math.min(1000,Math.max(120,Math.round(h))):320
  };
}

function CheckerBackdrop(p:{width:number;height:number}){
  return <Canvas accessible={false} style={{position:'absolute',top:0,left:0,width:p.width,height:p.height,pointerEvents:'none'}}
    draw={cx=>{
      void colorScheme();
      const tile=12;
      cx.fillStyle=color.canvas;
      cx.fillRect(0,0,p.width,p.height);
      cx.fillStyle=color.line;
      for(let y=0;y<p.height;y+=tile){
        for(let x=0;x<p.width;x+=tile){
          if(((x/tile)+(y/tile))%2===0)cx.fillRect(x,y,tile,tile);
        }
      }
    }}/>;
}

export function SvgCanvasView(p:SvgCanvasViewProps){
  const zoom=signal(100);
  const backdrop=signal<SvgBackdrop>('checker');
  const sanitized=computed(()=>sanitizeSvg(p.content));
  const hasRootSvg=computed(()=>/<svg[\s>]/i.test(sanitized().svg));
  const dataUrl=computed(()=>{
    const svg=sanitized().svg;
    if(!svg || !hasRootSvg())return '';
    return 'data:image/svg+xml;charset=utf-8,'+encodeURIComponent(svg);
  });
  const natural=computed(()=>extractSvgAspect(sanitized().svg));
  const loadError=linkedSignal(()=>{
    void dataUrl();
    return '';
  });

  const frameWidth=computed(()=>Math.max(80,Math.round((natural().width*zoom())/100)));
  const frameHeight=computed(()=>Math.max(60,Math.round((natural().height*zoom())/100)));

  function stepZoom(delta:number){
    hapticSelection();
    zoom.set(Math.max(ZOOM_MIN,Math.min(ZOOM_MAX,zoom()+delta)));
  }

  const stageBg=()=>{
    if(backdrop()==='checker')return 'transparent';
    const darkTheme=colorScheme()==='dark';
    if(backdrop()==='dark')return darkTheme?color.paper:color.ink;
    return darkTheme?color.ink:color.paper;
  };

  return <View testID="canvas-svg-view" class="flex-1" style={{minWidth:0,minHeight:0}}>
    <View class="flex-row flex-wrap items-center justify-between gap-2 px-3 py-0.5 border-b border-border/60 bg-card/70" style={{minHeight:mobileTouchSize()??32,minWidth:0}}>
      <View class="flex-row items-center gap-1">
        <IconButton size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop} icon="minus" label="缩小" disabled={zoom()<=ZOOM_MIN} onPress={()=>stepZoom(-ZOOM_STEP)}/>
        <Action size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop} variant="ghost"
          tabular minWidth={Math.round(48*textScale())} label={`${zoom()}%`} hint="重置为 100%" onPress={()=>{hapticSelection();zoom.set(100);}}/>
        <IconButton size={platform.desktop?'sm':'md'} compact={platform.desktop} touch={!platform.desktop} icon="plus" label="放大" disabled={zoom()>=ZOOM_MAX} onPress={()=>stepZoom(ZOOM_STEP)}/>
      </View>

      <AppTabs variant="segmented" compact accessibilityLabel="SVG 背景底色">
        <AppTab label="棋盘" selected={backdrop()==='checker'} onPress={()=>{hapticSelection();backdrop.set('checker');}}/>
        <AppTab label="浅底" selected={backdrop()==='light'} onPress={()=>{hapticSelection();backdrop.set('light');}}/>
        <AppTab label="深底" selected={backdrop()==='dark'} onPress={()=>{hapticSelection();backdrop.set('dark');}}/>
      </AppTabs>
    </View>

    <If when={sanitized().warnings.length>0}>
      <View testID="canvas-svg-warnings" class="px-3 py-1 border-b bg-warning/10 flex-row flex-wrap items-center gap-2"
        style={{borderBottomColor:color.tintWarningBorder}}>
        <Text class={`${typeClass.caption} text-warning`}>
          {'安全净化已过滤：'+sanitized().warnings.join('；')}
        </Text>
      </View>
    </If>

    <If when={!hasRootSvg() || !!loadError()} else={
      <AppScroll class="flex-1" style={{minWidth:0,minHeight:0}}
        contentStyle={{
          padding:space.lg,
          paddingBottom:space.lg+(p.bottomInset??0),
          alignItems:'center',
          justifyContent:'center',
          flexGrow:1
        }}>
        <View class="relative overflow-hidden border border-border"
          style={{
            width:frameWidth()+space.lg*2,
            maxWidth:zoom()<=100?'100%':undefined,
            height:frameHeight()+space.lg*2,
            borderRadius:radius.sheet,
            backgroundColor:stageBg(),
            padding:space.lg,
            alignItems:'center',
            justifyContent:'center'
          }}>
          <If when={backdrop()==='checker'}>
            <CheckerBackdrop width={frameWidth()+space.lg*2} height={frameHeight()+space.lg*2}/>
          </If>
          <Image
            testID="canvas-svg-image"
            src={dataUrl()}
            accessibilityLabel={p.title || 'SVG 画布预览'}
            style={{width:frameWidth(),height:frameHeight(),maxWidth:zoom()<=100?'100%':undefined,objectFit:'contain'}}
            onError={e=>{
              const msg=e.message || 'SVG 图形解码失败';
              loadError.set(msg);
              p.onReportError?.(msg);
            }}/>
        </View>
        <Text class={`mt-2 ${captionClass}`} style={tabular}>
          {`${natural().width} x ${natural().height} · ${zoom()}%`}
        </Text>
      </AppScroll>
    }>
      <View accessibilityLiveRegion="polite" class="flex-1 items-center justify-center p-6 gap-3"
        style={{paddingBottom:space.xl+(p.bottomInset??0)}}>
        <Glyph name="image" size={24} tone="muted" animate={false}/>
        <Text role="header" accessibilityLevel={2} class={`${headingClass} text-center`}>无法渲染 SVG</Text>
        <Text class={`${captionClass} text-center`} style={{maxWidth:360}}>
          {loadError() || '未检测到有效的 <svg> 根节点，可查看源码或带错返修。'}
        </Text>
        <View class="flex-row flex-wrap items-center justify-center gap-2">
          <If when={!!p.onSwitchToSource}>
            <Action size={platform.desktop?'sm':'md'} touch={!platform.desktop} variant="secondary" label="查看源码" onPress={p.onSwitchToSource!}/>
          </If>
          <If when={!!(p.onRepairError??p.onReportError)}>
            <Action size={platform.desktop?'sm':'md'} touch={!platform.desktop} variant="tonal" label="带错返修"
              onPress={()=>(p.onRepairError??p.onReportError)!(loadError() || 'SVG 缺少有效根节点或无法解码')}/>
          </If>
        </View>
      </View>
    </If>
  </View>;
}
