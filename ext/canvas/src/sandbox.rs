//! HTML and CDN-backed Mermaid WebView sandbox document builders.

use crate::app_sandbox::{
    build_virtual_bootstrap_script, compile_error_html_for_kind, escape_style_closing_tags,
};
use crate::types::{
    CANVAS_APP_SANDBOX_CSP, CANVAS_BRIDGE_GESTURE_WINDOW_MS, CANVAS_BRIDGE_PROMPT_MAX_BYTES,
    CANVAS_POST_MESSAGE_MAX_BYTES, CANVAS_SANDBOX_CSP, CANVAS_UI_STATE_MAX_BYTES, CanvasKind,
    CanvasTheme, CanvasValidationResult, CanvasVirtualFile, ParsedTag, WrappedAppSandbox,
    WrappedHtmlSandbox, WrappedMermaidSandbox, decode_html_entities, find_raw_close_tag,
    json_for_script_tag, parse_markup_tag, push_warning,
};
use serde_json::json;

const MERMAID_CDN_ESM_URL: &str =
    "https://cdn.jsdelivr.net/npm/mermaid@11.4.1/dist/mermaid.esm.min.mjs";

/// Timeout in milliseconds before reporting a CDN weak-network/offline error
/// while loading Mermaid, React, or Vue runtime modules.
pub(crate) const SANDBOX_CDN_TIMEOUT_MS: u32 = 12_000;

/// Timeout in milliseconds before an unacknowledged `window.avaloon` request settles as rejected.
const SANDBOX_BRIDGE_ACK_TIMEOUT_MS: u32 = 15_000;

/// Interactive sandbox kinds that receive the `window.avaloon` bidirectional bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BridgeSandboxKind {
    Html,
    React,
    Vue,
}

impl BridgeSandboxKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::React => "react",
            Self::Vue => "vue",
        }
    }

    const fn is_app_mode(self) -> bool {
        matches!(self, Self::React | Self::Vue)
    }
}

/// Inline JS helper classifying weak-network/offline CDN module load errors.
pub(crate) const SANDBOX_IS_CDN_ERROR_JS: &str = r#"function isCdnLoadError(err){const m=String(err&&err.message?err.message:err||'');return /failed to fetch|dynamically imported module|importing a module script failed|error loading|networkerror|load failed|failed to resolve module|timeout|err_internet|err_connection|err_name_not_resolved/i.test(m);}"#;

const SANDBOX_BRIDGE_HELPERS_JS: &str = r#"var te=typeof TextEncoder==='function'?new TextEncoder():null;function canPost(){return !!(window.nsh&&typeof window.nsh.postMessage==='function');}function post(o){try{if(canPost())window.nsh.postMessage(JSON.stringify(o));}catch(_){}}function trunc(s){s=String(s==null?'':s);return s.length>1800?s.slice(0,1800):s;}function utf8Bytes(s){if(te)return te.encode(s).length;var n=0;for(var i=0;i<s.length;i++){var c=s.charCodeAt(i);if(c<128)n+=1;else if(c<2048)n+=2;else if(c>=0xd800&&c<=0xdbff&&i+1<s.length){var nx=s.charCodeAt(i+1);if(nx>=0xdc00&&nx<=0xdfff){i++;n+=4;}else n+=3;}else n+=3;}return n;}function truncUtf8(s,maxB){s=String(s==null?'':s);if(utf8Bytes(s)<=maxB)return s;var out='',used=0;for(var i=0;i<s.length;i++){var c=s.charCodeAt(i),ch=s.charAt(i),step=1;if(c>=0xd800&&c<=0xdbff&&i+1<s.length){var nx=s.charCodeAt(i+1);if(nx>=0xdc00&&nx<=0xdfff){ch+=s.charAt(++i);step=4;}else step=3;}else if(c>=2048)step=3;else if(c>=128)step=2;if(used+step>maxB)break;out+=ch;used+=step;}return out;}function isPlainObj(v){return !!v&&typeof v==='object'&&!Array.isArray(v)&&Object.prototype.toString.call(v)==='[object Object]';}function cloneJson(v){if(v===null||v===undefined)return null;return JSON.parse(JSON.stringify(v));}"#;

const SANDBOX_BRIDGE_RUNTIME_JS: &str = r#"function reportHeight(){var h=Math.max(document.documentElement?document.documentElement.scrollHeight:0,document.body?document.body.scrollHeight:0);if(h>0&&h!==lastH){lastH=h;post({type:'resize',height:h});}}function watchResize(){reportHeight();if(typeof ResizeObserver==='function'&&document.body){try{new ResizeObserver(function(){if(resizeTimer)clearTimeout(resizeTimer);resizeTimer=setTimeout(reportHeight,80);}).observe(document.body);}catch(_){}}}window.addEventListener('error',function(e){emitErr(e&&(e.message||(e.error&&e.error.message))||'Script error',e&&e.lineno,e&&e.colno);});window.addEventListener('unhandledrejection',function(e){var r=e&&e.reason;emitErr(r&&r.message?r.message:String(r||'Unhandled promise rejection'));});var origErr=console&&console.error?console.error.bind(console):null;if(console){console.error=function(){try{var parts=[];for(var i=0;i<arguments.length;i++)parts.push(typeof arguments[i]==='string'?arguments[i]:String(arguments[i]));emitErr(parts.join(' '));}catch(_){}if(origErr)origErr.apply(console,arguments);};}document.addEventListener('click',function(e){var el=e.target;while(el&&el.tagName!=='A')el=el.parentElement;if(!el)return;var href=el.getAttribute('href');if(!href||href.charAt(0)==='#')return;e.preventDefault();post({type:'link_click',href:trunc(href)});},true);var lastGestureAt=0;function markGesture(e){if(e&&e.isTrusted===true)lastGestureAt=Date.now();}var gestureEvents=['pointerdown','click','keydown','submit'];for(var gi=0;gi<gestureEvents.length;gi++){window.addEventListener(gestureEvents[gi],markGesture,true);}function isUserActivated(){var dt=Date.now()-lastGestureAt;var recent=lastGestureAt>0&&dt>=0&&dt<=GESTURE_MS;var ua=false;try{ua=!!(navigator&&navigator.userActivation&&navigator.userActivation.isActive);}catch(_){}return recent||ua;}var bridgeContext={canvasId:'',slug:'',title:'',kind:INIT_KIND,version:0,theme:INIT_THEME,viewMode:'inspector',sessionBusy:false,sessionState:'idle',readOnly:false};var bridgeState=null,bridgeStateJson='null',ctxListeners=[],stateListeners=[],reqSeq=0,pending=Object.create(null);function copyContext(){var c={canvasId:bridgeContext.canvasId,slug:bridgeContext.slug,title:bridgeContext.title,kind:bridgeContext.kind,version:bridgeContext.version,theme:bridgeContext.theme,viewMode:bridgeContext.viewMode,sessionBusy:bridgeContext.sessionBusy,sessionState:bridgeContext.sessionState,readOnly:bridgeContext.readOnly};if(typeof bridgeContext.lastReplyExcerpt==='string')c.lastReplyExcerpt=bridgeContext.lastReplyExcerpt;return c;}function notifyContext(){var snap=ctxListeners.slice();for(var i=0;i<snap.length;i++){try{snap[i](copyContext());}catch(err){emitErr(err&&err.message?err.message:String(err));}}}function notifyState(){var snap=stateListeners.slice();for(var i=0;i<snap.length;i++){try{snap[i](bridgeState===null?null:cloneJson(bridgeState));}catch(err){emitErr(err&&err.message?err.message:String(err));}}}function setLocalState(next){var clean=next===null?null:cloneJson(next);var nextJson=clean===null?'null':JSON.stringify(clean);if(nextJson===bridgeStateJson)return;bridgeState=clean;bridgeStateJson=nextJson;notifyState();}function sendWithAck(msg,extra){if(!canPost())return Promise.resolve({ok:false,status:'rejected',reason:'宿主桥接不可用'});var id='av_'+(++reqSeq)+'_'+Date.now().toString(36);msg.requestId=id;return new Promise(function(resolve){var entry={resolve:resolve,isStateSet:!!(extra&&extra.isStateSet),nextState:extra?extra.nextState:undefined,timer:0};entry.timer=setTimeout(function(){if(!pending[id])return;delete pending[id];resolve({ok:false,status:'rejected',reason:'宿主响应超时'});},ACK_TIMEOUT_MS);pending[id]=entry;post(msg);});}function applyTheme(t){var dark=t==='dark';document.documentElement.classList.toggle('dark',dark);document.documentElement.setAttribute('data-avaloon-theme',dark?'dark':'light');document.documentElement.style.colorScheme=dark?'dark':'light';}var avaloonApi=Object.freeze({sendPrompt:function(text,opts){if(typeof text!=='string'||!text.trim())return Promise.resolve({ok:false,status:'rejected',reason:'提示词不能为空'});if(utf8Bytes(text)>PROMPT_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'提示词超过 16 KiB 上限'});var msg={type:'avaloon_prompt',text:text,userActivated:isUserActivated()};if(opts&&(opts.mode==='queue'||opts.mode==='interrupt'))msg.mode=opts.mode;return sendWithAck(msg);},fillDraft:function(text){if(typeof text!=='string'||!text.trim())return {ok:false,reason:'草稿内容不能为空'};if(utf8Bytes(text)>PROMPT_MAX)return {ok:false,reason:'草稿内容超过 16 KiB 上限'};if(bridgeContext.readOnly)return {ok:false,reason:'当前会话为只读模式'};if(!canPost())return {ok:false,reason:'宿主桥接不可用'};post({type:'avaloon_fill_draft',text:text});return {ok:true};},emitAction:function(action,payload,opts){if(typeof action!=='string'||!action.trim())return Promise.resolve({ok:false,status:'rejected',reason:'动作名称不能为空'});var act=action.trim(),actBytes=utf8Bytes(act);if(actBytes>PROMPT_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'动作载荷超过 16 KiB 上限'});var msg={type:'avaloon_action',action:act,userActivated:isUserActivated()};if(arguments.length>=2&&payload!==undefined){var pj;try{pj=JSON.stringify(payload);}catch(_){return Promise.resolve({ok:false,status:'rejected',reason:'动作载荷不可序列化'});}if(pj===undefined)return Promise.resolve({ok:false,status:'rejected',reason:'动作载荷不可序列化'});if(actBytes+utf8Bytes(pj)>PROMPT_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'动作载荷超过 16 KiB 上限'});msg.payload=JSON.parse(pj);}if(opts&&(opts.mode==='queue'||opts.mode==='interrupt'))msg.mode=opts.mode;return sendWithAck(msg);},getContext:function(){return copyContext();},onContextChange:function(cb){if(typeof cb!=='function')return function(){};if(ctxListeners.indexOf(cb)<0)ctxListeners.push(cb);return function(){var idx=ctxListeners.indexOf(cb);if(idx>=0)ctxListeners.splice(idx,1);};},toast:function(message,tone){if(typeof message!=='string'||!message.trim())return;var text=truncUtf8(message.trim(),MSG_MAX);if(!text)return;var msg={type:'avaloon_toast',message:text};if(tone==='default'||tone==='success'||tone==='warning'||tone==='danger')msg.tone=tone;post(msg);},copyText:function(text){if(typeof text!=='string'||!text.length)return Promise.resolve({ok:false,status:'rejected',reason:'复制内容不能为空'});if(utf8Bytes(text)>PROMPT_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'复制内容超过 16 KiB 上限'});return sendWithAck({type:'avaloon_copy',text:text});},getState:function(){return bridgeState===null?null:cloneJson(bridgeState);},setState:function(next,opts){var replace=!!(opts&&opts.replace===true);var payloadState=null,previewState=null;if(next!==null){if(!isPlainObj(next))return Promise.resolve({ok:false,status:'rejected',reason:'画布状态必须为 JSON 对象或 null'});var sj;try{sj=JSON.stringify(next);}catch(_){return Promise.resolve({ok:false,status:'rejected',reason:'画布状态不可序列化'});}if(typeof sj!=='string')return Promise.resolve({ok:false,status:'rejected',reason:'画布状态不可序列化'});if(utf8Bytes(sj)>STATE_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'画布状态超过 64 KiB 上限'});payloadState=JSON.parse(sj);if(!isPlainObj(payloadState))return Promise.resolve({ok:false,status:'rejected',reason:'画布状态必须为 JSON 对象或 null'});previewState=(replace||!isPlainObj(bridgeState))?cloneJson(payloadState):Object.assign(cloneJson(bridgeState),payloadState);if(utf8Bytes(JSON.stringify(previewState))>STATE_MAX)return Promise.resolve({ok:false,status:'rejected',reason:'合并后画布状态超过 64 KiB 上限'});}var msg={type:'avaloon_state_set',state:payloadState};if(replace)msg.replace=true;return sendWithAck(msg,{isStateSet:true,nextState:previewState});},onStateChange:function(cb){if(typeof cb!=='function')return function(){};if(stateListeners.indexOf(cb)<0)stateListeners.push(cb);return function(){var idx=stateListeners.indexOf(cb);if(idx>=0)stateListeners.splice(idx,1);};}});try{Object.defineProperty(window,'avaloon',{value:avaloonApi,writable:false,configurable:false,enumerable:true});}catch(_){try{window.avaloon=avaloonApi;}catch(_){}}window.addEventListener('message',function(e){var d=e&&e.data;if(typeof d==='string'){try{d=JSON.parse(d);}catch(_){return;}}if(!d||typeof d!=='object')return;if(d.type==='avaloon_theme'&&(d.theme==='dark'||d.theme==='light')){applyTheme(d.theme);if(bridgeContext.theme!==d.theme){bridgeContext.theme=d.theme;notifyContext();}return;}if(d.type==='avaloon_context'&&isPlainObj(d.context)){var c=d.context;var nextCtx={canvasId:typeof c.canvasId==='string'?c.canvasId:bridgeContext.canvasId,slug:typeof c.slug==='string'?c.slug:bridgeContext.slug,title:typeof c.title==='string'?c.title:bridgeContext.title,kind:typeof c.kind==='string'?c.kind:bridgeContext.kind,version:typeof c.version==='number'&&isFinite(c.version)?c.version:bridgeContext.version,theme:(c.theme==='dark'||c.theme==='light')?c.theme:bridgeContext.theme,viewMode:(c.viewMode==='stage'||c.viewMode==='inspector'||c.viewMode==='standalone')?c.viewMode:bridgeContext.viewMode,sessionBusy:!!c.sessionBusy,sessionState:typeof c.sessionState==='string'?c.sessionState:bridgeContext.sessionState,readOnly:!!c.readOnly};if(typeof c.lastReplyExcerpt==='string')nextCtx.lastReplyExcerpt=c.lastReplyExcerpt;var changed=JSON.stringify(nextCtx)!==JSON.stringify(bridgeContext);bridgeContext=nextCtx;if(changed)notifyContext();return;}if(d.type==='avaloon_state_sync'){if(d.state===null||isPlainObj(d.state))setLocalState(d.state);return;}if(d.type==='avaloon_bridge_ack'&&typeof d.requestId==='string'){var entry=pending[d.requestId];if(!entry)return;delete pending[d.requestId];clearTimeout(entry.timer);var ack={ok:!!d.ok,status:typeof d.status==='string'?d.status:(d.ok?'sent':'rejected')};if(typeof d.reason==='string'&&d.reason)ack.reason=d.reason;var hasState=d.state===null||isPlainObj(d.state);if(hasState)ack.state=cloneJson(d.state);if(entry.isStateSet&&ack.ok){setLocalState(hasState?ack.state:entry.nextState);}entry.resolve(ack);}});"#;

/// Returns an inline `<script>` injected at the start of `<head>` (right after CSP) that isolates
/// sandbox storage to a single-page in-memory `Map` for `localStorage`/`sessionStorage` and
/// disables persistent `indexedDB`, `caches`, and `document.cookie` access.
pub(crate) fn sandbox_storage_isolation_script() -> &'static str {
    r#"<script>(function(){function def(t,k,d){try{Object.defineProperty(t,k,d);}catch(_){}}function lockWin(k,d){def(window,k,d);if(typeof Window!=='undefined'&&Window.prototype&&Object.prototype.hasOwnProperty.call(Window.prototype,k))def(Window.prototype,k,d);}function memStorage(){var m=new Map();var s={get length(){return m.size;},key:function(i){i=Number(i);if(!isFinite(i)||i<0)return null;var ks=Array.from(m.keys());var idx=Math.trunc(i);return idx<ks.length?ks[idx]:null;},getItem:function(k){k=String(k);return m.has(k)?m.get(k):null;},setItem:function(k,v){m.set(String(k),String(v));},removeItem:function(k){m.delete(String(k));},clear:function(){m.clear();}};if(typeof Proxy!=='function')return s;return new Proxy(s,{get:function(t,p,r){if(p in t)return Reflect.get(t,p,r);if(typeof p==='string')return m.has(p)?m.get(p):undefined;return undefined;},set:function(t,p,v){if(typeof p==='string'&&!(p in t)){m.set(p,String(v));return true;}return false;},deleteProperty:function(t,p){if(typeof p==='string'&&!(p in t)){m.delete(p);return true;}return false;},has:function(t,p){return (p in t)||(typeof p==='string'&&m.has(p));},ownKeys:function(){return Array.from(m.keys());},getOwnPropertyDescriptor:function(t,p){if(typeof p==='string'&&m.has(p))return{enumerable:true,configurable:true,value:m.get(p),writable:true};return Reflect.getOwnPropertyDescriptor(t,p);}});}var ls=memStorage(),ss=memStorage();lockWin('localStorage',{get:function(){return ls;},configurable:false,enumerable:true});lockWin('sessionStorage',{get:function(){return ss;},configurable:false,enumerable:true});lockWin('indexedDB',{get:function(){return undefined;},configurable:false,enumerable:true});lockWin('caches',{get:function(){return undefined;},configurable:false,enumerable:true});var noCookie={get:function(){return '';},set:function(){},configurable:false,enumerable:true};def(document,'cookie',noCookie);if(typeof Document!=='undefined'&&Document.prototype)def(Document.prototype,'cookie',noCookie);})();</script>"#
}

pub(crate) fn sandbox_monitor_bridge_script(
    kind: BridgeSandboxKind,
    theme: CanvasTheme,
) -> String {
    let app_mode = kind.is_app_mode();
    let init_kind = kind.as_str();
    let init_theme = theme.as_str();
    let show_err_fn = if app_mode {
        "var pendingErr=null;function showErr(msg){var t=trunc(msg);var el=document.getElementById('avaloon-error');if(el){el.textContent=t;el.style.display='block';pendingErr=null;}else{pendingErr=t;}}"
    } else {
        ""
    };
    let emit_err_body = if app_mode {
        "var text=trunc(msg||'运行异常');showErr(text);var now=Date.now();if(sent>=20)return;if(sent>=5&&now-lastErr<100)return;sent++;lastErr=now;var p={type:'runtime_error',message:text};"
    } else {
        "var now=Date.now();if(sent>=20)return;if(sent>=5&&now-lastErr<100)return;sent++;lastErr=now;var p={type:'runtime_error',message:trunc(msg)};"
    };
    let tail = if app_mode {
        "window.__avaloonPost=post;\
window.__avaloonEmitErr=emitErr;\
window.__avaloonReportHeight=reportHeight;\
window.__avaloonWatchResize=watchResize;\
document.addEventListener('DOMContentLoaded',function(){if(pendingErr)showErr(pendingErr);});"
    } else {
        "if(document.documentElement){if(INIT_THEME==='dark')document.documentElement.classList.add('dark');document.documentElement.setAttribute('data-avaloon-theme',INIT_THEME);}\
function onReady(){post({type:'ready'});watchResize();}\
if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',onReady);else onReady();\
window.addEventListener('load',reportHeight);"
    };

    format!(
        "<script>(function(){{\
var sent=0,lastErr=0,lastH=-1,resizeTimer=0;\
var PROMPT_MAX={CANVAS_BRIDGE_PROMPT_MAX_BYTES},STATE_MAX={CANVAS_UI_STATE_MAX_BYTES},MSG_MAX={CANVAS_POST_MESSAGE_MAX_BYTES},GESTURE_MS={CANVAS_BRIDGE_GESTURE_WINDOW_MS},ACK_TIMEOUT_MS={SANDBOX_BRIDGE_ACK_TIMEOUT_MS};\
var INIT_KIND='{init_kind}',INIT_THEME='{init_theme}';\
{SANDBOX_BRIDGE_HELPERS_JS}\
{show_err_fn}\
function emitErr(msg,line,col){{{emit_err_body}if(typeof line==='number'&&isFinite(line)&&line>0)p.line=Math.trunc(line);if(typeof col==='number'&&isFinite(col)&&col>0)p.col=Math.trunc(col);post(p);}}\
{SANDBOX_BRIDGE_RUNTIME_JS}\
{tail}\
}})();</script>"
    )
}

fn html_sandbox_preamble(theme: CanvasTheme, mobile_stage: bool) -> String {
    let (scheme, bg, fg, muted, border) = match theme {
        CanvasTheme::Light => ("light", "#f6f5f1", "#1e201f", "#5a605d", "#e3e2db"),
        CanvasTheme::Dark => ("dark", "#141514", "#ecebe6", "#9a9e9a", "#2c302e"),
    };
    let isolation = sandbox_storage_isolation_script();
    let bridge = sandbox_monitor_bridge_script(BridgeSandboxKind::Html, theme);
    let padding = if mobile_stage { "" } else { "padding:16px;" };
    format!(
        "<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{CANVAS_SANDBOX_CSP}\">\
{isolation}\
<style>:where(html,body){{color-scheme:{scheme};background:{bg};color:{fg};margin:0;{padding}font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;box-sizing:border-box;}}:where(*,*::before,*::after){{box-sizing:inherit;}}:where(hr){{border:0;border-top:1px solid {border};}}:where(small){{color:{muted};}}</style>\
{bridge}"
    )
}

fn is_blocked_meta_http_equiv(tag: &ParsedTag<'_>) -> bool {
    tag.attrs.iter().any(|(k, v)| {
        if !k.eq_ignore_ascii_case("http-equiv") {
            return false;
        }
        let equiv = decode_html_entities(v.unwrap_or(""))
            .trim()
            .to_ascii_lowercase();
        matches!(
            equiv.as_str(),
            "refresh"
                | "content-security-policy"
                | "content-security-policy-report-only"
                | "set-cookie"
        )
    })
}

fn assemble_wrapped_html_with_extra(
    cleaned: &str,
    theme: CanvasTheme,
    mobile_stage: bool,
    extra_head: &str,
    head_insert_at: Option<usize>,
    html_insert_at: Option<usize>,
) -> String {
    let mut preamble = html_sandbox_preamble(theme, mobile_stage);
    preamble.push_str(extra_head);
    if let Some(pos) = head_insert_at {
        let mut out = String::with_capacity(cleaned.len() + preamble.len());
        out.push_str(&cleaned[..pos]);
        out.push_str(&preamble);
        out.push_str(&cleaned[pos..]);
        out
    } else if let Some(pos) = html_insert_at {
        let mut out = String::with_capacity(cleaned.len() + preamble.len() + 13);
        out.push_str(&cleaned[..pos]);
        out.push_str("<head>");
        out.push_str(&preamble);
        out.push_str("</head>");
        out.push_str(&cleaned[pos..]);
        out
    } else {
        let dark_class = match theme {
            CanvasTheme::Light => "",
            CanvasTheme::Dark => " class=\"dark\"",
        };
        let theme_attr = theme.as_str();
        format!(
            "<!doctype html><html lang=\"zh-CN\"{dark_class} data-avaloon-theme=\"{theme_attr}\"><head>{preamble}</head><body>{cleaned}</body></html>"
        )
    }
}

fn assemble_wrapped_html(
    cleaned: &str,
    theme: CanvasTheme,
    mobile_stage: bool,
    head_insert_at: Option<usize>,
    html_insert_at: Option<usize>,
) -> String {
    assemble_wrapped_html_with_extra(
        cleaned,
        theme,
        mobile_stage,
        "",
        head_insert_at,
        html_insert_at,
    )
}

/// Strips dangerous `<meta>`/`<base>` directives from `raw` HTML and wraps it with the
/// controlled-network whitelist CSP ([`CANVAS_SANDBOX_CSP`]), in-memory storage isolation,
/// and rate-limited `window.nsh.postMessage` monitor bridge.
#[must_use]
pub fn wrap_html_sandbox(raw: &str, theme: CanvasTheme) -> WrappedHtmlSandbox {
    wrap_html_sandbox_for_view(raw, theme, false)
}

#[must_use]
pub fn wrap_html_sandbox_for_view(
    raw: &str,
    theme: CanvasTheme,
    mobile_stage: bool,
) -> WrappedHtmlSandbox {
    let bytes = raw.as_bytes();
    let mut cleaned = String::with_capacity(raw.len());
    let mut warnings = Vec::new();
    let mut head_insert_at: Option<usize> = None;
    let mut html_insert_at: Option<usize> = None;
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let next = raw[i..].find('<').map_or(bytes.len(), |off| i + off);
            cleaned.push_str(&raw[i..next]);
            i = next;
            continue;
        }
        if raw[i..].starts_with("<!--") {
            let end = raw[i + 4..]
                .find("-->")
                .map_or(bytes.len(), |off| i + 4 + off + 3);
            cleaned.push_str(&raw[i..end]);
            i = end;
            continue;
        }
        if raw[i..].starts_with("<!") || raw[i..].starts_with("<?") {
            let end = raw[i..].find('>').map_or(bytes.len(), |off| i + off + 1);
            cleaned.push_str(&raw[i..end]);
            i = end;
            continue;
        }
        let Some(tag) = parse_markup_tag(raw, i) else {
            cleaned.push('<');
            i += 1;
            continue;
        };
        let lower = tag.name.to_ascii_lowercase();
        let raw_slice = &raw[i..tag.end];
        i = tag.end;

        if !tag.closing && lower == "base" {
            push_warning(&mut warnings, "已移除 HTML 中的 <base> 标签");
            continue;
        }
        if !tag.closing && lower == "meta" && is_blocked_meta_http_equiv(&tag) {
            push_warning(
                &mut warnings,
                "已移除 HTML 中受限的 <meta http-equiv> 指令",
            );
            continue;
        }

        cleaned.push_str(raw_slice);
        if !tag.closing && !tag.self_closing {
            if lower == "head" && head_insert_at.is_none() {
                head_insert_at = Some(cleaned.len());
            } else if lower == "html" && html_insert_at.is_none() {
                html_insert_at = Some(cleaned.len());
            } else if lower == "script" {
                let end = find_raw_close_tag(raw, i, b"</script").map_or(bytes.len(), |(_, e)| e);
                cleaned.push_str(&raw[i..end]);
                i = end;
            } else if lower == "style" {
                let end = find_raw_close_tag(raw, i, b"</style").map_or(bytes.len(), |(_, e)| e);
                cleaned.push_str(&raw[i..end]);
                i = end;
            }
        }
    }

    WrappedHtmlSandbox {
        html: assemble_wrapped_html(&cleaned, theme, mobile_stage, head_insert_at, html_insert_at),
        warnings,
    }
}

/// Compiles and wraps a multi-file HTML virtual bundle, inlining local `<link rel="stylesheet">`
/// stylesheets, rewriting local `<script type="module">` and inline module imports onto Blob URLs
/// + importmap, sanitizing local SVG `<img src>`, and synthesizing safe placeholders for
/// `pending_paths`.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub fn wrap_html_sandbox_files(
    files: &[CanvasVirtualFile],
    entry_file: Option<&str>,
    theme: CanvasTheme,
    mobile_stage: bool,
    pending_paths: &[String],
) -> WrappedAppSandbox {
    match crate::app_sandbox::compile_html_bundle(files, entry_file, pending_paths, false, true) {
        Ok(compiled) => {
            let mut extra_head = String::new();
            if !compiled.extra_css.trim().is_empty() {
                extra_head.push_str("<style>");
                extra_head.push_str(&escape_style_closing_tags(&compiled.extra_css));
                extra_head.push_str("</style>");
            }
            if !compiled.virtual_modules.is_empty() || !compiled.base_imports.is_empty() {
                extra_head.push_str(&build_virtual_bootstrap_script(
                    &compiled.base_imports,
                    &compiled.virtual_modules,
                ));
            }
            WrappedAppSandbox {
                ok: true,
                html: assemble_wrapped_html_with_extra(
                    &compiled.cleaned_html,
                    theme,
                    mobile_stage,
                    &extra_head,
                    compiled.head_insert_at,
                    compiled.html_insert_at,
                ),
                error: None,
                warnings: compiled.warnings,
            }
        }
        Err((diags, warnings)) => {
            let validation = CanvasValidationResult::from_diagnostics(diags, warnings);
            let msg = validation
                .error
                .unwrap_or_else(|| "ERR_CANVAS_COMPILE: HTML 多文件编译失败".to_owned());
            WrappedAppSandbox {
                ok: false,
                html: compile_error_html_for_kind(CanvasKind::Html, theme, &msg),
                error: Some(msg),
                warnings: validation.warnings,
            }
        }
    }
}

/// Stub for `wasm32` targets where OXC is excluded from compilation.
#[cfg(target_arch = "wasm32")]
#[must_use]
pub fn wrap_html_sandbox_files(
    _files: &[CanvasVirtualFile],
    _entry_file: Option<&str>,
    theme: CanvasTheme,
    _mobile_stage: bool,
    _pending_paths: &[String],
) -> WrappedAppSandbox {
    let msg = "ERR_CANVAS_COMPILE: wasm32 目标未启用原生 OXC 编译引擎".to_owned();
    WrappedAppSandbox {
        ok: false,
        html: compile_error_html_for_kind(CanvasKind::Html, theme, &msg),
        error: Some(msg),
        warnings: Vec::new(),
    }
}

/// Wraps Mermaid diagram source into a CDN-backed HTML shell that renders with pinned Mermaid ESM
/// and emits `mermaid_svg`, `ready`, `resize`, or `runtime_error` messages.
#[must_use]
pub fn wrap_mermaid_sandbox(source: &str, theme: CanvasTheme) -> WrappedMermaidSandbox {
    let (scheme, bg, fg, err_bg, err_fg, mermaid_theme, theme_vars) = match theme {
        CanvasTheme::Light => (
            "light",
            "#ffffff",
            "#1e201f",
            "#fdf2f1",
            "#a83b32",
            "base",
            json!({
                "primaryColor": "#e3efef",
                "primaryTextColor": "#1e201f",
                "primaryBorderColor": "#2f6b70",
                "lineColor": "#5a605d",
                "secondaryColor": "#f0efe9",
                "tertiaryColor": "#f6f5f1",
                "background": "#ffffff",
                "mainBkg": "#ffffff",
                "fontFamily": "system-ui, -apple-system, Segoe UI, Roboto, sans-serif"
            }),
        ),
        CanvasTheme::Dark => (
            "dark",
            "#1f2221",
            "#ecebe6",
            "#2d1c1b",
            "#e28479",
            "dark",
            json!({
                "primaryColor": "#1d3133",
                "primaryTextColor": "#ecebe6",
                "primaryBorderColor": "#72b7bb",
                "lineColor": "#9a9e9a",
                "secondaryColor": "#262a28",
                "tertiaryColor": "#191b1a",
                "background": "#1f2221",
                "mainBkg": "#1f2221",
                "fontFamily": "system-ui, -apple-system, Segoe UI, Roboto, sans-serif"
            }),
        ),
    };

    let source_json = json_for_script_tag(source);
    let config_json = json_for_script_tag(&json!({
        "startOnLoad": false,
        "securityLevel": "strict",
        "theme": mermaid_theme,
        "themeVariables": theme_vars
    }));
    let cdn_url_json = json_for_script_tag(MERMAID_CDN_ESM_URL);
    let isolation = sandbox_storage_isolation_script();

    let html = format!(
        "<!doctype html><html lang=\"zh-CN\"><head>\
<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{CANVAS_APP_SANDBOX_CSP}\">\
{isolation}\
<style>\
html,body{{color-scheme:{scheme};background:{bg};color:{fg};margin:0;padding:16px;font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;}}\
#diagram{{display:flex;justify-content:center;align-items:flex-start;min-height:48px;overflow:auto;}}\
#diagram svg{{max-width:100%;height:auto;}}\
#error{{display:none;padding:12px;border-radius:8px;background:{err_bg};color:{err_fg};font-size:13px;white-space:pre-wrap;word-break:break-word;}}\
</style>\
</head><body>\
<div id=\"diagram\"></div><pre id=\"error\"></pre>\
<script type=\"module\">\
const source={source_json};\
const config={config_json};\
const cdnUrl={cdn_url_json};\
const cdnTimeoutMs={SANDBOX_CDN_TIMEOUT_MS};\
let settled=false;\
let watchdog=0;\
function post(o){{try{{if(window.nsh&&typeof window.nsh.postMessage==='function')window.nsh.postMessage(JSON.stringify(o));}}catch(_){{}}}}\
function clearWatchdog(){{if(watchdog){{clearTimeout(watchdog);watchdog=0;}}}}\
function fail(msg){{clearWatchdog();let text=String(msg||'Mermaid 渲染失败');if(text.length>1800)text=text.slice(0,1800);const el=document.getElementById('error');if(el){{el.textContent=text;el.style.display='block';}}post({{type:'runtime_error',message:text}});}}\
{SANDBOX_IS_CDN_ERROR_JS}\
watchdog=setTimeout(()=>{{if(settled)return;settled=true;fail('Mermaid CDN 运行时加载超时（超过 12 秒），当前可能处于弱网、离线或无法访问 cdn.jsdelivr.net，请检查网络后点击重新加载，或切换至源码视图。');}},cdnTimeoutMs);\
window.addEventListener('error',e=>fail(e&&(e.message||(e.error&&e.error.message))||'Mermaid 运行错误'));\
window.addEventListener('unhandledrejection',e=>{{const r=e&&e.reason;fail(r&&r.message?r.message:String(r||'Mermaid 异步错误'));}});\
async function run(){{\
try{{\
let mod;\
try{{\
mod=await import(cdnUrl);\
}}catch(cdnErr){{\
if(settled)return;\
settled=true;\
const detail=cdnErr&&cdnErr.message?cdnErr.message:String(cdnErr||'');\
fail('Mermaid CDN 运行时加载失败（当前可能处于弱网、离线或无法访问 cdn.jsdelivr.net）'+(detail?'：'+detail:''));\
return;\
}}\
if(settled)return;\
const lib=mod&&mod.default?mod.default:mod;\
if(!lib||typeof lib.render!=='function'){{settled=true;fail('Mermaid 运行时加载失败');return;}}\
lib.initialize(config);\
const result=await lib.render('avaloon-mermaid-diagram',source);\
if(settled)return;\
const svg=typeof result==='string'?result:(result&&typeof result.svg==='string'?result.svg:'');\
if(!svg){{settled=true;fail('Mermaid 未生成有效 SVG');return;}}\
settled=true;\
clearWatchdog();\
const host=document.getElementById('diagram');\
if(host)host.innerHTML=svg;\
post({{type:'mermaid_svg',svg}});\
post({{type:'ready'}});\
const h=Math.max(document.documentElement?document.documentElement.scrollHeight:0,document.body?document.body.scrollHeight:0);\
if(h>0)post({{type:'resize',height:h}});\
}}catch(err){{\
if(settled)return;\
settled=true;\
const detail=err&&err.message?err.message:String(err||'');\
if(isCdnLoadError(err)){{fail('Mermaid CDN 资源加载失败（当前可能处于弱网、离线或无法访问 cdn.jsdelivr.net）'+(detail?'：'+detail:''));}}\
else{{fail(detail);}}\
}}\
}}\
run();\
</script>\
</body></html>"
    );

    WrappedMermaidSandbox { html }
}
