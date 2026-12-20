import {effect,lifecycle,Picker,WebView,type JSX,type WebViewProps,type WebViewRef} from 'nsh';
import {MobileNative} from 'workbench-mobile-native';
import type {PairLink} from '../shared/remote-protocol';
import {errorCode} from '../shared/request';

export type ParsedPairingToken=
  | {kind:'short_code';host:string;code:string}
  | {kind:'pair_link';host:string;link:PairLink};

export function parsePairingToken(input:string):ParsedPairingToken|null{
  const trimmed=input.trim();
  if(!trimmed)return null;
  const compact=/^avalonz1:([^#\s]+)#([A-Za-z0-9]+)$/i.exec(trimmed);
  if(compact){
    const code=compact[2].toUpperCase();
    if(!MobileNative.isValidShortCode(code))return null;
    try{
      const host=MobileNative.validateRelayHost(compact[1]);
      return {kind:'short_code',host,code};
    }catch{
      return null;
    }
  }
  if(/^workbench:\/\/pair(?:\?|$)/i.test(trimmed)){
    const normalized='workbench://pair'+trimmed.slice('workbench://pair'.length);
    try{
      const link=MobileNative.parsePairLink(normalized);
      let host='';
      try{host=new URL(link.url).host;}catch{}
      return {kind:'pair_link',host,link};
    }catch{
      return null;
    }
  }
  return null;
}

export async function redeem(domain:string,shortCode:string,signal:AbortSignal):Promise<PairLink>{
  const parsed=parsePairingToken(shortCode)??parsePairingToken(domain);
  if(parsed?.kind==='pair_link'){
    signal.throwIfAborted();
    return parsed.link;
  }
  const rawDomain=parsed?.kind==='short_code'?parsed.host:domain;
  const code=(parsed?.kind==='short_code'?parsed.code:shortCode).trim().toUpperCase();
  if(!MobileNative.isValidShortCode(code))throw Error('请输入有效的远端域名和六位短码（或粘贴配对口令）');
  const host=MobileNative.validateRelayHost(rawDomain);
  const res=await fetch('https://'+host+'/pair?code='+code,{signal,redirect:'error'});
  if(!res.ok)throw Error(res.status===429?'尝试过于频繁，请稍后重试':res.status===404?'短码已过期或已使用，请在 PC 上重新生成短码':'短码验证失败，请检查域名和网络后重试');
  const bundle=await res.json();
  return MobileNative.validateRedeemBundle(host,bundle);
}

export async function albumLink():Promise<PairLink|undefined>{
  const [picked]=await Picker.pickImages({limit:1,maxDimension:1600,quality:0.96,format:'compatible'});
  if(!picked)return;
  if(picked.file.size>8*1024*1024)throw Error('图片超过 8 MB，请选择较小的二维码截图重试');
  const bytes=new Uint8Array(await picked.file.arrayBuffer());
  return MobileNative.decodeQrPairLink(bytes);
}

export type ScanQrFastPathResult=
  | {kind:'pair_link';link:PairLink}
  | {kind:'next'}
  | {kind:'invalid'};

export function parseScannedQrMessage(data:string):ScanQrFastPathResult|null{
  if(!data.startsWith('qr:'))return null;
  const payload=data.slice(3).trim();
  if(!payload)return {kind:'next'};
  if(payload.length>8192)return {kind:'invalid'};
  try{
    return {kind:'pair_link',link:MobileNative.parsePairLink(payload)};
  }catch{
    return {kind:'invalid'};
  }
}

const scannerPage=`<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; media-src blob: mediastream:">
<style>
  body { margin:0; overflow:hidden; background:transparent }
  video, canvas { position:absolute; inset:0; width:100%; height:100% }
  video { opacity:0; pointer-events:none }
  p { position:absolute; bottom:8px; left:8px; right:8px; margin:0; padding:6px;
    background:#17151edb; color:white; font:14px sans-serif; text-align:center }
</style></head><body>
<video muted playsinline disablepictureinpicture aria-hidden="true"></video><canvas aria-hidden="true"></canvas>
<p role="status" hidden>这不是 PC 配对二维码，请重新对准</p>
<script>
  const video=document.querySelector('video'), hint=document.querySelector('p');
  const previewCanvas=document.querySelector('canvas'), previewContext=previewCanvas.getContext('2d',{alpha:false});
  const sampleCanvas=document.createElement('canvas'), sampleContext=sampleCanvas.getContext('2d',{alpha:false});
  const PREVIEW_MAX_EDGE=540, SAMPLE_MAX_EDGE=1080, SAMPLE_JPEG_QUALITY=0.9;
  const NEXT_RETRY_MS=70, INVALID_RETRY_MS=180;
  let stream, timer, startupTimer, detector=null, stopped=false, ready=false, sample=true;
  function stop() {
    stopped=true;
    clearTimeout(timer);
    clearTimeout(startupTimer);
    if(stream) stream.getTracks().forEach(track=>track.stop());
    video.srcObject=null;
  }
  function exit(reason) {
    if(stopped) return;
    stop();
    window.nsh.postMessage(reason);
  }
  async function initDetector() {
    if(typeof BarcodeDetector!=='function') return;
    try {
      if(typeof BarcodeDetector.getSupportedFormats==='function') {
        const formats=await BarcodeDetector.getSupportedFormats();
        if(!Array.isArray(formats) || !formats.includes('qr_code')) return;
      }
      if(!stopped) detector=new BarcodeDetector({formats:['qr_code']});
    } catch {
      detector=null;
    }
  }
  function applyCameraConstraints(track) {
    if(!track || typeof track.getCapabilities!=='function' || typeof track.applyConstraints!=='function') return;
    try {
      const caps=track.getCapabilities();
      if(!caps || typeof caps!=='object') return;
      const advanced=[];
      if(Array.isArray(caps.focusMode) && caps.focusMode.includes('continuous')) advanced.push({focusMode:'continuous'});
      if(Array.isArray(caps.exposureMode) && caps.exposureMode.includes('continuous')) advanced.push({exposureMode:'continuous'});
      if(Array.isArray(caps.whiteBalanceMode) && caps.whiteBalanceMode.includes('continuous')) advanced.push({whiteBalanceMode:'continuous'});
      if(advanced.length) Promise.resolve(track.applyConstraints({advanced})).catch(()=>{});
    } catch {}
  }
  async function openStream() {
    try {
      return await navigator.mediaDevices.getUserMedia({
        video:{facingMode:{ideal:'environment'},width:{ideal:1920},height:{ideal:1080}},audio:false
      });
    } catch(error) {
      if(error && (error.name==='OverconstrainedError' || error.name==='ConstraintNotSatisfiedError')) {
        return await navigator.mediaDevices.getUserMedia({
          video:{facingMode:{ideal:'environment'}},audio:false
        });
      }
      throw error;
    }
  }
  function sendJpegSample() {
    if(stopped) return;
    try {
      window.nsh.postMessage(sampleCanvas.toDataURL('image/jpeg',SAMPLE_JPEG_QUALITY));
    } catch { exit('unavailable'); }
  }
  function pickQrPayload(codes) {
    if(!Array.isArray(codes) || !codes.length) return '';
    let first='';
    for(const item of codes) {
      const value=item && typeof item.rawValue==='string'?item.rawValue.trim():'';
      if(!value) continue;
      if(/^workbench:\\/\\/pair(?:\\?|$)/i.test(value)) return value;
      if(!first) first=value;
    }
    return first;
  }
  function sampleFrame(sx,sy,size) {
    const sampleEdge=Math.min(size,SAMPLE_MAX_EDGE);
    if(sampleCanvas.width!==sampleEdge || sampleCanvas.height!==sampleEdge) {
      sampleCanvas.width=sampleCanvas.height=sampleEdge;
    }
    sampleContext.drawImage(video,sx,sy,size,size,0,0,sampleEdge,sampleEdge);
    const activeDetector=detector;
    if(activeDetector) {
      activeDetector.detect(sampleCanvas).then(codes=>{
        if(stopped) return;
        const payload=pickQrPayload(codes);
        if(payload) {
          window.nsh.postMessage('qr:'+payload);
          return;
        }
        sendJpegSample();
      },()=>{
        if(detector===activeDetector) detector=null;
        sendJpegSample();
      });
      return;
    }
    sendJpegSample();
  }
  function drawFrame() {
    if(stopped) return;
    try {
      const w=video.videoWidth, h=video.videoHeight;
      if(video.readyState>=video.HAVE_CURRENT_DATA && w && h) {
        const size=Math.min(w,h), sx=(w-size)/2, sy=(h-size)/2;
        const previewEdge=Math.min(size,PREVIEW_MAX_EDGE);
        if(previewCanvas.width!==previewEdge || previewCanvas.height!==previewEdge) {
          previewCanvas.width=previewCanvas.height=previewEdge;
        }
        previewContext.drawImage(video,sx,sy,size,size,0,0,previewEdge,previewEdge);
        if(!ready) {
          ready=true;
          clearTimeout(startupTimer);
          window.nsh.postMessage('first-frame');
        }
        if(sample) {
          sample=false;
          sampleFrame(sx,sy,size);
        }
      }
      nextFrame();
    } catch { exit('unavailable'); }
  }
  function nextFrame() {
    if(video.requestVideoFrameCallback) video.requestVideoFrameCallback(drawFrame);
    else requestAnimationFrame(drawFrame);
  }
  window.addEventListener('message',event=>{
    if(event.data==='stop') { stop(); return; }
    if(stopped) return;
    if(event.data==='next' || event.data==='invalid') {
      hint.hidden=event.data!=='invalid';
      clearTimeout(timer);
      timer=setTimeout(()=>{ sample=true; },event.data==='invalid'?INVALID_RETRY_MS:NEXT_RETRY_MS);
    }
  });
  document.addEventListener('visibilitychange',()=>{ if(document.hidden) exit('cancel'); });
  window.addEventListener('pagehide',()=>exit('cancel'));
  (async()=>{
    try {
      void initDetector();
      stream=await openStream();
      if(stopped) { stop(); return; }
      if(document.hidden) { exit('cancel'); return; }
      video.srcObject=stream;
      const track=stream.getVideoTracks()[0];
      if(track) track.onended=()=>exit('unavailable');
      startupTimer=setTimeout(()=>exit('timeout'),12000);
      await video.play();
      if(!stopped) {
        applyCameraConstraints(track);
        nextFrame();
      }
    } catch(error) {
      if(error && error.name==='NotAllowedError') exit(stream?'play-blocked':'denied');
      else if(error && error.name==='NotFoundError') exit('no-camera');
      else if(error && error.name==='NotReadableError') exit('camera-busy');
      else exit('unavailable');
    }
  })();
</script></body></html>`;

let scanning=false;
const cameraErrors=new Map([
  ['timeout','相机启动超时，请重试或从相册识别二维码'],
  ['play-blocked','系统阻止了相机预览，请重试或从相册识别二维码'],
  ['no-camera','未找到可用相机，请从相册识别二维码或使用短码连接'],
  ['camera-busy','无法读取相机画面，请关闭占用相机的应用后重试']
]);

export async function scanLink(signal:AbortSignal,preview:(props:WebViewProps)=>JSX.Element=WebView,
  present:(render:()=>JSX.Element)=>()=>void,onFirstFrame:()=>void):Promise<PairLink|undefined>{
  if(signal.aborted || lifecycle()==='background')return;
  if(scanning)throw Error('扫码取景已打开');
  let view:WebViewRef|undefined,unmount:(()=>void)|undefined,cancel:(()=>void)|undefined;
  let finished=false,decoding=false;
  scanning=true;
  try{
    return await new Promise<PairLink|undefined>((resolve,reject)=>{
      function finish(link?:PairLink,error?:Error){
        if(finished)return;
        finished=true;
        if(error)reject(error);
        else resolve(link);
      }
      cancel=()=>finish();
      signal.addEventListener('abort',cancel);
      async function receive({data}:{data:string}){
        if(finished)return;
        if(data==='cancel'){finish();return;}
        if(data==='first-frame'){onFirstFrame();return;}
        if(data==='denied'){
          const error=Error('相机权限被拒绝，请在系统设置中允许相机访问，或从相册识别二维码');
          error.name='NotAllowedError';
          finish(undefined,error);
          return;
        }
        if(data.startsWith('qr:')){
          if(decoding)return;
          const fastPath=parseScannedQrMessage(data);
          if(fastPath?.kind==='pair_link')finish(fastPath.link);
          else if(fastPath && !finished)view?.postMessage(fastPath.kind);
          return;
        }
        const prefix='data:image/jpeg;base64,';
        if(!data.startsWith(prefix) || data.length>4*1024*1024){
          finish(undefined,Error(cameraErrors.get(data)??'无法使用相机，请从相册识别二维码'));return;
        }
        if(decoding)return;
        decoding=true;
        try{
          finish(await MobileNative.decodeQrPairLinkDataUrl(data));
        }catch(error){
          const code=errorCode(error);
          if(!finished)view?.postMessage((code==='ERR_QR_NOT_FOUND' || (!code && String(error).includes('未识别到二维码')))?'next':'invalid');
        }finally{decoding=false;}
      }
      unmount=present(()=>{
        effect(()=>{if(lifecycle()==='background')finish();});
        return preview({baseUrl:'https://scanner.invalid/',html:scannerPage,scrollable:false,style:{flex:1},
          accessibilityLabel:'扫描配对二维码',ref:node=>{view=node;},onMessage:receive,
          onError:e=>{
            const fallback=e?.code==='ERR_FEATURE_UNAVAILABLE_ON_PLATFORM'
              ?'当前平台不支持相机扫码，请从相册识别二维码或使用短码连接'
              :'无法打开扫码界面，请重试或从相册识别二维码';
            const error=Object.assign(Error(e?.message || fallback),{
              ...(e?.code?{code:e.code}:{}),
              ...(e?.code==='ERR_ACCESS_DENIED'?{permission:'webview',resource:'https://scanner.invalid/'}:{})
            });
            finish(undefined,error);
          }});
      });
    });
  }finally{
    finished=true;
    if(cancel)signal.removeEventListener('abort',cancel);
    try{view?.postMessage('stop');}
    finally{scanning=false;unmount?.();}
  }
}
