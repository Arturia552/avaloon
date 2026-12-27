//! OXC-powered React 19 TSX/JSX and Vue 3 SFC compilation, import validation,
//! and CDN-backed WebView sandbox HTML shell builders.

use crate::types::{
    CANVAS_APP_SANDBOX_CSP, CANVAS_MAX_CONTENT_BYTES, CanvasTheme, WrappedAppSandbox,
    escape_html_text, json_for_script_tag,
};
use anyhow::{Result, bail, ensure};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

const TAILWIND_BROWSER_CDN_URL: &str = "https://cdn.jsdelivr.net/npm/@tailwindcss/browser@4";
const ALLOWED_CDN_PREFIXES: &[&str] = &["https://esm.sh/", "https://cdn.jsdelivr.net/"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppFramework {
    React,
    Vue,
}

impl AppFramework {
    const fn label(self) -> &'static str {
        match self {
            Self::React => "React",
            Self::Vue => "Vue",
        }
    }

    const fn external_query(self) -> &'static str {
        match self {
            Self::React => "react,react-dom",
            Self::Vue => "vue",
        }
    }
}

fn core_import_map(framework: AppFramework) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    match framework {
        AppFramework::React => {
            map.insert("react".to_owned(), "https://esm.sh/react@19.1.0".to_owned());
            map.insert(
                "react/".to_owned(),
                "https://esm.sh/react@19.1.0/".to_owned(),
            );
            map.insert(
                "react/jsx-runtime".to_owned(),
                "https://esm.sh/react@19.1.0/jsx-runtime".to_owned(),
            );
            map.insert(
                "react/jsx-dev-runtime".to_owned(),
                "https://esm.sh/react@19.1.0/jsx-dev-runtime".to_owned(),
            );
            map.insert(
                "react-dom".to_owned(),
                "https://esm.sh/react-dom@19.1.0".to_owned(),
            );
            map.insert(
                "react-dom/".to_owned(),
                "https://esm.sh/react-dom@19.1.0/".to_owned(),
            );
            map.insert(
                "react-dom/client".to_owned(),
                "https://esm.sh/react-dom@19.1.0/client".to_owned(),
            );
            map.insert(
                "lucide-react".to_owned(),
                "https://esm.sh/lucide-react@0.475.0?external=react".to_owned(),
            );
            map.insert(
                "recharts".to_owned(),
                "https://esm.sh/recharts@2.15.1?external=react,react-dom".to_owned(),
            );
            map.insert(
                "framer-motion".to_owned(),
                "https://esm.sh/framer-motion@12.4.7?external=react,react-dom".to_owned(),
            );
            map.insert("clsx".to_owned(), "https://esm.sh/clsx@2.1.1".to_owned());
            map.insert(
                "tailwind-merge".to_owned(),
                "https://esm.sh/tailwind-merge@3.0.1".to_owned(),
            );
        }
        AppFramework::Vue => {
            map.insert(
                "vue".to_owned(),
                "https://esm.sh/vue@3.5.13/dist/vue.esm-browser.prod.js".to_owned(),
            );
            map.insert(
                "lucide-vue-next".to_owned(),
                "https://esm.sh/lucide-vue-next@0.475.0?external=vue".to_owned(),
            );
            map.insert(
                "@vueuse/core".to_owned(),
                "https://esm.sh/@vueuse/core@12.7.0?external=vue".to_owned(),
            );
            map.insert("clsx".to_owned(), "https://esm.sh/clsx@2.1.1".to_owned());
            map.insert(
                "tailwind-merge".to_owned(),
                "https://esm.sh/tailwind-merge@3.0.1".to_owned(),
            );
        }
    }
    map
}

fn is_valid_npm_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_valid_npm_bare_specifier(spec: &str) -> bool {
    if spec.is_empty()
        || spec.len() > 214
        || spec.contains(':')
        || spec.contains('?')
        || spec.contains('#')
        || spec.contains('\\')
        || spec.contains("//")
        || spec.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let mut parts = spec.split('/');
    let Some(first) = parts.next() else {
        return false;
    };
    if let Some(scope) = first.strip_prefix('@') {
        if !is_valid_npm_segment(scope) {
            return false;
        }
        let Some(pkg) = parts.next() else {
            return false;
        };
        if !is_valid_npm_segment(pkg) {
            return false;
        }
    } else if !is_valid_npm_segment(first) {
        return false;
    }
    parts.all(is_valid_npm_segment)
}

fn validate_import_specifier(specifier: &str, line: usize, col: usize) -> Result<()> {
    let trimmed = specifier.trim();
    if trimmed.is_empty() {
        bail!("ERR_CANVAS_COMPILE: L{line}:{col}: 导入路径不能为空");
    }
    if trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
    {
        bail!(
            "ERR_CANVAS_COMPILE: L{line}:{col}: 单文件画布不支持本地相对或绝对路径导入 '{trimmed}'，请内联组件或使用 npm 包名"
        );
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") {
        if ALLOWED_CDN_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        {
            return Ok(());
        }
        bail!(
            "ERR_CANVAS_COMPILE: L{line}:{col}: 仅允许从 esm.sh 或 cdn.jsdelivr.net 导入远程模块，已拦截 '{trimmed}'"
        );
    }
    if lower.contains(':') {
        bail!(
            "ERR_CANVAS_COMPILE: L{line}:{col}: 禁止导入受限协议模块 '{trimmed}'"
        );
    }
    if !is_valid_npm_bare_specifier(trimmed) {
        bail!(
            "ERR_CANVAS_COMPILE: L{line}:{col}: 非法的 npm 模块导入路径 '{trimmed}'"
        );
    }
    Ok(())
}

fn build_import_map_json(framework: AppFramework, imports: &[String]) -> String {
    let mut map = core_import_map(framework);
    let external = framework.external_query();
    for spec in imports {
        let lower = spec.to_ascii_lowercase();
        if lower.starts_with("https://") {
            continue;
        }
        if map.contains_key(spec) {
            continue;
        }
        if framework == AppFramework::React
            && (spec.starts_with("react/") || spec.starts_with("react-dom/"))
        {
            continue;
        }
        map.insert(spec.clone(), format!("https://esm.sh/{spec}?external={external}"));
    }

    let mut entries = Map::with_capacity(map.len());
    for (k, v) in map {
        entries.insert(k, Value::String(v));
    }
    let mut root = Map::new();
    root.insert("imports".to_owned(), Value::Object(entries));
    json_for_script_tag(&Value::Object(root))
}

fn escape_style_closing_tags(css: &str) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 7 <= bytes.len() && css[i..i + 7].eq_ignore_ascii_case("</style") {
            out.push_str("<\\/");
            out.push_str(&css[i + 2..i + 7]);
            i += 7;
            continue;
        }
        let ch = css[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn app_sandbox_head(theme: CanvasTheme, import_map_json: &str, extra_css: &str) -> String {
    let dark_class = match theme {
        CanvasTheme::Light => "",
        CanvasTheme::Dark => " class=\"dark\"",
    };
    let theme_attr = theme.as_str();
    let extra_style = if extra_css.trim().is_empty() {
        String::new()
    } else {
        format!("<style>{}</style>", escape_style_closing_tags(extra_css))
    };

    format!(
        "<!doctype html><html lang=\"zh-CN\"{dark_class} data-avalonz-theme=\"{theme_attr}\"><head>\
<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{CANVAS_APP_SANDBOX_CSP}\">\
<script type=\"importmap\">{import_map_json}</script>\
<script src=\"{TAILWIND_BROWSER_CDN_URL}\"></script>\
<style type=\"text/tailwindcss\">@custom-variant dark (&:where(.dark, .dark *));</style>\
<style>\
:root{{--avalonz-bg:#f6f5f1;--avalonz-fg:#1e201f;--avalonz-err-bg:#fdf2f1;--avalonz-err-fg:#a83b32;--avalonz-err-border:#f2c9c4;color-scheme:light;}}\
html.dark{{--avalonz-bg:#141514;--avalonz-fg:#ecebe6;--avalonz-err-bg:#2d1c1b;--avalonz-err-fg:#e28479;--avalonz-err-border:#59302c;color-scheme:dark;}}\
:where(html,body){{margin:0;padding:0;min-height:100%;background:var(--avalonz-bg);color:var(--avalonz-fg);font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;box-sizing:border-box;}}\
:where(*,*::before,*::after){{box-sizing:inherit;}}\
#avalonz-error{{display:none;margin:16px;padding:12px 14px;border-radius:10px;border:1px solid var(--avalonz-err-border);background:var(--avalonz-err-bg);color:var(--avalonz-err-fg);font-size:13px;line-height:1.5;white-space:pre-wrap;word-break:break-word;}}\
</style>\
{extra_style}\
<script>(function(){{\
var sent=0,lastErr=0,lastH=-1,resizeTimer=0;\
function post(o){{try{{if(window.nsh&&typeof window.nsh.postMessage==='function')window.nsh.postMessage(JSON.stringify(o));}}catch(_){{}}}}\
function trunc(s){{s=String(s==null?'':s);return s.length>1800?s.slice(0,1800):s;}}\
function showErr(msg){{var el=document.getElementById('avalonz-error');if(el){{el.textContent=trunc(msg);el.style.display='block';}}}}\
function emitErr(msg,line,col){{var text=trunc(msg||'运行异常');showErr(text);var now=Date.now();if(sent>=20)return;if(sent>=5&&now-lastErr<100)return;sent++;lastErr=now;var p={{type:'runtime_error',message:text}};if(typeof line==='number'&&isFinite(line)&&line>0)p.line=Math.trunc(line);if(typeof col==='number'&&isFinite(col)&&col>0)p.col=Math.trunc(col);post(p);}}\
function reportHeight(){{var h=Math.max(document.documentElement?document.documentElement.scrollHeight:0,document.body?document.body.scrollHeight:0);if(h>0&&h!==lastH){{lastH=h;post({{type:'resize',height:h}});}}}}\
function applyTheme(t){{var dark=t==='dark';document.documentElement.classList.toggle('dark',dark);document.documentElement.setAttribute('data-avalonz-theme',dark?'dark':'light');document.documentElement.style.colorScheme=dark?'dark':'light';}}\
window.__avalonzPost=post;\
window.__avalonzEmitErr=emitErr;\
window.__avalonzReportHeight=reportHeight;\
window.__avalonzWatchResize=function(){{reportHeight();if(typeof ResizeObserver==='function'&&document.body){{try{{new ResizeObserver(function(){{if(resizeTimer)clearTimeout(resizeTimer);resizeTimer=setTimeout(reportHeight,80);}}).observe(document.body);}}catch(_){{}}}}}};\
window.addEventListener('error',function(e){{emitErr(e&&(e.message||(e.error&&e.error.message))||'Script error',e&&e.lineno,e&&e.colno);}});\
window.addEventListener('unhandledrejection',function(e){{var r=e&&e.reason;emitErr(r&&r.message?r.message:String(r||'Unhandled promise rejection'));}});\
var origErr=console&&console.error?console.error.bind(console):null;\
if(console){{console.error=function(){{try{{var parts=[];for(var i=0;i<arguments.length;i++)parts.push(typeof arguments[i]==='string'?arguments[i]:String(arguments[i]));emitErr(parts.join(' '));}}catch(_){{}}if(origErr)origErr.apply(console,arguments);}};}}\
document.addEventListener('click',function(e){{var el=e.target;while(el&&el.tagName!=='A')el=el.parentElement;if(!el)return;var href=el.getAttribute('href');if(!href||href.charAt(0)==='#')return;e.preventDefault();post({{type:'link_click',href:trunc(href)}});}},true);\
window.addEventListener('message',function(e){{var d=e&&e.data;if(typeof d==='string'){{try{{d=JSON.parse(d);}}catch(_){{return;}}}}if(d&&d.type==='avalonz_theme'&&(d.theme==='dark'||d.theme==='light'))applyTheme(d.theme);}});\
}})();</script></head>"
    )
}

fn compile_error_html(framework: AppFramework, theme: CanvasTheme, error: &str) -> String {
    let (scheme, bg, fg, err_bg, err_fg, border) = match theme {
        CanvasTheme::Light => ("light", "#f6f5f1", "#1e201f", "#fdf2f1", "#a83b32", "#f2c9c4"),
        CanvasTheme::Dark => ("dark", "#141514", "#ecebe6", "#2d1c1b", "#e28479", "#59302c"),
    };
    let title = format!("{} 编译失败", framework.label());
    let escaped_title = escape_html_text(&title);
    let escaped_err = escape_html_text(error);
    let err_json = json_for_script_tag(&Value::String(error.to_owned()));
    format!(
        "<!doctype html><html lang=\"zh-CN\" data-avalonz-theme=\"{theme}\"><head>\
<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{CANVAS_APP_SANDBOX_CSP}\">\
<style>html,body{{color-scheme:{scheme};background:{bg};color:{fg};margin:0;padding:16px;font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;}}.box{{padding:14px 16px;border-radius:10px;border:1px solid {border};background:{err_bg};color:{err_fg};}}h3{{margin:0 0 8px;font-size:14px;}}pre{{margin:0;font-size:12px;line-height:1.5;white-space:pre-wrap;word-break:break-word;}}</style>\
</head><body><div class=\"box\"><h3>{escaped_title}</h3><pre>{escaped_err}</pre></div>\
<script>(function(){{try{{if(window.nsh&&typeof window.nsh.postMessage==='function')window.nsh.postMessage(JSON.stringify({{type:'runtime_error',message:{err_json}}}));}}catch(_){{}}}})();</script>\
</body></html>"
    )
}

fn assemble_react_html(theme: CanvasTheme, compiled_js: &str, imports: &[String]) -> String {
    let import_map_json = build_import_map_json(AppFramework::React, imports);
    let head = app_sandbox_head(theme, &import_map_json, "");
    let code_json = json_for_script_tag(&Value::String(compiled_js.to_owned()));
    format!(
        "{head}<body><div id=\"root\"></div><pre id=\"avalonz-error\"></pre>\
<script type=\"module\">\
import React from 'react';\
import {{ createRoot }} from 'react-dom/client';\
const userCode={code_json};\
class AvalonzErrorBoundary extends React.Component {{\
constructor(props){{super(props);this.state={{error:null}};}}\
static getDerivedStateFromError(error){{return {{error}};}}\
componentDidCatch(error){{window.__avalonzEmitErr(error&&error.message?error.message:String(error||'React 渲染异常'));}}\
render(){{\
if(this.state.error){{return React.createElement('div',{{style:{{padding:'16px',color:'var(--avalonz-err-fg)',background:'var(--avalonz-err-bg)',border:'1px solid var(--avalonz-err-border)',borderRadius:'10px',margin:'16px',fontSize:'13px',whiteSpace:'pre-wrap'}}}},String(this.state.error&&this.state.error.message?this.state.error.message:this.state.error));}}\
return this.props.children;\
}}\
}}\
async function mount(){{\
let blobUrl=null;\
try{{\
blobUrl=URL.createObjectURL(new Blob([userCode],{{type:'text/javascript'}}));\
const mod=await import(blobUrl);\
URL.revokeObjectURL(blobUrl);\
blobUrl=null;\
const Comp=mod.default||mod.App||Object.values(mod).find(v=>typeof v==='function'||(v&&typeof v==='object'&&v.$$typeof));\
if(!Comp){{window.__avalonzEmitErr('React 画布缺少可渲染组件导出，请使用 export default function App()');return;}}\
const host=document.getElementById('root');\
const root=createRoot(host);\
root.render(React.createElement(AvalonzErrorBoundary,null,React.createElement(Comp)));\
window.__avalonzPost({{type:'ready'}});\
window.__avalonzWatchResize();\
}}catch(err){{\
if(blobUrl)URL.revokeObjectURL(blobUrl);\
window.__avalonzEmitErr(err&&err.message?err.message:String(err));\
}}\
}}\
mount();\
</script></body></html>"
    )
}

fn assemble_vue_html(
    theme: CanvasTheme,
    compiled_js: &str,
    template: Option<&str>,
    styles_css: &str,
    imports: &[String],
    is_async_setup: bool,
) -> String {
    let import_map_json = build_import_map_json(AppFramework::Vue, imports);
    let head = app_sandbox_head(theme, &import_map_json, styles_css);
    let code_json = json_for_script_tag(&Value::String(compiled_js.to_owned()));
    let template_json = match template {
        Some(t) => json_for_script_tag(&Value::String(t.to_owned())),
        None => "null".to_owned(),
    };
    let async_flag = if is_async_setup { "true" } else { "false" };
    format!(
        "{head}<body><div id=\"app\"></div><pre id=\"avalonz-error\"></pre>\
<script type=\"module\">\
import {{ createApp, defineComponent, h, Suspense }} from 'vue';\
const userCode={code_json};\
const sfcTemplate={template_json};\
const isAsyncSetup={async_flag};\
async function mount(){{\
let blobUrl=null;\
try{{\
blobUrl=URL.createObjectURL(new Blob([userCode],{{type:'text/javascript'}}));\
const mod=await import(blobUrl);\
URL.revokeObjectURL(blobUrl);\
blobUrl=null;\
const rawComp=mod.default||mod.App||Object.values(mod).find(v=>v&&(typeof v==='object'||typeof v==='function'));\
if(!rawComp&&!sfcTemplate){{window.__avalonzEmitErr('Vue 3 画布缺少 <template> 或默认导出组件');return;}}\
const base=typeof rawComp==='function'?{{setup:rawComp}}:Object.assign({{}},rawComp||{{}});\
if(sfcTemplate&&!base.template)base.template=sfcTemplate;\
const inner=defineComponent(base);\
const rootComp=isAsyncSetup?defineComponent({{render(){{return h(Suspense,null,{{default:()=>h(inner),fallback:()=>h('div',{{style:'padding:16px;opacity:0.7;font-size:13px'}},'加载组件中...')}});}}}}):inner;\
const app=createApp(rootComp);\
app.config.errorHandler=(err,_inst,info)=>{{const detail=err&&err.message?err.message:String(err||'Vue 渲染异常');window.__avalonzEmitErr(info?detail+' ('+info+')':detail);}};\
app.config.warnHandler=(msg,_inst,trace)=>{{if(/template compilation|failed to resolve/i.test(String(msg))){{window.__avalonzEmitErr(String(msg)+(trace?'\\n'+trace:''));}}}};\
app.mount('#app');\
window.__avalonzPost({{type:'ready'}});\
window.__avalonzWatchResize();\
}}catch(err){{\
if(blobUrl)URL.revokeObjectURL(blobUrl);\
window.__avalonzEmitErr(err&&err.message?err.message:String(err));\
}}\
}}\
mount();\
</script></body></html>"
    )
}

#[cfg(not(target_arch = "wasm32"))]
mod oxc_impl {
    use super::*;
    use crate::types::{parse_markup_tag, push_warning};
    use oxc_allocator::{Allocator, ArenaVec};
    use oxc_ast::{
        AstKind,
        ast::{
            ArrayPatternElement, BindingPattern, Declaration, Expression, ImportDeclarationSpecifier,
            Statement,
        },
    };
    use oxc_codegen::Codegen;
    use oxc_diagnostics::Diagnostics;
    use oxc_parser::Source;
    use oxc_semantic::SemanticBuilder;
    use oxc_span::{GetSpan, SourceType};
    use oxc_transformer::{JsxOptions, JsxRuntime, TransformOptions, Transformer, TypeScriptOptions};
    use std::path::Path;

    pub(super) struct CompiledReact {
        pub(super) code: String,
        pub(super) imports: Vec<String>,
        pub(super) warnings: Vec<String>,
    }

    pub(super) struct CompiledVue {
        pub(super) code: String,
        pub(super) template: Option<String>,
        pub(super) styles_css: String,
        pub(super) imports: Vec<String>,
        pub(super) warnings: Vec<String>,
        pub(super) is_async_setup: bool,
    }

    struct ScriptBlock {
        content: String,
        lang: Option<String>,
        line_offset: usize,
    }

    struct ParsedVueSfc {
        template: Option<String>,
        script: Option<ScriptBlock>,
        script_setup: Option<ScriptBlock>,
        styles_css: String,
        warnings: Vec<String>,
        has_sfc_blocks: bool,
    }

    fn offset_to_line_col(source: &str, byte_offset: usize, line_offset: usize) -> (usize, usize) {
        let clamped = byte_offset.min(source.len());
        let mut line = 1 + line_offset;
        let mut col = 1;
        for (idx, ch) in source.char_indices() {
            if idx >= clamped {
                break;
            }
            if ch == '\n' {
                line += 1;
                col = 1;
            } else if ch != '\r' {
                col += 1;
            }
        }
        (line, col)
    }

    fn format_diagnostics(
        source: &str,
        diagnostics: &Diagnostics,
        line_offset: usize,
    ) -> String {
        let mut parts = Vec::new();
        for diag in diagnostics.errors().take(3) {
            let loc = diag
                .labels
                .first()
                .map(|label| offset_to_line_col(source, label.offset() as usize, line_offset));
            let prefix = match loc {
                Some((line, col)) => format!("L{line}:{col}: "),
                None => String::new(),
            };
            parts.push(format!("{prefix}{}", diag.message));
        }
        if parts.is_empty() {
            "ERR_CANVAS_COMPILE: 语法解析失败".to_owned()
        } else {
            format!("ERR_CANVAS_COMPILE: {}", parts.join("; "))
        }
    }

    fn push_unique_string(items: &mut Vec<String>, value: String) {
        if !items.iter().any(|existing| existing == &value) {
            items.push(value);
        }
    }

    fn collect_and_validate_imports(
        source: &str,
        semantic: &oxc_semantic::Semantic<'_>,
        line_offset: usize,
    ) -> Result<Vec<String>> {
        let mut imports = Vec::new();
        for node in semantic.nodes().iter() {
            match node.kind() {
                AstKind::ImportDeclaration(decl) => {
                    if decl.import_kind.is_type() {
                        continue;
                    }
                    let all_type_specifiers = decl.specifiers.as_ref().is_some_and(|specs| {
                        !specs.is_empty()
                            && specs.iter().all(|s| match s {
                                ImportDeclarationSpecifier::ImportSpecifier(spec) => {
                                    spec.import_kind.is_type()
                                }
                                _ => false,
                            })
                    });
                    if all_type_specifiers {
                        continue;
                    }
                    let (line, col) =
                        offset_to_line_col(source, decl.source.span.start as usize, line_offset);
                    let Some(spec) = decl.source.value.as_str() else {
                        bail!("ERR_CANVAS_COMPILE: L{line}:{col}: 导入路径包含无效字符");
                    };
                    validate_import_specifier(spec, line, col)?;
                    push_unique_string(&mut imports, spec.to_owned());
                }
                AstKind::ExportFromDeclaration(decl) => {
                    if decl.export_kind.is_type() {
                        continue;
                    }
                    let all_type = !decl.specifiers.is_empty()
                        && decl.specifiers.iter().all(|s| s.export_kind.is_type());
                    if all_type {
                        continue;
                    }
                    let (line, col) =
                        offset_to_line_col(source, decl.source.span.start as usize, line_offset);
                    let Some(spec) = decl.source.value.as_str() else {
                        bail!("ERR_CANVAS_COMPILE: L{line}:{col}: 导入路径包含无效字符");
                    };
                    validate_import_specifier(spec, line, col)?;
                    push_unique_string(&mut imports, spec.to_owned());
                }
                AstKind::ExportAllDeclaration(decl) => {
                    if decl.export_kind.is_type() {
                        continue;
                    }
                    let (line, col) =
                        offset_to_line_col(source, decl.source.span.start as usize, line_offset);
                    let Some(spec) = decl.source.value.as_str() else {
                        bail!("ERR_CANVAS_COMPILE: L{line}:{col}: 导入路径包含无效字符");
                    };
                    validate_import_specifier(spec, line, col)?;
                    push_unique_string(&mut imports, spec.to_owned());
                }
                AstKind::ImportExpression(expr) => {
                    let (line, col) =
                        offset_to_line_col(source, expr.span().start as usize, line_offset);
                    match &expr.source {
                        Expression::StringLiteral(lit) => {
                            let Some(spec) = lit.value.as_str() else {
                                bail!("ERR_CANVAS_COMPILE: L{line}:{col}: 导入路径包含无效字符");
                            };
                            validate_import_specifier(spec, line, col)?;
                            push_unique_string(&mut imports, spec.to_owned());
                        }
                        _ => bail!(
                            "ERR_CANVAS_COMPILE: L{line}:{col}: 不支持动态表达式 import(...)，请使用静态 import 导入依赖"
                        ),
                    }
                }
                _ => {}
            }
        }
        Ok(imports)
    }

    fn collect_binding_pattern_names(pattern: &BindingPattern<'_>, out: &mut Vec<String>) {
        match pattern {
            BindingPattern::BindingIdentifier(ident) => {
                push_unique_string(out, ident.name.as_str().to_owned());
            }
            BindingPattern::ObjectPattern(obj) => {
                for prop in &obj.properties {
                    collect_binding_pattern_names(&prop.value, out);
                }
                if let Some(rest) = &obj.rest {
                    collect_binding_pattern_names(&rest.argument, out);
                }
            }
            BindingPattern::ArrayPattern(arr) => {
                for elem in &arr.elements {
                    match elem {
                        ArrayPatternElement::Elision(_) => {}
                        ArrayPatternElement::BindingIdentifier(ident) => {
                            push_unique_string(out, ident.name.as_str().to_owned());
                        }
                        ArrayPatternElement::ObjectPattern(obj) => {
                            for prop in &obj.properties {
                                collect_binding_pattern_names(&prop.value, out);
                            }
                            if let Some(rest) = &obj.rest {
                                collect_binding_pattern_names(&rest.argument, out);
                            }
                        }
                        ArrayPatternElement::ArrayPattern(nested) => {
                            collect_array_pattern_names(nested, out);
                        }
                        ArrayPatternElement::AssignmentPattern(assign) => {
                            collect_binding_pattern_names(&assign.left, out);
                        }
                    }
                }
                if let Some(rest) = &arr.rest {
                    collect_binding_pattern_names(&rest.argument, out);
                }
            }
            BindingPattern::AssignmentPattern(assign) => {
                collect_binding_pattern_names(&assign.left, out);
            }
        }
    }

    fn collect_array_pattern_names(
        arr: &oxc_ast::ast::ArrayPattern<'_>,
        out: &mut Vec<String>,
    ) {
        for elem in &arr.elements {
            match elem {
                ArrayPatternElement::Elision(_) => {}
                ArrayPatternElement::BindingIdentifier(ident) => {
                    push_unique_string(out, ident.name.as_str().to_owned());
                }
                ArrayPatternElement::ObjectPattern(obj) => {
                    for prop in &obj.properties {
                        collect_binding_pattern_names(&prop.value, out);
                    }
                    if let Some(rest) = &obj.rest {
                        collect_binding_pattern_names(&rest.argument, out);
                    }
                }
                ArrayPatternElement::ArrayPattern(nested) => {
                    collect_array_pattern_names(nested, out);
                }
                ArrayPatternElement::AssignmentPattern(assign) => {
                    collect_binding_pattern_names(&assign.left, out);
                }
            }
        }
        if let Some(rest) = &arr.rest {
            collect_binding_pattern_names(&rest.argument, out);
        }
    }

    fn collect_top_level_binding_names(stmts: &[Statement<'_>], out: &mut Vec<String>) {
        for stmt in stmts {
            match stmt {
                Statement::ImportDeclaration(decl) => {
                    if let Some(specifiers) = &decl.specifiers {
                        for spec in specifiers {
                            match spec {
                                ImportDeclarationSpecifier::ImportSpecifier(s) => {
                                    push_unique_string(out, s.local.name.as_str().to_owned());
                                }
                                ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                                    push_unique_string(out, s.local.name.as_str().to_owned());
                                }
                                ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => {
                                    push_unique_string(out, s.local.name.as_str().to_owned());
                                }
                            }
                        }
                    }
                }
                Statement::VariableDeclaration(var_decl) => {
                    for decl in &var_decl.declarations {
                        collect_binding_pattern_names(&decl.id, out);
                    }
                }
                Statement::FunctionDeclaration(func) => {
                    if let Some(id) = &func.id {
                        push_unique_string(out, id.name.as_str().to_owned());
                    }
                }
                Statement::ClassDeclaration(class) => {
                    if let Some(id) = &class.id {
                        push_unique_string(out, id.name.as_str().to_owned());
                    }
                }
                Statement::ExportDeclaration(export_decl) => match &export_decl.declaration {
                    Declaration::VariableDeclaration(var_decl) => {
                        for decl in &var_decl.declarations {
                            collect_binding_pattern_names(&decl.id, out);
                        }
                    }
                    Declaration::FunctionDeclaration(func) => {
                        if let Some(id) = &func.id {
                            push_unique_string(out, id.name.as_str().to_owned());
                        }
                    }
                    Declaration::ClassDeclaration(class) => {
                        if let Some(id) = &class.id {
                            push_unique_string(out, id.name.as_str().to_owned());
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    fn has_top_level_await(semantic: &oxc_semantic::Semantic<'_>) -> bool {
        for node in semantic.nodes().iter() {
            if !matches!(node.kind(), AstKind::AwaitExpression(_)) {
                continue;
            }
            let inside_nested_fn = semantic.nodes().ancestor_kinds(node.id()).any(|kind| {
                matches!(
                    kind,
                    AstKind::Function(_) | AstKind::ArrowFunctionExpression(_) | AstKind::StaticBlock(_)
                )
            });
            if !inside_nested_fn {
                return true;
            }
        }
        false
    }

    pub(super) fn compile_react(source: &str) -> Result<CompiledReact> {
        ensure!(
            source.len() <= CANVAS_MAX_CONTENT_BYTES,
            "ERR_CANVAS_COMPILE: 画布内容超过 512 KiB 上限"
        );
        ensure!(
            !source.trim().is_empty(),
            "ERR_CANVAS_COMPILE: React 画布代码不能为空"
        );

        let allocator = Allocator::default();
        let parsed = Source::from_str(source, SourceType::tsx(), &allocator).parse();
        if parsed.fatal_error || parsed.diagnostics.has_errors() {
            bail!("{}", format_diagnostics(source, &parsed.diagnostics, 0));
        }

        let mut program = parsed.program;
        let semantic_ret = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&program);
        if semantic_ret.diagnostics.has_errors() {
            bail!(
                "{}",
                format_diagnostics(source, &semantic_ret.diagnostics, 0)
            );
        }

        let imports = collect_and_validate_imports(source, &semantic_ret.semantic, 0)?;
        let scoping = semantic_ret.semantic.into_scoping();

        let options = TransformOptions {
            typescript: TypeScriptOptions::default(),
            jsx: JsxOptions {
                runtime: JsxRuntime::Automatic,
                import_source: Some("react".to_owned()),
                development: false,
                ..JsxOptions::enable()
            },
            ..TransformOptions::default()
        };

        let transform_ret = Transformer::new(&allocator, Path::new("CanvasApp.tsx"), &options)
            .build_with_scoping(scoping, &mut program);
        if transform_ret.diagnostics.has_errors() {
            bail!(
                "{}",
                format_diagnostics(source, &transform_ret.diagnostics, 0)
            );
        }

        let code = Codegen::new().build(&program).code;
        Ok(CompiledReact {
            code,
            imports,
            warnings: Vec::new(),
        })
    }

    fn count_newlines_before(source: &str, byte_offset: usize) -> usize {
        source[..byte_offset.min(source.len())]
            .bytes()
            .filter(|&b| b == b'\n')
            .count()
    }

    fn find_nested_template_close(raw: &str, content_start: usize) -> Option<(usize, usize)> {
        let bytes = raw.as_bytes();
        let mut i = content_start;
        let mut depth = 1usize;

        while i < bytes.len() {
            if bytes[i] != b'<' {
                i = raw[i..].find('<').map_or(bytes.len(), |off| i + off);
                continue;
            }
            if raw[i..].starts_with("<!--") {
                i = raw[i + 4..]
                    .find("-->")
                    .map_or(bytes.len(), |off| i + 4 + off + 3);
                continue;
            }
            if let Some(tag) = parse_markup_tag(raw, i) {
                if tag.name.eq_ignore_ascii_case("template") {
                    if tag.closing {
                        depth -= 1;
                        if depth == 0 {
                            return Some((i, tag.end));
                        }
                    } else if !tag.self_closing {
                        depth += 1;
                    }
                }
                i = tag.end;
                continue;
            }
            i += 1;
        }
        None
    }

    fn find_raw_block_close(raw: &str, start: usize, close_tag: &str) -> Option<(usize, usize)> {
        let bytes = raw.as_bytes();
        let needle_len = close_tag.len();
        let mut i = start;
        while i + needle_len <= bytes.len() {
            if bytes[i] == b'<'
                && bytes.get(i + 1) == Some(&b'/')
                && raw[i..i + needle_len].eq_ignore_ascii_case(close_tag)
            {
                let after = bytes.get(i + needle_len).copied();
                if after.is_none_or(|b| b == b'>' || b.is_ascii_whitespace()) {
                    let close_end = raw[i..].find('>')? + i + 1;
                    return Some((i, close_end));
                }
            }
            i += 1;
        }
        None
    }

    fn split_vue_sfc(raw: &str) -> Result<ParsedVueSfc> {
        let bytes = raw.as_bytes();
        let mut template: Option<String> = None;
        let mut script: Option<ScriptBlock> = None;
        let mut script_setup: Option<ScriptBlock> = None;
        let mut styles_css = String::new();
        let mut warnings = Vec::new();
        let mut has_sfc_blocks = false;
        let mut i = 0;

        while i < bytes.len() {
            if bytes[i] != b'<' {
                i = raw[i..].find('<').map_or(bytes.len(), |off| i + off);
                continue;
            }
            if raw[i..].starts_with("<!--") {
                i = raw[i + 4..]
                    .find("-->")
                    .map_or(bytes.len(), |off| i + 4 + off + 3);
                continue;
            }
            let Some(tag) = parse_markup_tag(raw, i) else {
                i += 1;
                continue;
            };
            let lower = tag.name.to_ascii_lowercase();
            let tag_line = count_newlines_before(raw, i) + 1;
            i = tag.end;
            if tag.closing || tag.self_closing {
                continue;
            }

            if lower == "template" {
                has_sfc_blocks = true;
                let Some((close_start, close_end)) = find_nested_template_close(raw, i) else {
                    bail!("ERR_CANVAS_COMPILE: L{tag_line}:1: Vue SFC 中 <template> 标签未闭合");
                };
                if template.is_some() {
                    push_warning(&mut warnings, "Vue SFC 存在多个 <template> 块，仅使用最后一个");
                }
                template = Some(raw[i..close_start].trim().to_owned());
                i = close_end;
            } else if lower == "script" {
                has_sfc_blocks = true;
                let Some((close_start, close_end)) = find_raw_block_close(raw, i, "</script")
                else {
                    bail!("ERR_CANVAS_COMPILE: L{tag_line}:1: Vue SFC 中 <script> 标签未闭合");
                };
                let is_setup = tag
                    .attrs
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("setup"));
                let lang = tag
                    .attrs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("lang"))
                    .and_then(|(_, v)| *v)
                    .map(|v| v.trim().to_ascii_lowercase());
                let block = ScriptBlock {
                    content: raw[i..close_start].to_owned(),
                    lang,
                    line_offset: count_newlines_before(raw, i),
                };
                if is_setup {
                    script_setup = Some(block);
                } else {
                    script = Some(block);
                }
                i = close_end;
            } else if lower == "style" {
                has_sfc_blocks = true;
                let Some((close_start, close_end)) = find_raw_block_close(raw, i, "</style") else {
                    bail!("ERR_CANVAS_COMPILE: L{tag_line}:1: Vue SFC 中 <style> 标签未闭合");
                };
                let lang = tag
                    .attrs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("lang"))
                    .and_then(|(_, v)| *v)
                    .map(|v| v.trim().to_ascii_lowercase());
                if let Some(style_lang) = lang.as_deref()
                    && style_lang != "css"
                {
                    push_warning(
                        &mut warnings,
                        format!("Vue SFC <style lang=\"{style_lang}\"> 暂不预编译，已按原生 CSS 注入"),
                    );
                }
                let css = raw[i..close_start].trim();
                if !css.is_empty() {
                    if !styles_css.is_empty() {
                        styles_css.push('\n');
                    }
                    styles_css.push_str(css);
                }
                i = close_end;
            }
        }

        Ok(ParsedVueSfc {
            template,
            script,
            script_setup,
            styles_css,
            warnings,
            has_sfc_blocks,
        })
    }

    fn vue_source_type(lang: Option<&str>) -> (SourceType, &'static str, bool) {
        match lang.unwrap_or("ts") {
            "tsx" => (SourceType::tsx(), "CanvasVue.tsx", true),
            "jsx" => (SourceType::jsx(), "CanvasVue.jsx", true),
            "js" | "mjs" => (SourceType::mjs(), "CanvasVue.mjs", false),
            _ => (SourceType::ts(), "CanvasVue.ts", false),
        }
    }

    fn vue_transform_options(enable_jsx: bool) -> TransformOptions {
        TransformOptions {
            typescript: TypeScriptOptions::default(),
            jsx: if enable_jsx {
                JsxOptions::enable()
            } else {
                JsxOptions::disable()
            },
            ..TransformOptions::default()
        }
    }

    fn compile_vue_plain_script(block: &ScriptBlock) -> Result<(String, Vec<String>)> {
        let (source_type, virtual_path, enable_jsx) = vue_source_type(block.lang.as_deref());
        let allocator = Allocator::default();
        let parsed = Source::from_str(&block.content, source_type, &allocator).parse();
        if parsed.fatal_error || parsed.diagnostics.has_errors() {
            bail!(
                "{}",
                format_diagnostics(&block.content, &parsed.diagnostics, block.line_offset)
            );
        }

        let mut program = parsed.program;
        let semantic_ret = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&program);
        if semantic_ret.diagnostics.has_errors() {
            bail!(
                "{}",
                format_diagnostics(&block.content, &semantic_ret.diagnostics, block.line_offset)
            );
        }

        let imports =
            collect_and_validate_imports(&block.content, &semantic_ret.semantic, block.line_offset)?;
        let scoping = semantic_ret.semantic.into_scoping();
        let options = vue_transform_options(enable_jsx);
        let transform_ret = Transformer::new(&allocator, Path::new(virtual_path), &options)
            .build_with_scoping(scoping, &mut program);
        if transform_ret.diagnostics.has_errors() {
            bail!(
                "{}",
                format_diagnostics(
                    &block.content,
                    &transform_ret.diagnostics,
                    block.line_offset
                )
            );
        }

        let code = Codegen::new().build(&program).code;
        Ok((code, imports))
    }

    fn compile_vue_script_setup(
        block: &ScriptBlock,
        companion_js: Option<&str>,
    ) -> Result<(String, Vec<String>, bool)> {
        let (source_type, virtual_path, enable_jsx) = vue_source_type(block.lang.as_deref());
        let allocator = Allocator::default();
        let parsed = Source::from_str(&block.content, source_type, &allocator).parse();
        if parsed.fatal_error || parsed.diagnostics.has_errors() {
            bail!(
                "{}",
                format_diagnostics(&block.content, &parsed.diagnostics, block.line_offset)
            );
        }

        let mut program = parsed.program;
        let semantic_ret = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&program);
        if semantic_ret.diagnostics.has_errors() {
            bail!(
                "{}",
                format_diagnostics(&block.content, &semantic_ret.diagnostics, block.line_offset)
            );
        }

        let imports =
            collect_and_validate_imports(&block.content, &semantic_ret.semantic, block.line_offset)?;
        let is_async = has_top_level_await(&semantic_ret.semantic);
        let scoping = semantic_ret.semantic.into_scoping();
        let options = vue_transform_options(enable_jsx);
        let transform_ret = Transformer::new(&allocator, Path::new(virtual_path), &options)
            .build_with_scoping(scoping, &mut program);
        if transform_ret.diagnostics.has_errors() {
            bail!(
                "{}",
                format_diagnostics(
                    &block.content,
                    &transform_ret.diagnostics,
                    block.line_offset
                )
            );
        }

        let mut exposed_bindings = Vec::new();
        collect_top_level_binding_names(&program.body, &mut exposed_bindings);

        let alloc_ref = &allocator;
        let all_stmts = std::mem::replace(&mut program.body, ArenaVec::new_in(&alloc_ref));
        let mut import_stmts = ArenaVec::new_in(&alloc_ref);
        let mut body_stmts = ArenaVec::new_in(&alloc_ref);
        for stmt in all_stmts {
            match stmt {
                Statement::ImportDeclaration(_) => import_stmts.push(stmt),
                Statement::ExportDefaultDeclaration(decl) => {
                    let (line, col) =
                        offset_to_line_col(&block.content, decl.span.start as usize, block.line_offset);
                    bail!(
                        "ERR_CANVAS_COMPILE: L{line}:{col}: <script setup> 中不能使用 export default"
                    );
                }
                Statement::ExportNamedDeclaration(_)
                | Statement::ExportFromDeclaration(_)
                | Statement::ExportAllDeclaration(_) => {
                    let (line, col) =
                        offset_to_line_col(&block.content, stmt.span().start as usize, block.line_offset);
                    bail!(
                        "ERR_CANVAS_COMPILE: L{line}:{col}: <script setup> 中不支持 export 导出语句，顶层变量与函数会自动暴露给模板"
                    );
                }
                Statement::ExportDeclaration(export_decl) => {
                    body_stmts.push(Statement::from(export_decl.unbox().declaration));
                }
                other => body_stmts.push(other),
            }
        }

        program.body = import_stmts;
        let imports_js = Codegen::new().build(&program).code;
        program.body = body_stmts;
        let body_js = Codegen::new().build(&program).code;

        let uses_define_model = body_js.contains("defineModel");
        let model_import = if uses_define_model {
            "import { ref as __avalonzRef } from 'vue';\n"
        } else {
            ""
        };
        let define_model_shim = if uses_define_model {
            "const defineModel = (a, b) => { const opts = typeof a === 'string' ? b : a; return __avalonzRef(opts && typeof opts === 'object' && 'default' in opts ? (typeof opts.default === 'function' ? opts.default() : opts.default) : undefined); };\n"
        } else {
            ""
        };
        let companion_block = companion_js.unwrap_or("");
        let async_kw = if is_async { "async " } else { "" };
        let returns = exposed_bindings.join(", ");

        let wrapped = format!(
            "{imports_js}{model_import}{companion_block}\
const defineProps = (p) => (typeof p === 'function' ? {{}} : (p && !Array.isArray(p) ? Object.fromEntries(Object.entries(p).map(([k, v]) => [k, v && typeof v === 'object' && 'default' in v ? (typeof v.default === 'function' ? v.default() : v.default) : undefined])) : {{}}));\n\
const withDefaults = (props, defaults) => Object.assign({{}}, defaults, props);\n\
const defineEmits = () => () => {{}};\n\
const defineExpose = () => {{}};\n\
const defineOptions = () => {{}};\n\
const defineSlots = () => ({{}});\n\
{define_model_shim}\
export default {{\n\
  {async_kw}setup() {{\n\
{body_js}\n\
    return {{ {returns} }};\n\
  }}\n\
}};\n"
        );

        Ok((wrapped, imports, is_async))
    }

    pub(super) fn compile_vue(source: &str) -> Result<CompiledVue> {
        ensure!(
            source.len() <= CANVAS_MAX_CONTENT_BYTES,
            "ERR_CANVAS_COMPILE: 画布内容超过 512 KiB 上限"
        );
        ensure!(
            !source.trim().is_empty(),
            "ERR_CANVAS_COMPILE: Vue 3 画布代码不能为空"
        );

        let mut sfc = split_vue_sfc(source)?;
        if !sfc.has_sfc_blocks {
            let block = ScriptBlock {
                content: source.to_owned(),
                lang: Some("ts".to_owned()),
                line_offset: 0,
            };
            let (code, imports) = compile_vue_plain_script(&block)?;
            return Ok(CompiledVue {
                code,
                template: None,
                styles_css: String::new(),
                imports,
                warnings: sfc.warnings,
                is_async_setup: false,
            });
        }

        let mut all_imports = Vec::new();
        let (code, is_async_setup) = match (&sfc.script_setup, &sfc.script) {
            (Some(setup_block), Some(plain_block)) => {
                let (plain_js, plain_imports) = compile_vue_plain_script(plain_block)?;
                for spec in plain_imports {
                    push_unique_string(&mut all_imports, spec);
                }
                if plain_js.contains("export default") {
                    push_warning(
                        &mut sfc.warnings,
                        "同时存在 <script> 与 <script setup> 且前者含 export default，已优先采用 <script setup>",
                    );
                }
                let companion = (!plain_js.contains("export default")).then_some(plain_js.as_str());
                let (wrapped, setup_imports, is_async) =
                    compile_vue_script_setup(setup_block, companion)?;
                for spec in setup_imports {
                    push_unique_string(&mut all_imports, spec);
                }
                (wrapped, is_async)
            }
            (Some(setup_block), None) => {
                let (wrapped, setup_imports, is_async) =
                    compile_vue_script_setup(setup_block, None)?;
                all_imports = setup_imports;
                (wrapped, is_async)
            }
            (None, Some(plain_block)) => {
                let (plain_js, plain_imports) = compile_vue_plain_script(plain_block)?;
                all_imports = plain_imports;
                (plain_js, false)
            }
            (None, None) => {
                if sfc.template.as_deref().is_none_or(|t| t.trim().is_empty()) {
                    bail!("ERR_CANVAS_COMPILE: Vue SFC 缺少有效的 <template> 或 <script> 内容");
                }
                ("export default {};\n".to_owned(), false)
            }
        };

        Ok(CompiledVue {
            code,
            template: sfc.template,
            styles_css: sfc.styles_css,
            imports: all_imports,
            warnings: sfc.warnings,
            is_async_setup,
        })
    }
}

/// Validates a React TSX/JSX canvas source using OXC syntax, semantic, transform, and import checks.
///
/// # Errors
/// Returns an `ERR_CANVAS_COMPILE:`-prefixed error describing syntax, transform, or import
/// violations with 1-based line and column numbers.
#[cfg(not(target_arch = "wasm32"))]
pub fn validate_react_canvas(source: &str) -> Result<Vec<String>> {
    Ok(oxc_impl::compile_react(source)?.warnings)
}

/// Validates a Vue 3 SFC or JS/TS canvas source using OXC syntax, semantic, transform, and import checks.
///
/// # Errors
/// Returns an `ERR_CANVAS_COMPILE:`-prefixed error describing SFC block, syntax, transform, or
/// import violations with 1-based line and column numbers.
#[cfg(not(target_arch = "wasm32"))]
pub fn validate_vue_canvas(source: &str) -> Result<Vec<String>> {
    Ok(oxc_impl::compile_vue(source)?.warnings)
}

/// Compiles React 19 TSX/JSX source via OXC and wraps it in a CDN-backed WebView sandbox document.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub fn wrap_react_sandbox(source: &str, theme: CanvasTheme) -> WrappedAppSandbox {
    match oxc_impl::compile_react(source) {
        Ok(compiled) => WrappedAppSandbox {
            ok: true,
            html: assemble_react_html(theme, &compiled.code, &compiled.imports),
            error: None,
            warnings: compiled.warnings,
        },
        Err(err) => {
            let msg = err.to_string();
            WrappedAppSandbox {
                ok: false,
                html: compile_error_html(AppFramework::React, theme, &msg),
                error: Some(msg),
                warnings: Vec::new(),
            }
        }
    }
}

/// Compiles Vue 3 SFC or JS/TS source via OXC and wraps it in a CDN-backed WebView sandbox document.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub fn wrap_vue_sandbox(source: &str, theme: CanvasTheme) -> WrappedAppSandbox {
    match oxc_impl::compile_vue(source) {
        Ok(compiled) => WrappedAppSandbox {
            ok: true,
            html: assemble_vue_html(
                theme,
                &compiled.code,
                compiled.template.as_deref(),
                &compiled.styles_css,
                &compiled.imports,
                compiled.is_async_setup,
            ),
            error: None,
            warnings: compiled.warnings,
        },
        Err(err) => {
            let msg = err.to_string();
            WrappedAppSandbox {
                ok: false,
                html: compile_error_html(AppFramework::Vue, theme, &msg),
                error: Some(msg),
                warnings: Vec::new(),
            }
        }
    }
}

/// Stub for `wasm32` targets where OXC is excluded from compilation.
///
/// # Errors
/// Always returns an error indicating OXC compilation is unavailable on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn validate_react_canvas(source: &str) -> Result<Vec<String>> {
    ensure!(
        source.len() <= CANVAS_MAX_CONTENT_BYTES,
        "ERR_CANVAS_COMPILE: 画布内容超过 512 KiB 上限"
    );
    bail!("ERR_CANVAS_COMPILE: wasm32 目标未启用原生 OXC 编译引擎")
}

/// Stub for `wasm32` targets where OXC is excluded from compilation.
///
/// # Errors
/// Always returns an error indicating OXC compilation is unavailable on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn validate_vue_canvas(source: &str) -> Result<Vec<String>> {
    ensure!(
        source.len() <= CANVAS_MAX_CONTENT_BYTES,
        "ERR_CANVAS_COMPILE: 画布内容超过 512 KiB 上限"
    );
    bail!("ERR_CANVAS_COMPILE: wasm32 目标未启用原生 OXC 编译引擎")
}

/// Stub for `wasm32` targets where OXC is excluded from compilation.
#[cfg(target_arch = "wasm32")]
#[must_use]
pub fn wrap_react_sandbox(_source: &str, theme: CanvasTheme) -> WrappedAppSandbox {
    let msg = "ERR_CANVAS_COMPILE: wasm32 目标未启用原生 OXC 编译引擎".to_owned();
    WrappedAppSandbox {
        ok: false,
        html: compile_error_html(AppFramework::React, theme, &msg),
        error: Some(msg),
        warnings: Vec::new(),
    }
}

/// Stub for `wasm32` targets where OXC is excluded from compilation.
#[cfg(target_arch = "wasm32")]
#[must_use]
pub fn wrap_vue_sandbox(_source: &str, theme: CanvasTheme) -> WrappedAppSandbox {
    let msg = "ERR_CANVAS_COMPILE: wasm32 目标未启用原生 OXC 编译引擎".to_owned();
    WrappedAppSandbox {
        ok: false,
        html: compile_error_html(AppFramework::Vue, theme, &msg),
        error: Some(msg),
        warnings: Vec::new(),
    }
}
