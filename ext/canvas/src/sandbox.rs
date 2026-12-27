//! HTML and CDN-backed Mermaid WebView sandbox document builders.

use crate::types::{
    CANVAS_APP_SANDBOX_CSP, CANVAS_SANDBOX_CSP, CanvasTheme, ParsedTag, WrappedHtmlSandbox,
    WrappedMermaidSandbox, decode_html_entities, find_raw_close_tag, json_for_script_tag,
    parse_markup_tag, push_warning,
};
use serde_json::json;

const MERMAID_CDN_ESM_URL: &str =
    "https://cdn.jsdelivr.net/npm/mermaid@11.4.1/dist/mermaid.esm.min.mjs";

pub(crate) fn sandbox_monitor_bridge_script(app_mode: bool) -> String {
    let show_err_fn = if app_mode {
        "function showErr(msg){var el=document.getElementById('avalonz-error');if(el){el.textContent=trunc(msg);el.style.display='block';}}"
    } else {
        ""
    };
    let emit_err_body = if app_mode {
        "var text=trunc(msg||'运行异常');showErr(text);var now=Date.now();if(sent>=20)return;if(sent>=5&&now-lastErr<100)return;sent++;lastErr=now;var p={type:'runtime_error',message:text};"
    } else {
        "var now=Date.now();if(sent>=20)return;if(sent>=5&&now-lastErr<100)return;sent++;lastErr=now;var p={type:'runtime_error',message:trunc(msg)};"
    };
    let tail = if app_mode {
        "function applyTheme(t){var dark=t==='dark';document.documentElement.classList.toggle('dark',dark);document.documentElement.setAttribute('data-avalonz-theme',dark?'dark':'light');document.documentElement.style.colorScheme=dark?'dark':'light';}\
window.__avalonzPost=post;\
window.__avalonzEmitErr=emitErr;\
window.__avalonzReportHeight=reportHeight;\
window.__avalonzWatchResize=watchResize;\
window.addEventListener('message',function(e){var d=e&&e.data;if(typeof d==='string'){try{d=JSON.parse(d);}catch(_){return;}}if(d&&d.type==='avalonz_theme'&&(d.theme==='dark'||d.theme==='light'))applyTheme(d.theme);});"
    } else {
        "function onReady(){post({type:'ready'});watchResize();}\
if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',onReady);else onReady();\
window.addEventListener('load',reportHeight);"
    };

    format!(
        "<script>(function(){{\
var sent=0,lastErr=0,lastH=-1,resizeTimer=0;\
function post(o){{try{{if(window.nsh&&typeof window.nsh.postMessage==='function')window.nsh.postMessage(JSON.stringify(o));}}catch(_){{}}}}\
function trunc(s){{s=String(s==null?'':s);return s.length>1800?s.slice(0,1800):s;}}\
{show_err_fn}\
function emitErr(msg,line,col){{{emit_err_body}if(typeof line==='number'&&isFinite(line)&&line>0)p.line=Math.trunc(line);if(typeof col==='number'&&isFinite(col)&&col>0)p.col=Math.trunc(col);post(p);}}\
function reportHeight(){{var h=Math.max(document.documentElement?document.documentElement.scrollHeight:0,document.body?document.body.scrollHeight:0);if(h>0&&h!==lastH){{lastH=h;post({{type:'resize',height:h}});}}}}\
function watchResize(){{reportHeight();if(typeof ResizeObserver==='function'&&document.body){{try{{new ResizeObserver(function(){{if(resizeTimer)clearTimeout(resizeTimer);resizeTimer=setTimeout(reportHeight,80);}}).observe(document.body);}}catch(_){{}}}}}}\
window.addEventListener('error',function(e){{emitErr(e&&(e.message||(e.error&&e.error.message))||'Script error',e&&e.lineno,e&&e.colno);}});\
window.addEventListener('unhandledrejection',function(e){{var r=e&&e.reason;emitErr(r&&r.message?r.message:String(r||'Unhandled promise rejection'));}});\
var origErr=console&&console.error?console.error.bind(console):null;\
if(console){{console.error=function(){{try{{var parts=[];for(var i=0;i<arguments.length;i++)parts.push(typeof arguments[i]==='string'?arguments[i]:String(arguments[i]));emitErr(parts.join(' '));}}catch(_){{}}if(origErr)origErr.apply(console,arguments);}};}}\
document.addEventListener('click',function(e){{var el=e.target;while(el&&el.tagName!=='A')el=el.parentElement;if(!el)return;var href=el.getAttribute('href');if(!href||href.charAt(0)==='#')return;e.preventDefault();post({{type:'link_click',href:trunc(href)}});}},true);\
{tail}\
}})();</script>"
    )
}

fn html_sandbox_preamble(theme: CanvasTheme) -> String {
    let (scheme, bg, fg, muted, border) = match theme {
        CanvasTheme::Light => ("light", "#f6f5f1", "#1e201f", "#5a605d", "#e3e2db"),
        CanvasTheme::Dark => ("dark", "#141514", "#ecebe6", "#9a9e9a", "#2c302e"),
    };
    let bridge = sandbox_monitor_bridge_script(false);
    format!(
        "<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{CANVAS_SANDBOX_CSP}\">\
<style>:where(html,body){{color-scheme:{scheme};background:{bg};color:{fg};margin:0;padding:16px;font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;box-sizing:border-box;}}:where(*,*::before,*::after){{box-sizing:inherit;}}:where(hr){{border:0;border-top:1px solid {border};}}:where(small){{color:{muted};}}</style>\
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

fn assemble_wrapped_html(
    cleaned: &str,
    theme: CanvasTheme,
    head_insert_at: Option<usize>,
    html_insert_at: Option<usize>,
) -> String {
    let preamble = html_sandbox_preamble(theme);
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
        let theme_attr = theme.as_str();
        format!(
            "<!doctype html><html lang=\"zh-CN\" data-avalonz-theme=\"{theme_attr}\"><head>{preamble}</head><body>{cleaned}</body></html>"
        )
    }
}

/// Strips dangerous `<meta>`/`<base>` directives from `raw` HTML and wraps it with the mandatory
/// strict CSP (`connect-src 'none'`) and rate-limited `window.nsh.postMessage` monitor bridge.
#[must_use]
pub fn wrap_html_sandbox(raw: &str, theme: CanvasTheme) -> WrappedHtmlSandbox {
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
        html: assemble_wrapped_html(&cleaned, theme, head_insert_at, html_insert_at),
        warnings,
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

    let html = format!(
        "<!doctype html><html lang=\"zh-CN\"><head>\
<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{CANVAS_APP_SANDBOX_CSP}\">\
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
function post(o){{try{{if(window.nsh&&typeof window.nsh.postMessage==='function')window.nsh.postMessage(JSON.stringify(o));}}catch(_){{}}}}\
function fail(msg){{let text=String(msg||'Mermaid 渲染失败');if(text.length>1800)text=text.slice(0,1800);const el=document.getElementById('error');if(el){{el.textContent=text;el.style.display='block';}}post({{type:'runtime_error',message:text}});}}\
window.addEventListener('error',e=>fail(e&&(e.message||(e.error&&e.error.message))||'Mermaid 运行错误'));\
window.addEventListener('unhandledrejection',e=>{{const r=e&&e.reason;fail(r&&r.message?r.message:String(r||'Mermaid 异步错误'));}});\
async function run(){{\
try{{\
const mod=await import(cdnUrl);\
const lib=mod&&mod.default?mod.default:mod;\
if(!lib||typeof lib.render!=='function'){{fail('Mermaid 运行时加载失败');return;}}\
lib.initialize(config);\
const result=await lib.render('avalonz-mermaid-diagram',source);\
const svg=typeof result==='string'?result:(result&&typeof result.svg==='string'?result.svg:'');\
if(!svg){{fail('Mermaid 未生成有效 SVG');return;}}\
const host=document.getElementById('diagram');\
if(host)host.innerHTML=svg;\
post({{type:'mermaid_svg',svg}});\
post({{type:'ready'}});\
const h=Math.max(document.documentElement?document.documentElement.scrollHeight:0,document.body?document.body.scrollHeight:0);\
if(h>0)post({{type:'resize',height:h}});\
}}catch(err){{fail(err&&err.message?err.message:String(err));}}\
}}\
run();\
</script>\
</body></html>"
    );

    WrappedMermaidSandbox { html }
}
