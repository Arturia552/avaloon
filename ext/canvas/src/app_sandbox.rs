//! OXC-powered React 19 TSX/JSX and Vue 3 SFC compilation, import validation,
//! and CDN-backed WebView sandbox HTML shell builders.

use crate::sandbox::{
    BridgeSandboxKind, SANDBOX_CDN_TIMEOUT_MS, SANDBOX_IS_CDN_ERROR_JS,
    sandbox_monitor_bridge_script, sandbox_storage_isolation_script,
};
use crate::svg::sanitize_svg;
use crate::types::{
    CANVAS_APP_SANDBOX_CSP, CANVAS_MAX_BUNDLE_BYTES, CANVAS_MAX_CONTENT_BYTES,
    CANVAS_MAX_FILES_PER_CANVAS, CanvasDiagnostic, CanvasKind, CanvasTheme,
    CanvasValidationResult, CanvasVirtualFile, WrappedAppSandbox, decode_html_entities,
    escape_html_text, json_for_script_tag, normalize_canvas_virtual_path,
    virtual_path_extension_lower,
};
use anyhow::{Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

pub(crate) const VIRTUAL_MODULE_PREFIX: &str = "@avaloon-virtual/";
const VUE_SFC_SCRIPT_INTERNAL_PREFIX: &str = "__sfc_script__:";
const REACT_EXT_PRIORITY: &[&str] = &["tsx", "ts", "jsx", "js", "mjs", "json", "css", "svg"];
const VUE_EXT_PRIORITY: &[&str] = &["vue", "ts", "tsx", "js", "jsx", "mjs", "json", "css", "svg"];
const HTML_EXT_PRIORITY: &[&str] = &["ts", "js", "mjs", "tsx", "jsx", "json", "css", "svg"];

const TAILWIND_BROWSER_CDN_URL: &str = "https://cdn.jsdelivr.net/npm/@tailwindcss/browser@4";
const ALLOWED_CDN_PREFIXES: &[&str] = &["https://esm.sh/", "https://cdn.jsdelivr.net/"];
const APP_FORMAT_IMPORT_ERR_JS: &str = r#"function formatImportErr(stage,err){const detail=err&&err.message?err.message:String(err||'');if(isCdnLoadError(err)){return stage+'失败（当前可能处于弱网、离线或 CDN 不可达，无法访问 esm.sh / cdn.jsdelivr.net）'+(detail?'：'+detail:'');}return detail||(stage+'失败');}"#;

const REACT_CORE_IMPORTS: &[(&str, &str)] = &[
    ("react", "https://esm.sh/react@19.1.0"),
    ("react/", "https://esm.sh/react@19.1.0/"),
    ("react/jsx-runtime", "https://esm.sh/react@19.1.0/jsx-runtime"),
    (
        "react/jsx-dev-runtime",
        "https://esm.sh/react@19.1.0/jsx-dev-runtime",
    ),
    ("react-dom", "https://esm.sh/react-dom@19.1.0"),
    ("react-dom/", "https://esm.sh/react-dom@19.1.0/"),
    ("react-dom/client", "https://esm.sh/react-dom@19.1.0/client"),
    (
        "lucide-react",
        "https://esm.sh/lucide-react@0.475.0?external=react",
    ),
    (
        "recharts",
        "https://esm.sh/recharts@2.15.1?external=react,react-dom",
    ),
    (
        "framer-motion",
        "https://esm.sh/framer-motion@12.4.7?external=react,react-dom",
    ),
    ("clsx", "https://esm.sh/clsx@2.1.1"),
    ("tailwind-merge", "https://esm.sh/tailwind-merge@3.0.1"),
];

const VUE_CORE_IMPORTS: &[(&str, &str)] = &[
    (
        "vue",
        "https://esm.sh/vue@3.5.13/dist/vue.esm-browser.prod.js",
    ),
    (
        "lucide-vue-next",
        "https://esm.sh/lucide-vue-next@0.475.0?external=vue",
    ),
    (
        "@vueuse/core",
        "https://esm.sh/@vueuse/core@12.7.0?external=vue",
    ),
    ("clsx", "https://esm.sh/clsx@2.1.1"),
    ("tailwind-merge", "https://esm.sh/tailwind-merge@3.0.1"),
];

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

    const fn bridge_kind(self) -> BridgeSandboxKind {
        match self {
            Self::React => BridgeSandboxKind::React,
            Self::Vue => BridgeSandboxKind::Vue,
        }
    }
}

fn core_import_map(framework: AppFramework) -> BTreeMap<String, String> {
    let entries = match framework {
        AppFramework::React => REACT_CORE_IMPORTS,
        AppFramework::Vue => VUE_CORE_IMPORTS,
    };
    entries
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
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

fn is_local_relative_specifier(trimmed: &str) -> bool {
    trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed == "."
        || trimmed == ".."
}

fn check_external_import_specifier(trimmed: &str) -> std::result::Result<(), String> {
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") {
        if ALLOWED_CDN_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        {
            return Ok(());
        }
        return Err(format!(
            "仅允许从 esm.sh 或 cdn.jsdelivr.net 导入远程模块，已拦截 '{trimmed}'"
        ));
    }
    if lower.contains(':') {
        return Err(format!("禁止导入受限协议模块 '{trimmed}'"));
    }
    if !is_valid_npm_bare_specifier(trimmed) {
        return Err(format!("非法的 npm 模块导入路径 '{trimmed}'"));
    }
    Ok(())
}

fn check_import_specifier(specifier: &str) -> std::result::Result<(), String> {
    let trimmed = specifier.trim();
    if trimmed.is_empty() {
        return Err("导入路径不能为空".to_owned());
    }
    if is_local_relative_specifier(trimmed)
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
    {
        return Err(format!(
            "单文件画布不支持本地相对或绝对路径导入 '{trimmed}'，请内联组件或使用 npm 包名"
        ));
    }
    check_external_import_specifier(trimmed)
}

fn build_import_map_entries(
    framework: Option<AppFramework>,
    imports: &[String],
) -> BTreeMap<String, String> {
    let mut map = match framework {
        Some(fw) => core_import_map(fw),
        None => BTreeMap::new(),
    };
    let external = framework.map(AppFramework::external_query);
    for spec in imports {
        if spec.len() >= 8 && spec.as_bytes()[..8].eq_ignore_ascii_case(b"https://") {
            continue;
        }
        if map.contains_key(spec) {
            continue;
        }
        if map
            .keys()
            .any(|k| k.ends_with('/') && spec.starts_with(k.as_str()))
        {
            continue;
        }
        let target = match external {
            Some(ext) => format!("https://esm.sh/{spec}?external={ext}"),
            None => format!("https://esm.sh/{spec}"),
        };
        map.insert(spec.clone(), target);
    }
    map
}

fn build_import_map_json(framework: AppFramework, imports: &[String]) -> String {
    let map = build_import_map_entries(Some(framework), imports);
    json_for_script_tag(&json!({ "imports": map }))
}

pub(crate) fn escape_style_closing_tags(css: &str) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 7 <= bytes.len() && bytes[i..i + 7].eq_ignore_ascii_case(b"</style") {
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

pub(crate) fn escape_script_closing_tags(js: &str) -> String {
    let bytes = js.as_bytes();
    let mut out = String::with_capacity(js.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 8 <= bytes.len() && bytes[i..i + 8].eq_ignore_ascii_case(b"</script") {
            out.push_str("<\\/");
            out.push_str(&js[i + 2..i + 8]);
            i += 8;
            continue;
        }
        let ch = js[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn build_virtual_bootstrap_script(
    base_imports: &BTreeMap<String, String>,
    virtual_modules: &BTreeMap<String, String>,
) -> String {
    let imports_json = json_for_script_tag(base_imports);
    let modules_json = json_for_script_tag(virtual_modules);
    let prefix_json = json_for_script_tag(VIRTUAL_MODULE_PREFIX);
    format!(
        "<script>(function(){{try{{\
const baseImports={imports_json};\
const virtualModules={modules_json};\
const prefix={prefix_json};\
const urls=[];\
for(const [path,code] of Object.entries(virtualModules)){{\
const url=URL.createObjectURL(new Blob([code],{{type:'text/javascript'}}));\
urls.push(url);\
baseImports[prefix+path]=url;\
}}\
const mapEl=document.createElement('script');\
mapEl.type='importmap';\
mapEl.textContent=JSON.stringify({{imports:baseImports}});\
(document.head||document.documentElement).appendChild(mapEl);\
window.addEventListener('pagehide',function(){{for(const u of urls){{try{{URL.revokeObjectURL(u);}}catch(_){{}}}}}});\
}}catch(err){{\
window.__avaloonVirtualBootError=String(err&&err.message?err.message:err||'虚拟模块映射初始化失败');\
}}}})();</script>"
    )
}

fn app_sandbox_head_inner(
    framework: AppFramework,
    theme: CanvasTheme,
    import_map_block: &str,
    extra_css: &str,
) -> String {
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
    let isolation = sandbox_storage_isolation_script();
    let bridge = sandbox_monitor_bridge_script(framework.bridge_kind(), theme);

    format!(
        "<!doctype html><html lang=\"zh-CN\"{dark_class} data-avaloon-theme=\"{theme_attr}\"><head>\
<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{CANVAS_APP_SANDBOX_CSP}\">\
{isolation}\
{bridge}\
{import_map_block}\
<script async src=\"{TAILWIND_BROWSER_CDN_URL}\" onerror=\"if(!window.__avaloonCdnFatal&&window.__avaloonEmitErr)window.__avaloonEmitErr('Tailwind CSS CDN 脚本加载失败（当前可能处于弱网、离线或无法访问 cdn.jsdelivr.net），页面样式可能无法完整显示')\"></script>\
<style type=\"text/tailwindcss\">@custom-variant dark (&:where(.dark, .dark *));</style>\
<style>\
:root{{--avaloon-bg:#f6f5f1;--avaloon-fg:#1e201f;--avaloon-err-bg:#fdf2f1;--avaloon-err-fg:#a83b32;--avaloon-err-border:#f2c9c4;color-scheme:light;}}\
html.dark{{--avaloon-bg:#141514;--avaloon-fg:#ecebe6;--avaloon-err-bg:#2d1c1b;--avaloon-err-fg:#e28479;--avaloon-err-border:#59302c;color-scheme:dark;}}\
:where(html,body){{margin:0;padding:0;min-height:100%;background:var(--avaloon-bg);color:var(--avaloon-fg);font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;box-sizing:border-box;}}\
:where(*,*::before,*::after){{box-sizing:inherit;}}\
#avaloon-error{{display:none;margin:16px;padding:12px 14px;border-radius:10px;border:1px solid var(--avaloon-err-border);background:var(--avaloon-err-bg);color:var(--avaloon-err-fg);font-size:13px;line-height:1.5;white-space:pre-wrap;word-break:break-word;}}\
</style>\
{extra_style}\
</head>"
    )
}

fn app_sandbox_head(
    framework: AppFramework,
    theme: CanvasTheme,
    import_map_json: &str,
    extra_css: &str,
) -> String {
    let import_map_block = format!("<script type=\"importmap\">{import_map_json}</script>");
    app_sandbox_head_inner(framework, theme, &import_map_block, extra_css)
}

pub(crate) fn compile_error_html_for_label(label: &str, theme: CanvasTheme, error: &str) -> String {
    let (scheme, bg, fg, err_bg, err_fg, border) = match theme {
        CanvasTheme::Light => ("light", "#f6f5f1", "#1e201f", "#fdf2f1", "#a83b32", "#f2c9c4"),
        CanvasTheme::Dark => ("dark", "#141514", "#ecebe6", "#2d1c1b", "#e28479", "#59302c"),
    };
    let title = format!("{label} 编译失败");
    let escaped_title = escape_html_text(&title);
    let escaped_err = escape_html_text(error);
    let err_json = json_for_script_tag(error);
    format!(
        "<!doctype html><html lang=\"zh-CN\" data-avaloon-theme=\"{theme}\"><head>\
<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{CANVAS_APP_SANDBOX_CSP}\">\
<style>html,body{{color-scheme:{scheme};background:{bg};color:{fg};margin:0;padding:16px;font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;}}.box{{padding:14px 16px;border-radius:10px;border:1px solid {border};background:{err_bg};color:{err_fg};}}h3{{margin:0 0 8px;font-size:14px;}}pre{{margin:0;font-size:12px;line-height:1.5;white-space:pre-wrap;word-break:break-word;}}</style>\
</head><body><div class=\"box\"><h3>{escaped_title}</h3><pre>{escaped_err}</pre></div>\
<script>(function(){{try{{if(window.nsh&&typeof window.nsh.postMessage==='function')window.nsh.postMessage(JSON.stringify({{type:'runtime_error',message:{err_json}}}));}}catch(_){{}}}})();</script>\
</body></html>"
    )
}

pub(crate) fn compile_error_html_for_kind(
    kind: CanvasKind,
    theme: CanvasTheme,
    error: &str,
) -> String {
    let label = match kind {
        CanvasKind::React => "React",
        CanvasKind::Vue => "Vue",
        CanvasKind::Html => "HTML",
        _ => "Canvas",
    };
    compile_error_html_for_label(label, theme, error)
}

fn compile_error_html(framework: AppFramework, theme: CanvasTheme, error: &str) -> String {
    compile_error_html_for_label(framework.label(), theme, error)
}

#[allow(clippy::too_many_arguments)]
fn assemble_app_html(
    framework: AppFramework,
    theme: CanvasTheme,
    root_id: &str,
    extra_css: &str,
    extra_vars: &str,
    compiled_js: &str,
    imports: &[String],
    mount_body: &str,
) -> String {
    let label = framework.label();
    let import_map_json = build_import_map_json(framework, imports);
    let head = app_sandbox_head(framework, theme, &import_map_json, extra_css);
    let code_json = json_for_script_tag(compiled_js);
    format!(
        "{head}<body><div id=\"{root_id}\"></div><pre id=\"avaloon-error\"></pre>\
<script type=\"module\">\
const cdnTimeoutMs={SANDBOX_CDN_TIMEOUT_MS};\
const userCode={code_json};\
{extra_vars}\
let settled=false;\
let watchdog=0;\
function clearWatchdog(){{if(watchdog){{clearTimeout(watchdog);watchdog=0;}}}}\
{SANDBOX_IS_CDN_ERROR_JS}\
{APP_FORMAT_IMPORT_ERR_JS}\
function failFatal(msg,cdnFatal){{clearWatchdog();if(settled)return;settled=true;if(cdnFatal)window.__avaloonCdnFatal=true;window.__avaloonEmitErr(msg);}}\
async function loadRuntime(loader){{try{{return await loader();}}catch(cdnErr){{const detail=cdnErr&&cdnErr.message?cdnErr.message:String(cdnErr||'');failFatal('{label} CDN 运行时加载失败（当前可能处于弱网、离线或无法访问 esm.sh）'+(detail?'：'+detail:''),true);return undefined;}}}}\
async function loadUserMod(){{const url=URL.createObjectURL(new Blob([userCode],{{type:'text/javascript'}}));try{{return await import(url);}}catch(modErr){{failFatal(formatImportErr('{label} 组件模块或 CDN 依赖动态导入',modErr),isCdnLoadError(modErr));return undefined;}}finally{{URL.revokeObjectURL(url);}}}}\
watchdog=setTimeout(()=>{{failFatal('{label} CDN 依赖加载超时（超过 12 秒），当前可能处于弱网、离线或无法访问 esm.sh / cdn.jsdelivr.net，请检查网络后点击重新加载，或切换至源码视图。',true);}},cdnTimeoutMs);\
async function mount(){{\
try{{\
{mount_body}\
}}catch(err){{\
failFatal(formatImportErr('{label} 画布加载',err),false);\
}}\
}}\
mount();\
</script></body></html>"
    )
}

const REACT_MOUNT_BODY: &str = "\
const rt=await loadRuntime(()=>Promise.all([import('react'),import('react-dom/client')]));\
if(settled)return;\
const [reactMod,reactDomMod]=rt||[];\
const React=reactMod&&(reactMod.default||reactMod);\
const createRoot=reactDomMod&&reactDomMod.createRoot;\
if(!React||typeof React.Component!=='function'||typeof createRoot!=='function'){\
failFatal('React CDN 运行时模块不完整（当前可能处于弱网或 CDN 响应异常）',true);\
return;\
}\
class AvaloonErrorBoundary extends React.Component {\
constructor(props){super(props);this.state={error:null};}\
static getDerivedStateFromError(error){return {error};}\
componentDidCatch(error){window.__avaloonEmitErr(error&&error.message?error.message:String(error||'React 渲染异常'));}\
render(){\
if(this.state.error){return React.createElement('div',{style:{padding:'16px',color:'var(--avaloon-err-fg)',background:'var(--avaloon-err-bg)',border:'1px solid var(--avaloon-err-border)',borderRadius:'10px',margin:'16px',fontSize:'13px',whiteSpace:'pre-wrap'}},String(this.state.error&&this.state.error.message?this.state.error.message:this.state.error));}\
return this.props.children;\
}\
}\
const mod=await loadUserMod();\
clearWatchdog();\
if(settled)return;\
const Comp=mod.default||mod.App||Object.values(mod).find(v=>typeof v==='function'||(v&&typeof v==='object'&&v.$$typeof));\
if(!Comp){failFatal('React 画布缺少可渲染组件导出，请使用 export default function App()',false);return;}\
const host=document.getElementById('root');\
const root=createRoot(host);\
root.render(React.createElement(AvaloonErrorBoundary,null,React.createElement(Comp)));\
window.__avaloonPost({type:'ready'});\
settled=true;\
window.__avaloonWatchResize();";

const VUE_MOUNT_BODY: &str = "\
const vueMod=await loadRuntime(()=>import('vue'));\
if(settled)return;\
const {createApp,defineComponent,h,Suspense}=vueMod||{};\
if(typeof createApp!=='function'||typeof defineComponent!=='function'){\
failFatal('Vue CDN 运行时模块不完整（当前可能处于弱网或 CDN 响应异常）',true);\
return;\
}\
const mod=await loadUserMod();\
clearWatchdog();\
if(settled)return;\
const rawComp=mod.default||mod.App||Object.values(mod).find(v=>v&&(typeof v==='object'||typeof v==='function'));\
if(!rawComp&&!sfcTemplate){failFatal('Vue 3 画布缺少 <template> 或默认导出组件',false);return;}\
const base=typeof rawComp==='function'?{setup:rawComp}:Object.assign({},rawComp||{});\
if(sfcTemplate&&!base.template)base.template=sfcTemplate;\
const inner=defineComponent(base);\
const rootComp=isAsyncSetup?defineComponent({render(){return h(Suspense,null,{default:()=>h(inner),fallback:()=>h('div',{style:'padding:16px;opacity:0.7;font-size:13px'},'加载组件中...')});}}):inner;\
const app=createApp(rootComp);\
app.config.errorHandler=(err,_inst,info)=>{const detail=err&&err.message?err.message:String(err||'Vue 渲染异常');window.__avaloonEmitErr(info?detail+' ('+info+')':detail);};\
app.config.warnHandler=(msg,_inst,trace)=>{if(/template compilation|failed to resolve/i.test(String(msg))){window.__avaloonEmitErr(String(msg)+(trace?'\\n'+trace:''));}};\
app.mount('#app');\
window.__avaloonPost({type:'ready'});\
settled=true;\
window.__avaloonWatchResize();";

#[allow(clippy::too_many_arguments)]
fn assemble_app_bundle_html(
    framework: AppFramework,
    theme: CanvasTheme,
    root_id: &str,
    extra_css: &str,
    extra_vars: &str,
    entry_path: &str,
    virtual_modules: &BTreeMap<String, String>,
    external_imports: &[String],
    mount_body: &str,
) -> String {
    let label = framework.label();
    let base_imports = build_import_map_entries(Some(framework), external_imports);
    let bootstrap_script = build_virtual_bootstrap_script(&base_imports, virtual_modules);
    let head = app_sandbox_head_inner(framework, theme, &bootstrap_script, extra_css);
    let entry_spec_json = json_for_script_tag(&format!("{VIRTUAL_MODULE_PREFIX}{entry_path}"));
    format!(
        "{head}<body><div id=\"{root_id}\"></div><pre id=\"avaloon-error\"></pre>\
<script type=\"module\">\
const cdnTimeoutMs={SANDBOX_CDN_TIMEOUT_MS};\
const entrySpecifier={entry_spec_json};\
{extra_vars}\
let settled=false;\
let watchdog=0;\
function clearWatchdog(){{if(watchdog){{clearTimeout(watchdog);watchdog=0;}}}}\
{SANDBOX_IS_CDN_ERROR_JS}\
{APP_FORMAT_IMPORT_ERR_JS}\
function failFatal(msg,cdnFatal){{clearWatchdog();if(settled)return;settled=true;if(cdnFatal)window.__avaloonCdnFatal=true;window.__avaloonEmitErr(msg);}}\
async function loadRuntime(loader){{try{{return await loader();}}catch(cdnErr){{const detail=cdnErr&&cdnErr.message?cdnErr.message:String(cdnErr||'');failFatal('{label} CDN 运行时加载失败（当前可能处于弱网、离线或无法访问 esm.sh）'+(detail?'：'+detail:''),true);return undefined;}}}}\
async function loadUserMod(){{if(window.__avaloonVirtualBootError){{failFatal('{label} 虚拟模块映射初始化失败：'+window.__avaloonVirtualBootError,false);return undefined;}}try{{return await import(entrySpecifier);}}catch(modErr){{failFatal(formatImportErr('{label} 组件模块或 CDN 依赖动态导入',modErr),isCdnLoadError(modErr));return undefined;}}}}\
watchdog=setTimeout(()=>{{failFatal('{label} CDN 依赖加载超时（超过 12 秒），当前可能处于弱网、离线或无法访问 esm.sh / cdn.jsdelivr.net，请检查网络后点击重新加载，或切换至源码视图。',true);}},cdnTimeoutMs);\
async function mount(){{\
try{{\
{mount_body}\
}}catch(err){{\
failFatal(formatImportErr('{label} 画布加载',err),false);\
}}\
}}\
mount();\
</script></body></html>"
    )
}

fn assemble_react_html(theme: CanvasTheme, compiled_js: &str, imports: &[String]) -> String {
    assemble_app_html(
        AppFramework::React,
        theme,
        "root",
        "",
        "",
        compiled_js,
        imports,
        REACT_MOUNT_BODY,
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
    let template_json = match template {
        Some(t) => json_for_script_tag(t),
        None => "null".to_owned(),
    };
    let async_flag = if is_async_setup { "true" } else { "false" };
    let extra_vars = format!("const sfcTemplate={template_json};const isAsyncSetup={async_flag};");
    assemble_app_html(
        AppFramework::Vue,
        theme,
        "app",
        styles_css,
        &extra_vars,
        compiled_js,
        imports,
        VUE_MOUNT_BODY,
    )
}

fn assemble_react_bundle_html(
    theme: CanvasTheme,
    entry_path: &str,
    virtual_modules: &BTreeMap<String, String>,
    styles_css: &str,
    external_imports: &[String],
) -> String {
    assemble_app_bundle_html(
        AppFramework::React,
        theme,
        "root",
        styles_css,
        "",
        entry_path,
        virtual_modules,
        external_imports,
        REACT_MOUNT_BODY,
    )
}

fn assemble_vue_bundle_html(
    theme: CanvasTheme,
    entry_path: &str,
    virtual_modules: &BTreeMap<String, String>,
    styles_css: &str,
    external_imports: &[String],
    is_async_setup: bool,
) -> String {
    let async_flag = if is_async_setup { "true" } else { "false" };
    let extra_vars = format!("const sfcTemplate=null;const isAsyncSetup={async_flag};");
    assemble_app_bundle_html(
        AppFramework::Vue,
        theme,
        "app",
        styles_css,
        &extra_vars,
        entry_path,
        virtual_modules,
        external_imports,
        VUE_MOUNT_BODY,
    )
}

#[cfg(not(target_arch = "wasm32"))]
mod oxc_impl {
    use super::*;
    use crate::types::{find_raw_close_tag, parse_markup_tag, push_warning};
    use oxc_allocator::{Allocator, ArenaVec};
    use oxc_ast::{
        AstKind,
        ast::{
            ArrayExpressionElement, ArrayPattern, ArrayPatternElement, BindingPattern, Declaration,
            Expression, ImportDeclarationSpecifier, ObjectPattern, ObjectPropertyKind, Program,
            PropertyKey, Statement, TSSignature, TSType, TSTypeName,
        },
    };
    use oxc_codegen::Codegen;
    use oxc_diagnostics::Diagnostics;
    use oxc_parser::Source;
    use oxc_semantic::{NodeId, Semantic, SemanticBuilder};
    use oxc_span::{GetSpan, SourceType, Span};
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

    struct ScriptBlock<'a> {
        content: &'a str,
        lang: Option<String>,
        line_offset: usize,
    }

    struct ParsedVueSfc<'a> {
        template: Option<&'a str>,
        script: Option<ScriptBlock<'a>>,
        script_setup: Option<ScriptBlock<'a>>,
        styles_css: String,
        warnings: Vec<String>,
        has_sfc_blocks: bool,
    }

    struct TransformedModule<'a> {
        program: Program<'a>,
        imports: Vec<String>,
        is_async_setup: bool,
        uses_define_model: bool,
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
        collect: bool,
    ) -> Result<Vec<String>> {
        let mut imports = Vec::new();
        let mut record_import = |span_start: u32, raw: Option<&str>| -> Result<()> {
            let Some(spec) = raw else {
                let (line, col) = offset_to_line_col(source, span_start as usize, line_offset);
                bail!("ERR_CANVAS_COMPILE: L{line}:{col}: 导入路径包含无效字符");
            };
            if let Err(msg) = check_import_specifier(spec) {
                let (line, col) = offset_to_line_col(source, span_start as usize, line_offset);
                bail!("ERR_CANVAS_COMPILE: L{line}:{col}: {msg}");
            }
            if collect {
                push_unique_string(&mut imports, spec.to_owned());
            }
            Ok(())
        };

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
                    record_import(decl.source.span.start, decl.source.value.as_str())?;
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
                    record_import(decl.source.span.start, decl.source.value.as_str())?;
                }
                AstKind::ExportAllDeclaration(decl) => {
                    if decl.export_kind.is_type() {
                        continue;
                    }
                    record_import(decl.source.span.start, decl.source.value.as_str())?;
                }
                AstKind::ImportExpression(expr) => match &expr.source {
                    Expression::StringLiteral(lit) => {
                        record_import(expr.span().start, lit.value.as_str())?;
                    }
                    _ => {
                        let (line, col) =
                            offset_to_line_col(source, expr.span().start as usize, line_offset);
                        bail!(
                            "ERR_CANVAS_COMPILE: L{line}:{col}: 不支持动态表达式 import(...)，请使用静态 import 导入依赖"
                        );
                    }
                },
                _ => {}
            }
        }
        Ok(imports)
    }

    fn collect_object_pattern_names(obj: &ObjectPattern<'_>, out: &mut Vec<String>) {
        for prop in &obj.properties {
            collect_binding_pattern_names(&prop.value, out);
        }
        if let Some(rest) = &obj.rest {
            collect_binding_pattern_names(&rest.argument, out);
        }
    }

    fn collect_array_pattern_names(arr: &ArrayPattern<'_>, out: &mut Vec<String>) {
        for elem in &arr.elements {
            match elem {
                ArrayPatternElement::Elision(_) => {}
                ArrayPatternElement::BindingIdentifier(ident) => {
                    push_unique_string(out, ident.name.as_str().to_owned());
                }
                ArrayPatternElement::ObjectPattern(obj) => {
                    collect_object_pattern_names(obj, out);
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

    fn collect_binding_pattern_names(pattern: &BindingPattern<'_>, out: &mut Vec<String>) {
        match pattern {
            BindingPattern::BindingIdentifier(ident) => {
                push_unique_string(out, ident.name.as_str().to_owned());
            }
            BindingPattern::ObjectPattern(obj) => {
                collect_object_pattern_names(obj, out);
            }
            BindingPattern::ArrayPattern(arr) => {
                collect_array_pattern_names(arr, out);
            }
            BindingPattern::AssignmentPattern(assign) => {
                collect_binding_pattern_names(&assign.left, out);
            }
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

    fn is_wrapped_by_with_defaults(
        semantic: &Semantic<'_>,
        call_node_id: NodeId,
        call_span: Span,
    ) -> bool {
        for kind in semantic.nodes().ancestor_kinds(call_node_id) {
            match kind {
                AstKind::ParenthesizedExpression(_)
                | AstKind::TSAsExpression(_)
                | AstKind::TSSatisfiesExpression(_)
                | AstKind::TSNonNullExpression(_)
                | AstKind::TSTypeAssertion(_) => continue,
                AstKind::CallExpression(parent_call) => {
                    let is_with_defaults = matches!(
                        parent_call.callee.without_parentheses(),
                        Expression::Identifier(id) if id.name == "withDefaults"
                    );
                    if !is_with_defaults || parent_call.arguments.len() < 2 {
                        return false;
                    }
                    return parent_call.arguments.first().is_some_and(|arg| {
                        let arg_span = arg.span();
                        arg_span.start <= call_span.start && call_span.end <= arg_span.end
                    });
                }
                _ => return false,
            }
        }
        false
    }

    fn validate_and_analyze_script_setup(
        source: &str,
        semantic: &Semantic<'_>,
        line_offset: usize,
        analyze_setup: bool,
    ) -> Result<(bool, bool)> {
        let mut is_async = false;
        let mut uses_define_model = false;
        for node in semantic.nodes().iter() {
            match node.kind() {
                AstKind::CallExpression(call) => {
                    let is_define_props = matches!(
                        call.callee.without_parentheses(),
                        Expression::Identifier(id) if id.name == "defineProps"
                    );
                    if is_define_props
                        && call.type_arguments.is_some()
                        && call.arguments.is_empty()
                        && !is_wrapped_by_with_defaults(semantic, node.id(), call.span)
                    {
                        let (line, col) =
                            offset_to_line_col(source, call.span.start as usize, line_offset);
                        bail!(
                            "ERR_CANVAS_COMPILE: L{line}:{col}: 当前沙箱不支持无 withDefaults 的纯泛型 defineProps<...>()，请改用运行时对象/数组声明或配合 withDefaults(defineProps<...>(), {{ ... }})"
                        );
                    }
                }
                AstKind::AwaitExpression(_) if analyze_setup && !is_async => {
                    let inside_nested_fn = semantic.nodes().ancestor_kinds(node.id()).any(|kind| {
                        matches!(
                            kind,
                            AstKind::Function(_)
                                | AstKind::ArrowFunctionExpression(_)
                                | AstKind::StaticBlock(_)
                        )
                    });
                    if !inside_nested_fn {
                        is_async = true;
                    }
                }
                AstKind::IdentifierReference(id)
                    if analyze_setup && !uses_define_model && id.name == "defineModel" =>
                {
                    uses_define_model = true;
                }
                _ => {}
            }
        }
        Ok((is_async, uses_define_model))
    }

    fn has_default_export(stmts: &[Statement<'_>]) -> bool {
        stmts.iter().any(|stmt| match stmt {
            Statement::ExportDefaultDeclaration(_) => true,
            Statement::ExportNamedDeclaration(decl) => decl
                .specifiers
                .iter()
                .any(|s| s.exported.name() == "default"),
            Statement::ExportFromDeclaration(decl) => decl
                .specifiers
                .iter()
                .any(|s| s.exported.name() == "default"),
            _ => false,
        })
    }

    fn parse_and_transform_module<'a>(
        allocator: &'a Allocator,
        source: &'a str,
        source_type: SourceType,
        virtual_path: &str,
        line_offset: usize,
        options: &TransformOptions,
        is_script_setup: bool,
        collect_imports: bool,
    ) -> Result<TransformedModule<'a>> {
        let parsed = Source::from_str(source, source_type, allocator).parse();
        if parsed.fatal_error || parsed.diagnostics.has_errors() {
            bail!("{}", format_diagnostics(source, &parsed.diagnostics, line_offset));
        }

        let mut program = parsed.program;
        let semantic_ret = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&program);
        if semantic_ret.diagnostics.has_errors() {
            bail!(
                "{}",
                format_diagnostics(source, &semantic_ret.diagnostics, line_offset)
            );
        }

        let imports =
            collect_and_validate_imports(source, &semantic_ret.semantic, line_offset, collect_imports)?;
        let (is_async_setup, uses_define_model) = if is_script_setup {
            validate_and_analyze_script_setup(
                source,
                &semantic_ret.semantic,
                line_offset,
                collect_imports,
            )?
        } else {
            (false, false)
        };
        let scoping = semantic_ret.semantic.into_scoping();

        let transform_ret = Transformer::new(allocator, Path::new(virtual_path), options)
            .build_with_scoping(scoping, &mut program);
        if transform_ret.diagnostics.has_errors() {
            bail!(
                "{}",
                format_diagnostics(source, &transform_ret.diagnostics, line_offset)
            );
        }

        Ok(TransformedModule {
            program,
            imports,
            is_async_setup,
            uses_define_model,
        })
    }

    pub(super) fn compile_react(source: &str, emit_code: bool) -> Result<CompiledReact> {
        ensure!(
            source.len() <= CANVAS_MAX_CONTENT_BYTES,
            "ERR_CANVAS_COMPILE: 画布内容超过 512 KiB 上限"
        );
        ensure!(
            !source.trim().is_empty(),
            "ERR_CANVAS_COMPILE: React 画布代码不能为空"
        );

        let allocator = Allocator::default();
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

        let transformed = parse_and_transform_module(
            &allocator,
            source,
            SourceType::tsx(),
            "CanvasApp.tsx",
            0,
            &options,
            false,
            emit_code,
        )?;
        ensure!(
            has_default_export(&transformed.program.body),
            "ERR_CANVAS_COMPILE: React 画布缺少默认导出，请使用 export default 导出组件"
        );
        let code = if emit_code {
            Codegen::new().build(&transformed.program).code
        } else {
            String::new()
        };
        Ok(CompiledReact {
            code,
            imports: transformed.imports,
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

    fn split_vue_sfc(raw: &str) -> Result<ParsedVueSfc<'_>> {
        let bytes = raw.as_bytes();
        let mut template: Option<&str> = None;
        let mut script: Option<ScriptBlock<'_>> = None;
        let mut script_setup: Option<ScriptBlock<'_>> = None;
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
            let tag_start = i;
            i = tag.end;
            if tag.closing || tag.self_closing {
                continue;
            }

            if tag.name.eq_ignore_ascii_case("template") {
                has_sfc_blocks = true;
                let Some((close_start, close_end)) = find_nested_template_close(raw, i) else {
                    let tag_line = count_newlines_before(raw, tag_start) + 1;
                    bail!("ERR_CANVAS_COMPILE: L{tag_line}:1: Vue SFC 中 <template> 标签未闭合");
                };
                if template.is_some() {
                    push_warning(&mut warnings, "Vue SFC 存在多个 <template> 块，仅使用最后一个");
                }
                template = Some(raw[i..close_start].trim());
                i = close_end;
            } else if tag.name.eq_ignore_ascii_case("script") {
                has_sfc_blocks = true;
                let Some((close_start, close_end)) = find_raw_close_tag(raw, i, b"</script")
                else {
                    let tag_line = count_newlines_before(raw, tag_start) + 1;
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
                    content: &raw[i..close_start],
                    lang,
                    line_offset: count_newlines_before(raw, i),
                };
                if is_setup {
                    script_setup = Some(block);
                } else {
                    script = Some(block);
                }
                i = close_end;
            } else if tag.name.eq_ignore_ascii_case("style") {
                has_sfc_blocks = true;
                let Some((close_start, close_end)) = find_raw_close_tag(raw, i, b"</style") else {
                    let tag_line = count_newlines_before(raw, tag_start) + 1;
                    bail!("ERR_CANVAS_COMPILE: L{tag_line}:1: Vue SFC 中 <style> 标签未闭合");
                };
                let is_scoped = tag
                    .attrs
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("scoped"));
                if is_scoped {
                    push_warning(
                        &mut warnings,
                        "Vue SFC <style scoped> 在当前沙箱中不会隔离样式作用域，已按全局 CSS 注入",
                    );
                }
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

    fn compile_vue_plain_script(
        block: &ScriptBlock<'_>,
        emit_code: bool,
    ) -> Result<(String, Vec<String>, bool)> {
        let (source_type, virtual_path, enable_jsx) = vue_source_type(block.lang.as_deref());
        let allocator = Allocator::default();
        let options = vue_transform_options(enable_jsx);
        let transformed = parse_and_transform_module(
            &allocator,
            block.content,
            source_type,
            virtual_path,
            block.line_offset,
            &options,
            false,
            emit_code,
        )?;
        let default_export = has_default_export(&transformed.program.body);
        let code = if emit_code {
            Codegen::new().build(&transformed.program).code
        } else {
            String::new()
        };
        Ok((code, transformed.imports, default_export))
    }

    fn validate_script_setup_exports(
        stmts: &[Statement<'_>],
        source: &str,
        line_offset: usize,
    ) -> Result<()> {
        for stmt in stmts {
            match stmt {
                Statement::ExportDefaultDeclaration(decl) => {
                    let (line, col) =
                        offset_to_line_col(source, decl.span.start as usize, line_offset);
                    bail!(
                        "ERR_CANVAS_COMPILE: L{line}:{col}: <script setup> 中不能使用 export default"
                    );
                }
                Statement::ExportNamedDeclaration(_)
                | Statement::ExportFromDeclaration(_)
                | Statement::ExportAllDeclaration(_) => {
                    let (line, col) =
                        offset_to_line_col(source, stmt.span().start as usize, line_offset);
                    bail!(
                        "ERR_CANVAS_COMPILE: L{line}:{col}: <script setup> 中不支持 export 导出语句，顶层变量与函数会自动暴露给模板"
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn compile_vue_script_setup(
        block: &ScriptBlock<'_>,
        companion_js: Option<&str>,
        emit_code: bool,
    ) -> Result<(String, Vec<String>, bool)> {
        let (source_type, virtual_path, enable_jsx) = vue_source_type(block.lang.as_deref());
        let allocator = Allocator::default();
        let options = vue_transform_options(enable_jsx);
        let TransformedModule {
            mut program,
            imports,
            is_async_setup,
            uses_define_model,
        } = parse_and_transform_module(
            &allocator,
            block.content,
            source_type,
            virtual_path,
            block.line_offset,
            &options,
            true,
            emit_code,
        )?;

        validate_script_setup_exports(&program.body, block.content, block.line_offset)?;
        if !emit_code {
            return Ok((String::new(), imports, false));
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

        let model_import = if uses_define_model {
            "import { ref as __avaloonRef } from 'vue';\n"
        } else {
            ""
        };
        let define_model_shim = if uses_define_model {
            "const defineModel = (a, b) => { const opts = typeof a === 'string' ? b : a; return __avaloonRef(opts && typeof opts === 'object' && 'default' in opts ? (typeof opts.default === 'function' ? opts.default() : opts.default) : undefined); };\n"
        } else {
            ""
        };
        let companion_block = companion_js.unwrap_or("");
        let async_kw = if is_async_setup { "async " } else { "" };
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

        Ok((wrapped, imports, is_async_setup))
    }

    pub(super) fn compile_vue(source: &str, emit_code: bool) -> Result<CompiledVue> {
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
                content: source,
                lang: Some("ts".to_owned()),
                line_offset: 0,
            };
            let (code, imports, _) = compile_vue_plain_script(&block, emit_code)?;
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
                let (plain_js, plain_imports, plain_has_default) =
                    compile_vue_plain_script(plain_block, emit_code)?;
                for spec in plain_imports {
                    push_unique_string(&mut all_imports, spec);
                }
                if plain_has_default {
                    push_warning(
                        &mut sfc.warnings,
                        "同时存在 <script> 与 <script setup> 且前者含 export default，已优先采用 <script setup>",
                    );
                }
                let companion = (!plain_has_default).then_some(plain_js.as_str());
                let (wrapped, setup_imports, is_async) =
                    compile_vue_script_setup(setup_block, companion, emit_code)?;
                for spec in setup_imports {
                    push_unique_string(&mut all_imports, spec);
                }
                (wrapped, is_async)
            }
            (Some(setup_block), None) => {
                let (wrapped, setup_imports, is_async) =
                    compile_vue_script_setup(setup_block, None, emit_code)?;
                all_imports = setup_imports;
                (wrapped, is_async)
            }
            (None, Some(plain_block)) => {
                let (plain_js, plain_imports, _) =
                    compile_vue_plain_script(plain_block, emit_code)?;
                all_imports = plain_imports;
                (plain_js, false)
            }
            (None, None) => {
                if sfc.template.is_none_or(|t| t.trim().is_empty()) {
                    bail!("ERR_CANVAS_COMPILE: Vue SFC 缺少有效的 <template> 或 <script> 内容");
                }
                let code = if emit_code {
                    "export default {};\n".to_owned()
                } else {
                    String::new()
                };
                (code, false)
            }
        };

        Ok(CompiledVue {
            code,
            template: emit_code.then(|| sfc.template.map(str::to_owned)).flatten(),
            styles_css: sfc.styles_css,
            imports: all_imports,
            warnings: sfc.warnings,
            is_async_setup,
        })
    }
    pub(super) struct CompiledAppBundle {
        pub(super) entry_path: String,
        pub(super) virtual_modules: BTreeMap<String, String>,
        pub(super) styles_css: String,
        pub(super) external_imports: Vec<String>,
        pub(super) warnings: Vec<String>,
        pub(super) entry_is_async_setup: bool,
    }

    pub(crate) struct CompiledHtmlBundle {
        pub(crate) cleaned_html: String,
        pub(crate) head_insert_at: Option<usize>,
        pub(crate) html_insert_at: Option<usize>,
        pub(crate) extra_css: String,
        pub(crate) base_imports: BTreeMap<String, String>,
        pub(crate) virtual_modules: BTreeMap<String, String>,
        pub(crate) warnings: Vec<String>,
    }

    #[derive(Debug, Default)]
    struct PendingModuleDemand {
        needs_default: bool,
        default_pascal_case: bool,
        named_exports: BTreeSet<String>,
    }

    struct PreparedBundle<'a> {
        entry_path: String,
        file_map: BTreeMap<String, &'a CanvasVirtualFile>,
        pending_set: BTreeSet<String>,
        warnings: Vec<String>,
    }

    enum LocalImportMode<'a> {
        SyntaxOnly {
            from_path: &'a str,
        },
        Resolve {
            from_path: &'a str,
            file_map: &'a BTreeMap<String, &'a CanvasVirtualFile>,
            pending_set: &'a BTreeSet<String>,
            ext_priority: &'static [&'static str],
        },
    }

    struct CollectedImports {
        external_imports: Vec<String>,
        local_rewrites: BTreeMap<String, String>,
    }

    fn is_valid_js_export_ident(name: &str) -> bool {
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
            return false;
        }
        if !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$') {
            return false;
        }
        !matches!(
            name,
            "arguments"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "eval"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "function"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "let"
                | "new"
                | "null"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "static"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typeof"
                | "var"
                | "void"
                | "while"
                | "with"
                | "yield"
        )
    }

    fn is_pascal_case_ident(name: &str) -> bool {
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        first.is_ascii_uppercase() && chars.any(|ch| ch.is_ascii_lowercase())
    }

    fn is_all_caps_ident(name: &str) -> bool {
        !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
            && name.chars().any(|ch| ch.is_ascii_uppercase())
    }

    fn is_hook_ident(name: &str) -> bool {
        name.strip_prefix("use")
            .and_then(|rest| rest.chars().next())
            .is_some_and(|ch| ch.is_ascii_uppercase())
    }

    fn parse_diagnostic_from_oxc(
        file_path: Option<&str>,
        source: &str,
        diagnostics: &Diagnostics,
        line_offset: usize,
    ) -> Vec<CanvasDiagnostic> {
        let mut out = Vec::new();
        for diag in diagnostics.errors().take(3) {
            let loc = diag
                .labels
                .first()
                .map(|label| offset_to_line_col(source, label.offset() as usize, line_offset));
            out.push(CanvasDiagnostic {
                file_path: file_path.map(str::to_owned),
                line: loc.map(|(l, _)| l),
                column: loc.map(|(_, c)| c),
                message: diag.message.to_string(),
            });
        }
        if out.is_empty() {
            out.push(CanvasDiagnostic {
                file_path: file_path.map(str::to_owned),
                line: None,
                column: None,
                message: "语法解析失败".to_owned(),
            });
        }
        out
    }

    fn single_diagnostic(
        file_path: Option<&str>,
        line: Option<usize>,
        column: Option<usize>,
        message: impl Into<String>,
    ) -> CanvasDiagnostic {
        CanvasDiagnostic {
            file_path: file_path.map(str::to_owned),
            line,
            column,
            message: message.into(),
        }
    }

    fn check_local_relative_syntax(
        from_path: &str,
        specifier: &str,
    ) -> std::result::Result<String, String> {
        if specifier.is_empty() {
            return Err("本地相对导入路径不能为空".to_owned());
        }
        if specifier.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
            return Err(format!("本地相对导入路径包含空白或控制字符 '{specifier}'"));
        }
        if specifier.contains('\\') || specifier.contains('?') || specifier.contains('#') {
            return Err(format!(
                "本地相对导入路径 '{specifier}' 不支持反斜杠、查询参数或哈希后缀"
            ));
        }
        if specifier.starts_with('/') {
            return Err(format!(
                "仅支持相对路径导入，禁止以 '/' 开头的路径 '{specifier}'"
            ));
        }

        let mut stack: Vec<&str> = match from_path.rsplit_once('/') {
            Some((dir, _)) => dir.split('/').filter(|s| !s.is_empty()).collect(),
            None => Vec::new(),
        };

        for seg in specifier.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                if stack.pop().is_none() {
                    return Err(format!("本地相对导入 '{specifier}' 超出了画布根目录"));
                }
                continue;
            }
            if seg.contains([':', '*', '?', '"', '<', '>', '|']) || seg.ends_with('.') {
                return Err(format!("本地相对导入路径包含非法字符 '{specifier}'"));
            }
            stack.push(seg);
        }

        let joined = stack.join("/");
        if joined.is_empty() {
            return Err(format!("本地相对导入 '{specifier}' 指向空路径"));
        }
        Ok(joined)
    }

    fn resolve_relative_virtual_path(
        from_path: &str,
        specifier: &str,
        file_map: &BTreeMap<String, &CanvasVirtualFile>,
        pending_set: &BTreeSet<String>,
        ext_priority: &[&str],
    ) -> std::result::Result<String, String> {
        let base = check_local_relative_syntax(from_path, specifier)?;
        let exists_exact = |cand: &str| file_map.contains_key(cand) || pending_set.contains(cand);

        if exists_exact(&base) {
            return Ok(base);
        }

        if let Some(stem) = base.strip_suffix(".js") {
            for ext in ["ts", "tsx", "jsx"] {
                let cand = format!("{stem}.{ext}");
                if exists_exact(&cand) {
                    return Ok(cand);
                }
            }
        } else if let Some(stem) = base.strip_suffix(".jsx") {
            let cand = format!("{stem}.tsx");
            if exists_exact(&cand) {
                return Ok(cand);
            }
        } else if let Some(stem) = base.strip_suffix(".mjs") {
            let cand = format!("{stem}.ts");
            if exists_exact(&cand) {
                return Ok(cand);
            }
        }

        if !specifier.ends_with('/') {
            for ext in ext_priority {
                let cand = format!("{base}.{ext}");
                if file_map.contains_key(&cand) {
                    return Ok(cand);
                }
            }
            for ext in ext_priority {
                let cand = format!("{base}.{ext}");
                if pending_set.contains(&cand) {
                    return Ok(cand);
                }
            }
        }

        for ext in ext_priority {
            let cand = format!("{base}/index.{ext}");
            if file_map.contains_key(&cand) {
                return Ok(cand);
            }
        }
        for ext in ext_priority {
            let cand = format!("{base}/index.{ext}");
            if pending_set.contains(&cand) {
                return Ok(cand);
            }
        }

        let lower_base = base.to_ascii_lowercase();
        let all_candidates = file_map.keys().chain(pending_set.iter());
        for existing_path in all_candidates {
            let lower_existing = existing_path.to_ascii_lowercase();
            if lower_existing == lower_base
                || ext_priority
                    .iter()
                    .any(|ext| lower_existing == format!("{lower_base}.{ext}"))
            {
                return Err(format!(
                    "未找到本地模块 '{specifier}'（是否存在大小写差异 '{existing_path}'？）"
                ));
            }
        }

        Err(format!(
            "未找到本地模块 '{specifier}'（从 '{from_path}' 解析为 '{base}'）"
        ))
    }

    fn normalize_pending_paths(pending_paths: &[String]) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        for raw in pending_paths {
            let trimmed = raw.trim();
            let stripped = trimmed.strip_prefix("./").unwrap_or(trimmed);
            if let Ok(norm) = normalize_canvas_virtual_path(stripped) {
                set.insert(norm);
            }
        }
        set
    }

    fn prepare_bundle<'a>(
        kind: CanvasKind,
        files: &'a [CanvasVirtualFile],
        entry_file: Option<&str>,
        pending_paths: &[String],
    ) -> std::result::Result<PreparedBundle<'a>, Vec<CanvasDiagnostic>> {
        if !kind.supports_multi_file() {
            return Err(vec![single_diagnostic(
                None,
                None,
                None,
                format!("画布类型 '{kind}' 不支持多文件虚拟工程"),
            )]);
        }
        if files.is_empty() {
            return Err(vec![single_diagnostic(
                None,
                None,
                None,
                "画布文件列表不能为空",
            )]);
        }
        if files.len() > CANVAS_MAX_FILES_PER_CANVAS {
            return Err(vec![single_diagnostic(
                None,
                None,
                None,
                format!(
                    "单画布文件数 ({}) 超过上限 ({CANVAS_MAX_FILES_PER_CANVAS})",
                    files.len()
                ),
            )]);
        }

        let mut diagnostics = Vec::new();
        let mut file_map: BTreeMap<String, &'a CanvasVirtualFile> = BTreeMap::new();
        let mut lower_seen: HashMap<String, String> = HashMap::with_capacity(files.len());
        let mut total_bytes = 0usize;

        for file in files {
            let norm = match normalize_canvas_virtual_path(&file.path) {
                Ok(p) => p,
                Err(err) => {
                    diagnostics.push(single_diagnostic(
                        Some(&file.path),
                        None,
                        None,
                        err.to_string(),
                    ));
                    continue;
                }
            };
            if file.content.len() > CANVAS_MAX_CONTENT_BYTES {
                diagnostics.push(single_diagnostic(
                    Some(&norm),
                    None,
                    None,
                    "单文件内容超过 512 KiB 上限",
                ));
                continue;
            }
            total_bytes = total_bytes.saturating_add(file.content.len());
            let lower = norm.to_ascii_lowercase();
            if let Some(prev) = lower_seen.get(&lower) {
                diagnostics.push(single_diagnostic(
                    Some(&norm),
                    None,
                    None,
                    format!("虚拟文件路径冲突：'{norm}' 与 '{prev}' 重复或仅大小写不同"),
                ));
                continue;
            }
            lower_seen.insert(lower, norm.clone());
            file_map.insert(norm, file);
        }

        if total_bytes > CANVAS_MAX_BUNDLE_BYTES {
            diagnostics.push(single_diagnostic(
                None,
                None,
                None,
                format!(
                    "多文件画布总大小 ({} 字节) 超过 2 MiB 上限",
                    total_bytes
                ),
            ));
        }

        let pending_set = normalize_pending_paths(pending_paths);
        let entry_raw = entry_file
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| kind.default_entry_file())
            .unwrap_or("");
        let entry_path = match normalize_canvas_virtual_path(entry_raw) {
            Ok(p) => p,
            Err(err) => {
                diagnostics.push(single_diagnostic(
                    (!entry_raw.is_empty()).then_some(entry_raw),
                    None,
                    None,
                    format!("入口文件路径无效: {err}"),
                ));
                return Err(diagnostics);
            }
        };

        if !diagnostics.is_empty() {
            return Err(diagnostics);
        }

        if !file_map.contains_key(&entry_path) && !pending_set.contains(&entry_path) {
            return Err(vec![single_diagnostic(
                Some(&entry_path),
                None,
                None,
                format!("缺少入口文件 '{entry_path}'"),
            )]);
        }

        Ok(PreparedBundle {
            entry_path,
            file_map,
            pending_set,
            warnings: Vec::new(),
        })
    }

    fn collect_and_validate_imports_ext(
        source: &str,
        semantic: &Semantic<'_>,
        line_offset: usize,
        collect: bool,
        mode: &LocalImportMode<'_>,
    ) -> std::result::Result<CollectedImports, Vec<CanvasDiagnostic>> {
        let mut external_imports = Vec::new();
        let mut local_rewrites = BTreeMap::new();
        let mut diagnostics = Vec::new();
        let file_path = match mode {
            LocalImportMode::SyntaxOnly { from_path }
            | LocalImportMode::Resolve { from_path, .. } => Some(*from_path),
        };

        let mut record_import =
            |span_start: u32, raw: Option<&str>, diagnostics: &mut Vec<CanvasDiagnostic>| {
                let (line, col) = offset_to_line_col(source, span_start as usize, line_offset);
                let Some(spec) = raw else {
                    diagnostics.push(single_diagnostic(
                        file_path,
                        Some(line),
                        Some(col),
                        "导入路径包含无效字符",
                    ));
                    return;
                };
                let trimmed = spec.trim();
                if trimmed.is_empty() {
                    diagnostics.push(single_diagnostic(
                        file_path,
                        Some(line),
                        Some(col),
                        "导入路径不能为空",
                    ));
                    return;
                }
                if is_local_relative_specifier(trimmed) {
                    match mode {
                        LocalImportMode::SyntaxOnly { from_path } => {
                            if let Err(msg) = check_local_relative_syntax(from_path, trimmed) {
                                diagnostics.push(single_diagnostic(
                                    file_path,
                                    Some(line),
                                    Some(col),
                                    msg,
                                ));
                            }
                        }
                        LocalImportMode::Resolve {
                            from_path,
                            file_map,
                            pending_set,
                            ext_priority,
                        } => match resolve_relative_virtual_path(
                            from_path,
                            trimmed,
                            file_map,
                            pending_set,
                            ext_priority,
                        ) {
                            Ok(resolved) => {
                                local_rewrites.insert(spec.to_owned(), resolved);
                            }
                            Err(msg) => {
                                diagnostics.push(single_diagnostic(
                                    file_path,
                                    Some(line),
                                    Some(col),
                                    msg,
                                ));
                            }
                        },
                    }
                    return;
                }
                if trimmed.starts_with('/') || trimmed.starts_with('\\') {
                    diagnostics.push(single_diagnostic(
                        file_path,
                        Some(line),
                        Some(col),
                        format!("不支持绝对路径导入 '{trimmed}'，请使用 './' 或 '../' 相对路径"),
                    ));
                    return;
                }
                if let Err(msg) = check_external_import_specifier(trimmed) {
                    diagnostics.push(single_diagnostic(
                        file_path,
                        Some(line),
                        Some(col),
                        msg,
                    ));
                    return;
                }
                if collect {
                    push_unique_string(&mut external_imports, trimmed.to_owned());
                }
            };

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
                    record_import(
                        decl.source.span.start,
                        decl.source.value.as_str(),
                        &mut diagnostics,
                    );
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
                    record_import(
                        decl.source.span.start,
                        decl.source.value.as_str(),
                        &mut diagnostics,
                    );
                }
                AstKind::ExportAllDeclaration(decl) => {
                    if decl.export_kind.is_type() {
                        continue;
                    }
                    record_import(
                        decl.source.span.start,
                        decl.source.value.as_str(),
                        &mut diagnostics,
                    );
                }
                AstKind::ImportExpression(expr) => match &expr.source {
                    Expression::StringLiteral(lit) => {
                        record_import(expr.span().start, lit.value.as_str(), &mut diagnostics);
                    }
                    _ => {
                        let (line, col) =
                            offset_to_line_col(source, expr.span().start as usize, line_offset);
                        diagnostics.push(single_diagnostic(
                            file_path,
                            Some(line),
                            Some(col),
                            "不支持动态表达式 import(...)，请使用静态 import 导入依赖",
                        ));
                    }
                },
                _ => {}
            }
        }

        if diagnostics.is_empty() {
            Ok(CollectedImports {
                external_imports,
                local_rewrites,
            })
        } else {
            Err(diagnostics)
        }
    }

    fn rewrite_compiled_js_local_imports(
        emitted_js: &str,
        local_rewrites: &BTreeMap<String, String>,
        file_map: &BTreeMap<String, &CanvasVirtualFile>,
        pending_set: &BTreeSet<String>,
        pending_demands: &mut BTreeMap<String, PendingModuleDemand>,
    ) -> (String, Vec<String>) {
        if local_rewrites.is_empty() || emitted_js.trim().is_empty() {
            return (emitted_js.to_owned(), Vec::new());
        }
        let allocator = Allocator::default();
        let parsed = Source::from_str(emitted_js, SourceType::mjs(), &allocator).parse();
        if parsed.fatal_error {
            return (emitted_js.to_owned(), Vec::new());
        }
        let semantic_ret = SemanticBuilder::new()
            .with_build_nodes(true)
            .build(&parsed.program);

        let mut replacements: Vec<(usize, usize, String)> = Vec::new();
        let mut runtime_targets: Vec<String> = Vec::new();

        for node in semantic_ret.semantic.nodes().iter() {
            match node.kind() {
                AstKind::ImportDeclaration(decl) => {
                    let Some(raw_spec) = decl.source.value.as_str() else {
                        continue;
                    };
                    let Some(resolved) = local_rewrites.get(raw_spec) else {
                        continue;
                    };
                    push_unique_string(&mut runtime_targets, resolved.clone());
                    let replacement = serde_json::to_string(&format!(
                        "{VIRTUAL_MODULE_PREFIX}{resolved}"
                    ))
                    .unwrap_or_else(|_| format!("\"{VIRTUAL_MODULE_PREFIX}{resolved}\""));
                    replacements.push((
                        decl.source.span.start as usize,
                        decl.source.span.end as usize,
                        replacement,
                    ));
                    if !file_map.contains_key(resolved) || pending_set.contains(resolved) {
                        let demand = pending_demands.entry(resolved.clone()).or_default();
                        if let Some(specs) = &decl.specifiers {
                            for spec in specs {
                                match spec {
                                    ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                                        demand.needs_default = true;
                                        if s.local
                                            .name
                                            .as_str()
                                            .chars()
                                            .next()
                                            .is_some_and(|ch| ch.is_ascii_uppercase())
                                        {
                                            demand.default_pascal_case = true;
                                        }
                                    }
                                    ImportDeclarationSpecifier::ImportSpecifier(s) => {
                                        let imported = s.imported.name();
                                        let imported_str = imported.as_str();
                                        if imported_str == "default" {
                                            demand.needs_default = true;
                                        } else {
                                            demand.named_exports.insert(imported_str.to_owned());
                                        }
                                    }
                                    ImportDeclarationSpecifier::ImportNamespaceSpecifier(_) => {
                                        demand.needs_default = true;
                                    }
                                }
                            }
                        }
                    }
                }
                AstKind::ExportFromDeclaration(decl) => {
                    let Some(raw_spec) = decl.source.value.as_str() else {
                        continue;
                    };
                    let Some(resolved) = local_rewrites.get(raw_spec) else {
                        continue;
                    };
                    push_unique_string(&mut runtime_targets, resolved.clone());
                    let replacement = serde_json::to_string(&format!(
                        "{VIRTUAL_MODULE_PREFIX}{resolved}"
                    ))
                    .unwrap_or_else(|_| format!("\"{VIRTUAL_MODULE_PREFIX}{resolved}\""));
                    replacements.push((
                        decl.source.span.start as usize,
                        decl.source.span.end as usize,
                        replacement,
                    ));
                    if !file_map.contains_key(resolved) || pending_set.contains(resolved) {
                        let demand = pending_demands.entry(resolved.clone()).or_default();
                        for spec in &decl.specifiers {
                            let local = spec.local.name();
                            let local_str = local.as_str();
                            if local_str == "default" {
                                demand.needs_default = true;
                            } else {
                                demand.named_exports.insert(local_str.to_owned());
                            }
                        }
                    }
                }
                AstKind::ExportAllDeclaration(decl) => {
                    let Some(raw_spec) = decl.source.value.as_str() else {
                        continue;
                    };
                    let Some(resolved) = local_rewrites.get(raw_spec) else {
                        continue;
                    };
                    push_unique_string(&mut runtime_targets, resolved.clone());
                    let replacement = serde_json::to_string(&format!(
                        "{VIRTUAL_MODULE_PREFIX}{resolved}"
                    ))
                    .unwrap_or_else(|_| format!("\"{VIRTUAL_MODULE_PREFIX}{resolved}\""));
                    replacements.push((
                        decl.source.span.start as usize,
                        decl.source.span.end as usize,
                        replacement,
                    ));
                    if !file_map.contains_key(resolved) || pending_set.contains(resolved) {
                        let demand = pending_demands.entry(resolved.clone()).or_default();
                        demand.needs_default = true;
                    }
                }
                AstKind::ImportExpression(expr) => {
                    let Expression::StringLiteral(lit) = &expr.source else {
                        continue;
                    };
                    let Some(raw_spec) = lit.value.as_str() else {
                        continue;
                    };
                    let Some(resolved) = local_rewrites.get(raw_spec) else {
                        continue;
                    };
                    push_unique_string(&mut runtime_targets, resolved.clone());
                    let replacement = serde_json::to_string(&format!(
                        "{VIRTUAL_MODULE_PREFIX}{resolved}"
                    ))
                    .unwrap_or_else(|_| format!("\"{VIRTUAL_MODULE_PREFIX}{resolved}\""));
                    replacements.push((
                        lit.span.start as usize,
                        lit.span.end as usize,
                        replacement,
                    ));
                    if !file_map.contains_key(resolved) || pending_set.contains(resolved) {
                        let demand = pending_demands.entry(resolved.clone()).or_default();
                        demand.needs_default = true;
                    }
                }
                _ => {}
            }
        }

        if replacements.is_empty() {
            return (emitted_js.to_owned(), runtime_targets);
        }

        replacements.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let mut out = emitted_js.to_owned();
        let mut last_start = usize::MAX;
        for (start, end, repl) in replacements {
            if end <= out.len() && start <= end && end <= last_start {
                out.replace_range(start..end, &repl);
                last_start = start;
            }
        }
        (out, runtime_targets)
    }

    fn property_key_static_name(key: &PropertyKey<'_>) -> Option<String> {
        match key {
            PropertyKey::StaticIdentifier(id) => Some(id.name.as_str().to_owned()),
            PropertyKey::StringLiteral(lit) => lit.value.as_str().map(str::to_owned),
            _ => None,
        }
    }

    fn collect_ts_signature_prop_names(sigs: &[TSSignature<'_>], out: &mut Vec<String>) {
        for sig in sigs {
            if let TSSignature::TSPropertySignature(prop) = sig
                && let Some(name) = property_key_static_name(&prop.key)
            {
                push_unique_string(out, name);
            }
        }
    }

    fn collect_prop_names_from_ts_type(
        ts_type: &TSType<'_>,
        program: &Program<'_>,
        out: &mut Vec<String>,
    ) {
        match ts_type {
            TSType::TSTypeLiteral(lit) => collect_ts_signature_prop_names(&lit.members, out),
            TSType::TSTypeReference(type_ref) => {
                if let TSTypeName::IdentifierReference(ident) = &type_ref.type_name {
                    let target = ident.name.as_str();
                    for stmt in &program.body {
                        match stmt {
                            Statement::TSInterfaceDeclaration(iface)
                                if iface.id.name.as_str() == target =>
                            {
                                collect_ts_signature_prop_names(&iface.body.body, out);
                            }
                            Statement::TSTypeAliasDeclaration(alias)
                                if alias.id.name.as_str() == target =>
                            {
                                if let TSType::TSTypeLiteral(lit) = &alias.type_annotation {
                                    collect_ts_signature_prop_names(&lit.members, out);
                                }
                            }
                            Statement::ExportDeclaration(export_decl) => {
                                match &export_decl.declaration {
                                    Declaration::TSInterfaceDeclaration(iface)
                                        if iface.id.name.as_str() == target =>
                                    {
                                        collect_ts_signature_prop_names(&iface.body.body, out);
                                    }
                                    Declaration::TSTypeAliasDeclaration(alias)
                                        if alias.id.name.as_str() == target =>
                                    {
                                        if let TSType::TSTypeLiteral(lit) = &alias.type_annotation
                                        {
                                            collect_ts_signature_prop_names(&lit.members, out);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn collect_prop_names_from_expr(expr: &Expression<'_>, out: &mut Vec<String>) {
        match expr.without_parentheses() {
            Expression::ArrayExpression(arr) => {
                for elem in &arr.elements {
                    if let ArrayExpressionElement::StringLiteral(lit) = elem
                        && let Some(name) = lit.value.as_str()
                    {
                        push_unique_string(out, name.to_owned());
                    }
                }
            }
            Expression::ObjectExpression(obj) => {
                for prop in &obj.properties {
                    if let ObjectPropertyKind::ObjectProperty(p) = prop
                        && let Some(name) = property_key_static_name(&p.key)
                    {
                        push_unique_string(out, name);
                    }
                }
            }
            _ => {}
        }
    }

    fn extract_vue_define_props_names(program: &Program<'_>, semantic: &Semantic<'_>) -> Vec<String> {
        let mut names = Vec::new();
        for node in semantic.nodes().iter() {
            let AstKind::CallExpression(call) = node.kind() else {
                continue;
            };
            let Expression::Identifier(id) = call.callee.without_parentheses() else {
                continue;
            };
            if id.name == "defineProps" {
                if let Some(first_arg) = call.arguments.first()
                    && let Some(expr) = first_arg.as_expression()
                {
                    collect_prop_names_from_expr(expr, &mut names);
                }
                if let Some(type_args) = &call.type_arguments
                    && let Some(first_type) = type_args.params.first()
                {
                    collect_prop_names_from_ts_type(first_type, program, &mut names);
                }
            } else if id.name == "withDefaults"
                && let Some(second_arg) = call.arguments.get(1)
                && let Some(expr) = second_arg.as_expression()
            {
                collect_prop_names_from_expr(expr, &mut names);
            }
        }
        names
    }

    fn source_type_and_options_for_ext(
        kind: CanvasKind,
        ext: &str,
    ) -> (SourceType, TransformOptions) {
        let source_type = match ext {
            "tsx" => SourceType::tsx(),
            "ts" => SourceType::ts(),
            "jsx" => SourceType::jsx(),
            _ => SourceType::mjs(),
        };
        let jsx = match kind {
            CanvasKind::React => {
                if matches!(ext, "tsx" | "jsx") {
                    JsxOptions {
                        runtime: JsxRuntime::Automatic,
                        import_source: Some("react".to_owned()),
                        development: false,
                        ..JsxOptions::enable()
                    }
                } else {
                    JsxOptions::disable()
                }
            }
            CanvasKind::Vue | CanvasKind::Html => {
                if matches!(ext, "tsx" | "jsx") {
                    JsxOptions::enable()
                } else {
                    JsxOptions::disable()
                }
            }
            _ => JsxOptions::disable(),
        };
        let options = TransformOptions {
            typescript: TypeScriptOptions::default(),
            jsx,
            ..TransformOptions::default()
        };
        (source_type, options)
    }

    fn compile_json_module(
        path: &str,
        content: &str,
    ) -> std::result::Result<String, CanvasDiagnostic> {
        let value: Value = serde_json::from_str(content).map_err(|err| {
            single_diagnostic(
                Some(path),
                Some(err.line()),
                Some(err.column()),
                format!("JSON 解析失败: {err}"),
            )
        })?;
        let canonical = serde_json::to_string(&value).unwrap_or_else(|_| "null".to_owned());
        let mut js = format!("const __data = {canonical};\n");
        if let Value::Object(map) = &value {
            for key in map.keys() {
                if is_valid_js_export_ident(key) {
                    let key_json = serde_json::to_string(key).unwrap_or_default();
                    js.push_str(&format!("export const {key} = __data[{key_json}];\n"));
                }
            }
        }
        js.push_str("export default __data;\n");
        Ok(js)
    }

    fn compile_svg_module(
        path: &str,
        content: &str,
        warnings: &mut Vec<String>,
    ) -> std::result::Result<String, CanvasDiagnostic> {
        let sanitized = sanitize_svg(content);
        for w in sanitized.warnings {
            push_warning(warnings, format!("{path}: {w}"));
        }
        if sanitized.svg.is_empty() {
            return Err(single_diagnostic(
                Some(path),
                None,
                None,
                "SVG 文件净化后为空",
            ));
        }
        if sanitized.svg.len() > CANVAS_MAX_CONTENT_BYTES {
            return Err(single_diagnostic(
                Some(path),
                None,
                None,
                "净化后的 SVG 超过 512 KiB 上限",
            ));
        }
        let data_url = format!(
            "data:image/svg+xml;base64,{}",
            BASE64_STANDARD.encode(sanitized.svg.as_bytes())
        );
        let url_json = serde_json::to_string(&data_url).unwrap_or_else(|_| "\"\"".to_owned());
        let svg_json = serde_json::to_string(&sanitized.svg).unwrap_or_else(|_| "\"\"".to_owned());
        Ok(format!(
            "export const url = {url_json};\nexport const svg = {svg_json};\nexport default url;\n"
        ))
    }

    fn parse_css_import_specifier(stmt: &str) -> Option<(String, Option<String>)> {
        let rest = stmt.trim().strip_prefix("@import")?.trim();
        let after = if let Some(url_rest) = rest
            .strip_prefix("url(")
            .or_else(|| rest.strip_prefix("URL("))
        {
            let close = url_rest.find(')')?;
            let inner = url_rest[..close]
                .trim()
                .trim_matches(|c| c == '"' || c == '\'');
            let tail = url_rest[close + 1..].trim();
            return (!inner.is_empty()).then(|| {
                (
                    inner.to_owned(),
                    (!tail.is_empty()).then(|| tail.to_owned()),
                )
            });
        } else {
            rest
        };

        let quote = after.bytes().next()?;
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        let tail_after_quote = &after[1..];
        let end = tail_after_quote.find(quote as char)?;
        let spec = tail_after_quote[..end].trim();
        let media = tail_after_quote[end + 1..].trim();
        (!spec.is_empty()).then(|| {
            (
                spec.to_owned(),
                (!media.is_empty()).then(|| media.to_owned()),
            )
        })
    }

    fn is_remote_css_or_html_ref(spec: &str) -> bool {
        let lower = spec.trim().to_ascii_lowercase();
        lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("//")
            || lower.starts_with("data:")
            || lower.starts_with("blob:")
            || lower.starts_with("mailto:")
            || lower.starts_with("tel:")
            || lower.starts_with("javascript:")
            || lower.starts_with('#')
    }

    fn expand_local_css_imports(
        css_path: &str,
        raw_css: &str,
        file_map: &BTreeMap<String, &CanvasVirtualFile>,
        pending_set: &BTreeSet<String>,
        ancestors: &mut BTreeSet<String>,
        warnings: &mut Vec<String>,
        diagnostics: &mut Vec<CanvasDiagnostic>,
    ) -> String {
        let bytes = raw_css.as_bytes();
        let mut out = String::with_capacity(raw_css.len());
        let mut i = 0usize;

        while i < bytes.len() {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                let end = raw_css[i + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |off| i + 2 + off + 2);
                out.push_str(&raw_css[i..end]);
                i = end;
                continue;
            }
            if i + 7 <= bytes.len() && bytes[i..i + 7].eq_ignore_ascii_case(b"@import") {
                let prev_ok = i == 0
                    || bytes[i - 1].is_ascii_whitespace()
                    || matches!(bytes[i - 1], b';' | b'}');
                if prev_ok {
                    let mut end = i + 7;
                    let mut quote: Option<u8> = None;
                    while end < bytes.len() {
                        let b = bytes[end];
                        if let Some(q) = quote {
                            if b == b'\\' && end + 1 < bytes.len() {
                                end += 2;
                                continue;
                            }
                            if b == q {
                                quote = None;
                            }
                        } else if b == b'"' || b == b'\'' {
                            quote = Some(b);
                        } else if b == b';' {
                            break;
                        }
                        end += 1;
                    }
                    let stmt_end = (end + usize::from(end < bytes.len())).min(bytes.len());
                    let stmt_body = &raw_css[i..end];
                    if let Some((spec, media)) = parse_css_import_specifier(stmt_body)
                        && !is_remote_css_or_html_ref(&spec)
                    {
                        let line = count_newlines_before(raw_css, i) + 1;
                        match resolve_relative_virtual_path(
                            css_path,
                            &spec,
                            file_map,
                            pending_set,
                            &["css"],
                        ) {
                            Ok(resolved) => {
                                if ancestors.contains(&resolved) {
                                    push_warning(
                                        warnings,
                                        format!("检测到循环 CSS @import: '{css_path}' -> '{resolved}'"),
                                    );
                                } else if let Some(target_file) = file_map.get(&resolved) {
                                    ancestors.insert(resolved.clone());
                                    let nested = expand_local_css_imports(
                                        &resolved,
                                        &target_file.content,
                                        file_map,
                                        pending_set,
                                        ancestors,
                                        warnings,
                                        diagnostics,
                                    );
                                    ancestors.remove(&resolved);
                                    if let Some(media_query) = media {
                                        out.push_str(&format!(
                                            "@media {media_query} {{\n{nested}\n}}"
                                        ));
                                    } else {
                                        out.push_str(&nested);
                                    }
                                } else if pending_set.contains(&resolved) {
                                    out.push_str(&format!("/* pending: {resolved} */"));
                                }
                            }
                            Err(msg) => {
                                diagnostics.push(single_diagnostic(
                                    Some(css_path),
                                    Some(line),
                                    Some(1),
                                    msg,
                                ));
                            }
                        }
                        i = stmt_end;
                        continue;
                    }
                }
            }
            let ch = raw_css[i..].chars().next().expect("valid UTF-8 char");
            out.push(ch);
            i += ch.len_utf8();
        }

        out
    }

    fn synthesize_pending_module(
        kind: CanvasKind,
        path: &str,
        demand: &PendingModuleDemand,
    ) -> String {
        let ext = virtual_path_extension_lower(path).unwrap_or_default();
        match ext.as_str() {
            "css" => return "export default \"\";\n".to_owned(),
            "json" => {
                let mut js = String::from("const __data = {};\n");
                for name in &demand.named_exports {
                    if is_valid_js_export_ident(name) {
                        js.push_str(&format!("export const {name} = [];\n"));
                    }
                }
                js.push_str("export default __data;\n");
                return js;
            }
            "svg" => {
                return "export const url = \"\";\nexport const svg = \"\";\nexport default \"\";\n"
                    .to_owned();
            }
            "html" => return "export default \"\";\n".to_owned(),
            _ => {}
        }

        let path_json = serde_json::to_string(path).unwrap_or_else(|_| "\"\"".to_owned());
        match kind {
            CanvasKind::React => {
                let default_is_comp =
                    matches!(ext.as_str(), "tsx" | "jsx") || demand.default_pascal_case;
                let has_named_comp = demand
                    .named_exports
                    .iter()
                    .any(|n| is_pascal_case_ident(n));
                let mut js = String::new();
                if default_is_comp || has_named_comp {
                    js.push_str(
                        "import React from 'react';\n\
function __avaloonStubComponent(label) {\n\
  return function AvaloonPendingModule() {\n\
    return React.createElement('div', {\n\
      style: {\n\
        padding: '14px 16px',\n\
        borderRadius: '10px',\n\
        border: '1px dashed rgba(128,128,128,0.35)',\n\
        background: 'rgba(128,128,128,0.06)',\n\
        fontSize: '12px',\n\
        opacity: 0.8\n\
      }\n\
    }, '模块构建中: ' + label);\n\
  };\n\
}\n",
                    );
                }
                for name in &demand.named_exports {
                    if !is_valid_js_export_ident(name) {
                        continue;
                    }
                    if is_pascal_case_ident(name) {
                        let label_json = serde_json::to_string(&format!("{path}#{name}"))
                            .unwrap_or_else(|_| path_json.clone());
                        js.push_str(&format!(
                            "export const {name} = __avaloonStubComponent({label_json});\n"
                        ));
                    } else if is_all_caps_ident(name) {
                        js.push_str(&format!("export const {name} = [];\n"));
                    } else if is_hook_ident(name) {
                        js.push_str(&format!("export const {name} = () => ({{}});\n"));
                    } else {
                        js.push_str(&format!("export const {name} = (..._args) => '';\n"));
                    }
                }
                if default_is_comp {
                    js.push_str(&format!(
                        "export default __avaloonStubComponent({path_json});\n"
                    ));
                } else {
                    js.push_str("export default {};\n");
                }
                js
            }
            CanvasKind::Vue => {
                let default_is_comp = ext == "vue" || demand.default_pascal_case;
                let has_named_comp = demand
                    .named_exports
                    .iter()
                    .any(|n| is_pascal_case_ident(n));
                let mut js = String::new();
                if default_is_comp || has_named_comp {
                    let escaped_path = escape_html_text(path);
                    let default_tpl = serde_json::to_string(&format!(
                        "<div style=\"padding:14px 16px;border-radius:10px;border:1px dashed rgba(128,128,128,0.35);background:rgba(128,128,128,0.06);font-size:12px;opacity:0.8\">模块构建中: {escaped_path}</div>"
                    ))
                    .unwrap_or_else(|_| "\"<div>模块构建中</div>\"".to_owned());
                    js.push_str(&format!(
                        "const __avaloonStubComp = {{ name: 'AvaloonPendingModule', template: {default_tpl} }};\n"
                    ));
                }
                for name in &demand.named_exports {
                    if !is_valid_js_export_ident(name) {
                        continue;
                    }
                    if is_pascal_case_ident(name) {
                        js.push_str(&format!("export const {name} = __avaloonStubComp;\n"));
                    } else if is_all_caps_ident(name) {
                        js.push_str(&format!("export const {name} = [];\n"));
                    } else if is_hook_ident(name) {
                        js.push_str(&format!("export const {name} = () => ({{}});\n"));
                    } else {
                        js.push_str(&format!("export const {name} = (..._args) => '';\n"));
                    }
                }
                if default_is_comp {
                    js.push_str("export default __avaloonStubComp;\n");
                } else {
                    js.push_str("export default {};\n");
                }
                js
            }
            _ => {
                let mut js = String::new();
                for name in &demand.named_exports {
                    if !is_valid_js_export_ident(name) {
                        continue;
                    }
                    if is_all_caps_ident(name) {
                        js.push_str(&format!("export const {name} = [];\n"));
                    } else if is_hook_ident(name) {
                        js.push_str(&format!("export const {name} = () => ({{}});\n"));
                    } else {
                        js.push_str(&format!("export const {name} = (..._args) => '';\n"));
                    }
                }
                js.push_str("export default {};\n");
                js
            }
        }
    }

    fn compile_vue_script_setup_multifile(
        file_path: &str,
        block: &ScriptBlock<'_>,
        companion_js: Option<&str>,
        template: Option<&str>,
        mode: &LocalImportMode<'_>,
        emit_code: bool,
    ) -> std::result::Result<(String, CollectedImports, bool), Vec<CanvasDiagnostic>> {
        let (source_type, virtual_path, enable_jsx) = vue_source_type(block.lang.as_deref());
        let allocator = Allocator::default();
        let options = vue_transform_options(enable_jsx);

        let parsed = Source::from_str(block.content, source_type, &allocator).parse();
        if parsed.fatal_error || parsed.diagnostics.has_errors() {
            return Err(parse_diagnostic_from_oxc(
                Some(file_path),
                block.content,
                &parsed.diagnostics,
                block.line_offset,
            ));
        }

        let mut program = parsed.program;
        let semantic_ret = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&program);
        if semantic_ret.diagnostics.has_errors() {
            return Err(parse_diagnostic_from_oxc(
                Some(file_path),
                block.content,
                &semantic_ret.diagnostics,
                block.line_offset,
            ));
        }

        let collected = collect_and_validate_imports_ext(
            block.content,
            &semantic_ret.semantic,
            block.line_offset,
            emit_code,
            mode,
        )?;

        let mut is_async_setup = false;
        let mut uses_define_model = false;
        for node in semantic_ret.semantic.nodes().iter() {
            match node.kind() {
                AstKind::AwaitExpression(_) if emit_code && !is_async_setup => {
                    let inside_nested_fn =
                        semantic_ret.semantic.nodes().ancestor_kinds(node.id()).any(|kind| {
                            matches!(
                                kind,
                                AstKind::Function(_)
                                    | AstKind::ArrowFunctionExpression(_)
                                    | AstKind::StaticBlock(_)
                            )
                        });
                    if !inside_nested_fn {
                        is_async_setup = true;
                    }
                }
                AstKind::IdentifierReference(id)
                    if emit_code && !uses_define_model && id.name == "defineModel" =>
                {
                    uses_define_model = true;
                }
                _ => {}
            }
        }

        let prop_names = if emit_code {
            extract_vue_define_props_names(&program, &semantic_ret.semantic)
        } else {
            Vec::new()
        };

        let scoping = semantic_ret.semantic.into_scoping();
        let transform_ret = Transformer::new(&allocator, Path::new(virtual_path), &options)
            .build_with_scoping(scoping, &mut program);
        if transform_ret.diagnostics.has_errors() {
            return Err(parse_diagnostic_from_oxc(
                Some(file_path),
                block.content,
                &transform_ret.diagnostics,
                block.line_offset,
            ));
        }

        if let Err(err) =
            validate_script_setup_exports(&program.body, block.content, block.line_offset)
        {
            return Err(vec![single_diagnostic(
                Some(file_path),
                None,
                None,
                err.to_string(),
            )]);
        }

        if !emit_code {
            return Ok((String::new(), collected, false));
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

        let model_import = if uses_define_model {
            "import { ref as __avaloonRef } from 'vue';\n"
        } else {
            ""
        };
        let define_model_shim = if uses_define_model {
            "const defineModel = (a, b) => { const opts = typeof a === 'string' ? b : a; return __avaloonRef(opts && typeof opts === 'object' && 'default' in opts ? (typeof opts.default === 'function' ? opts.default() : opts.default) : undefined); };\n"
        } else {
            ""
        };
        let companion_block = companion_js.unwrap_or("");
        let async_kw = if is_async_setup { "async " } else { "" };
        let returns = exposed_bindings.join(", ");
        let props_field = if prop_names.is_empty() {
            String::new()
        } else {
            format!(
                "  props: {},\n",
                serde_json::to_string(&prop_names).unwrap_or_else(|_| "[]".to_owned())
            )
        };
        let template_field = match template {
            Some(t) if !t.trim().is_empty() => format!(
                "  template: {},\n",
                serde_json::to_string(t).unwrap_or_else(|_| "\"\"".to_owned())
            ),
            _ => String::new(),
        };

        let wrapped = format!(
            "{imports_js}{model_import}{companion_block}\
export default {{\n\
{props_field}{template_field}  {async_kw}setup(__props, __ctx) {{\n\
    const __attrs = (__ctx && __ctx.attrs) || {{}};\n\
    const defineProps = (p) => {{\n\
      const defs = (p && typeof p === 'object' && !Array.isArray(p)) ? Object.fromEntries(Object.entries(p).map(([k, v]) => [k, v && typeof v === 'object' && 'default' in v ? (typeof v.default === 'function' ? v.default() : v.default) : undefined])) : {{}};\n\
      return new Proxy(defs, {{\n\
        get(t, k, r) {{\n\
          if (typeof k === 'string') {{\n\
            if (__props && k in __props && __props[k] !== undefined) return __props[k];\n\
            if (k in __attrs && __attrs[k] !== undefined) return __attrs[k];\n\
            const kebab = k.replace(/[A-Z]/g, m => '-' + m.toLowerCase());\n\
            if (kebab in __attrs && __attrs[kebab] !== undefined) return __attrs[kebab];\n\
          }}\n\
          return Reflect.get(t, k, r);\n\
        }},\n\
        has(t, k) {{ return (typeof k === 'string' && ((__props && k in __props) || k in __attrs)) || (k in t); }},\n\
        ownKeys(t) {{ return Array.from(new Set([...Object.keys(t), ...Object.keys(__attrs), ...Object.keys(__props || {{}})])); }},\n\
        getOwnPropertyDescriptor(t, k) {{ if (typeof k === 'string' && ((__props && k in __props) || k in __attrs)) return {{ enumerable: true, configurable: true, value: this.get(t, k, t) }}; return Reflect.getOwnPropertyDescriptor(t, k); }}\n\
      }});\n\
    }};\n\
    const withDefaults = (props, defaults) => new Proxy(props, {{\n\
      get(t, k, r) {{\n\
        const v = Reflect.get(t, k, r);\n\
        if (v !== undefined) return v;\n\
        if (defaults && typeof defaults === 'object' && k in defaults) {{ const d = defaults[k]; return typeof d === 'function' ? d() : d; }}\n\
        return undefined;\n\
      }}\n\
    }});\n\
    const defineEmits = () => (event, ...args) => {{ if (__ctx && typeof __ctx.emit === 'function') __ctx.emit(event, ...args); }};\n\
    const defineExpose = (exposed) => {{ if (__ctx && typeof __ctx.expose === 'function' && exposed) __ctx.expose(exposed); }};\n\
    const defineOptions = () => {{}};\n\
    const defineSlots = () => (__ctx && __ctx.slots) || {{}};\n\
    {define_model_shim}\
{body_js}\n\
    return {{ {returns} }};\n\
  }}\n\
}};\n"
        );

        Ok((wrapped, collected, is_async_setup))
    }

    struct CompiledJsFile {
        code: String,
        imports: CollectedImports,
        has_esm: bool,
        has_default: bool,
    }

    fn compile_js_like_file(
        kind: CanvasKind,
        file_path: &str,
        ext: &str,
        source: &str,
        line_offset: usize,
        require_default_export: bool,
        mode: &LocalImportMode<'_>,
        emit_code: bool,
    ) -> std::result::Result<CompiledJsFile, Vec<CanvasDiagnostic>> {
        let (source_type, options) = source_type_and_options_for_ext(kind, ext);
        let allocator = Allocator::default();
        let parsed = Source::from_str(source, source_type, &allocator).parse();
        if parsed.fatal_error || parsed.diagnostics.has_errors() {
            return Err(parse_diagnostic_from_oxc(
                Some(file_path),
                source,
                &parsed.diagnostics,
                line_offset,
            ));
        }

        let mut program = parsed.program;
        let semantic_ret = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&program);
        if semantic_ret.diagnostics.has_errors() {
            return Err(parse_diagnostic_from_oxc(
                Some(file_path),
                source,
                &semantic_ret.diagnostics,
                line_offset,
            ));
        }

        let collected = collect_and_validate_imports_ext(
            source,
            &semantic_ret.semantic,
            line_offset,
            emit_code,
            mode,
        )?;
        let scoping = semantic_ret.semantic.into_scoping();
        let transform_ret = Transformer::new(&allocator, Path::new(file_path), &options)
            .build_with_scoping(scoping, &mut program);
        if transform_ret.diagnostics.has_errors() {
            return Err(parse_diagnostic_from_oxc(
                Some(file_path),
                source,
                &transform_ret.diagnostics,
                line_offset,
            ));
        }

        let has_default = has_default_export(&program.body);
        if require_default_export && !has_default {
            return Err(vec![single_diagnostic(
                Some(file_path),
                None,
                None,
                "React 入口文件缺少默认导出，请使用 export default 导出组件",
            )]);
        }

        let has_esm = program.body.iter().any(|stmt| {
            matches!(
                stmt,
                Statement::ImportDeclaration(_)
                    | Statement::ExportDefaultDeclaration(_)
                    | Statement::ExportNamedDeclaration(_)
                    | Statement::ExportFromDeclaration(_)
                    | Statement::ExportAllDeclaration(_)
                    | Statement::ExportDeclaration(_)
            )
        });

        let code = if emit_code {
            Codegen::new().build(&program).code
        } else {
            String::new()
        };
        Ok(CompiledJsFile {
            code,
            imports: collected,
            has_esm,
            has_default,
        })
    }

    fn compile_vue_file_multifile(
        file_path: &str,
        source: &str,
        mode: &LocalImportMode<'_>,
        emit_code: bool,
        warnings: &mut Vec<String>,
    ) -> std::result::Result<(String, Option<String>, String, CollectedImports, bool), Vec<CanvasDiagnostic>>
    {
        if source.trim().is_empty() {
            return Err(vec![single_diagnostic(
                Some(file_path),
                None,
                None,
                "Vue SFC 文件内容不能为空",
            )]);
        }
        let sfc = split_vue_sfc(source).map_err(|err| {
            vec![single_diagnostic(
                Some(file_path),
                None,
                None,
                err.to_string(),
            )]
        })?;
        for w in sfc.warnings {
            push_warning(warnings, format!("{file_path}: {w}"));
        }

        if !sfc.has_sfc_blocks {
            let compiled = compile_js_like_file(
                CanvasKind::Vue,
                file_path,
                "ts",
                source,
                0,
                false,
                mode,
                emit_code,
            )?;
            return Ok((compiled.code, None, String::new(), compiled.imports, false));
        }

        let mut merged_imports = CollectedImports {
            external_imports: Vec::new(),
            local_rewrites: BTreeMap::new(),
        };

        let merge_into = |target: &mut CollectedImports, src: CollectedImports| {
            for ext in src.external_imports {
                push_unique_string(&mut target.external_imports, ext);
            }
            for (k, v) in src.local_rewrites {
                target.local_rewrites.insert(k, v);
            }
        };

        match (&sfc.script_setup, &sfc.script) {
            (Some(setup_block), Some(plain_block)) => {
                let plain_ext = plain_block.lang.as_deref().unwrap_or("ts");
                let plain = compile_js_like_file(
                    CanvasKind::Vue,
                    file_path,
                    plain_ext,
                    plain_block.content,
                    plain_block.line_offset,
                    false,
                    mode,
                    emit_code,
                )?;
                merge_into(&mut merged_imports, plain.imports);
                if plain.has_default {
                    push_warning(
                        warnings,
                        format!(
                            "{file_path}: 同时存在 <script> 与 <script setup> 且前者含 export default，已优先采用 <script setup>"
                        ),
                    );
                }
                let companion = (!plain.has_default).then_some(plain.code.as_str());
                let (wrapped, setup_imports, is_async) = compile_vue_script_setup_multifile(
                    file_path,
                    setup_block,
                    companion,
                    sfc.template,
                    mode,
                    emit_code,
                )?;
                merge_into(&mut merged_imports, setup_imports);
                Ok((wrapped, None, sfc.styles_css, merged_imports, is_async))
            }
            (Some(setup_block), None) => {
                let (wrapped, setup_imports, is_async) = compile_vue_script_setup_multifile(
                    file_path,
                    setup_block,
                    None,
                    sfc.template,
                    mode,
                    emit_code,
                )?;
                merge_into(&mut merged_imports, setup_imports);
                Ok((wrapped, None, sfc.styles_css, merged_imports, is_async))
            }
            (None, Some(plain_block)) => {
                let plain_ext = plain_block.lang.as_deref().unwrap_or("ts");
                let plain = compile_js_like_file(
                    CanvasKind::Vue,
                    file_path,
                    plain_ext,
                    plain_block.content,
                    plain_block.line_offset,
                    false,
                    mode,
                    emit_code,
                )?;
                merge_into(&mut merged_imports, plain.imports);
                if emit_code && let Some(tpl) = sfc.template.filter(|t| !t.trim().is_empty()) {
                    let internal_spec = format!(
                        "{VIRTUAL_MODULE_PREFIX}{VUE_SFC_SCRIPT_INTERNAL_PREFIX}{file_path}"
                    );
                    let spec_json =
                        serde_json::to_string(&internal_spec).unwrap_or_else(|_| "\"\"".to_owned());
                    let tpl_json =
                        serde_json::to_string(tpl).unwrap_or_else(|_| "\"\"".to_owned());
                    let wrapper = if plain.has_default {
                        format!(
                            "import __sfc from {spec_json};\n\
export * from {spec_json};\n\
const __tpl = {tpl_json};\n\
const __comp = typeof __sfc === 'function' ? {{ setup: __sfc }} : Object.assign({{}}, __sfc || {{}});\n\
if (__tpl && !__comp.template) __comp.template = __tpl;\n\
export default __comp;\n"
                        )
                    } else {
                        format!(
                            "export * from {spec_json};\nexport default {{ template: {tpl_json} }};\n"
                        )
                    };
                    Ok((
                        wrapper,
                        Some(plain.code),
                        sfc.styles_css,
                        merged_imports,
                        false,
                    ))
                } else {
                    Ok((plain.code, None, sfc.styles_css, merged_imports, false))
                }
            }
            (None, None) => {
                let Some(tpl) = sfc.template.filter(|t| !t.trim().is_empty()) else {
                    return Err(vec![single_diagnostic(
                        Some(file_path),
                        None,
                        None,
                        "Vue SFC 缺少有效的 <template> 或 <script> 内容",
                    )]);
                };
                let code = if emit_code {
                    let tpl_json =
                        serde_json::to_string(tpl).unwrap_or_else(|_| "\"\"".to_owned());
                    format!("export default {{ template: {tpl_json} }};\n")
                } else {
                    String::new()
                };
                Ok((code, None, sfc.styles_css, merged_imports, false))
            }
        }
    }

    fn process_module_worklist(
        kind: CanvasKind,
        entry_path: &str,
        file_map: &BTreeMap<String, &CanvasVirtualFile>,
        pending_set: &BTreeSet<String>,
        ext_priority: &'static [&'static str],
        initial_queue: VecDeque<String>,
        allow_pending_fallback: bool,
        emit_code: bool,
        compiled_modules: &mut BTreeMap<String, String>,
        collected_css: &mut Vec<(String, String)>,
        external_imports: &mut Vec<String>,
        pending_demands: &mut BTreeMap<String, PendingModuleDemand>,
        warnings: &mut Vec<String>,
        diagnostics: &mut Vec<CanvasDiagnostic>,
    ) -> bool {
        let mut queue = initial_queue;
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut seen_css: BTreeSet<String> = BTreeSet::new();
        let mut entry_is_async_setup = false;

        while let Some(path) = queue.pop_front() {
            if !visited.insert(path.clone()) {
                continue;
            }
            let Some(file) = file_map.get(&path).copied() else {
                if pending_set.contains(&path) {
                    pending_demands.entry(path).or_default();
                }
                continue;
            };
            let is_pending_target = pending_set.contains(&path);
            if allow_pending_fallback && (file.is_stub || is_pending_target) && file.content.trim().is_empty() {
                pending_demands.entry(path).or_default();
                continue;
            }

            let ext = virtual_path_extension_lower(&path).unwrap_or_default();
            match ext.as_str() {
                "tsx" | "ts" | "jsx" | "js" | "mjs" => {
                    let is_entry = path == entry_path;
                    if is_entry && kind == CanvasKind::React && file.content.trim().is_empty() {
                        if allow_pending_fallback && is_pending_target {
                            pending_demands.entry(path).or_default();
                            continue;
                        }
                        diagnostics.push(single_diagnostic(
                            Some(&path),
                            None,
                            None,
                            "React 入口文件内容不能为空",
                        ));
                        continue;
                    }
                    let mode = LocalImportMode::Resolve {
                        from_path: &path,
                        file_map,
                        pending_set,
                        ext_priority,
                    };
                    let require_default = kind == CanvasKind::React && is_entry;
                    match compile_js_like_file(
                        kind,
                        &path,
                        &ext,
                        &file.content,
                        0,
                        require_default,
                        &mode,
                        emit_code,
                    ) {
                        Ok(compiled) => {
                            for ext_spec in compiled.imports.external_imports {
                                push_unique_string(external_imports, ext_spec);
                            }
                            for target in compiled.imports.local_rewrites.values() {
                                if !visited.contains(target) {
                                    queue.push_back(target.clone());
                                }
                            }
                            if emit_code {
                                if allow_pending_fallback
                                    && (file.is_stub || is_pending_target)
                                    && compiled.code.trim().is_empty()
                                {
                                    pending_demands.entry(path).or_default();
                                } else {
                                    let (rewritten, _) = rewrite_compiled_js_local_imports(
                                        &compiled.code,
                                        &compiled.imports.local_rewrites,
                                        file_map,
                                        pending_set,
                                        pending_demands,
                                    );
                                    compiled_modules.insert(path, rewritten);
                                }
                            }
                        }
                        Err(errs) => {
                            if allow_pending_fallback && is_pending_target {
                                pending_demands.entry(path.clone()).or_default();
                                push_warning(
                                    warnings,
                                    format!("模块 {path} 构建中，已使用占位骨架预览"),
                                );
                            } else {
                                diagnostics.extend(errs);
                            }
                        }
                    }
                }
                "vue" => {
                    if kind != CanvasKind::Vue {
                        diagnostics.push(single_diagnostic(
                            Some(&path),
                            None,
                            None,
                            format!("画布类型 '{kind}' 不支持导入 .vue 单文件组件"),
                        ));
                        continue;
                    }
                    let mode = LocalImportMode::Resolve {
                        from_path: &path,
                        file_map,
                        pending_set,
                        ext_priority,
                    };
                    match compile_vue_file_multifile(&path, &file.content, &mode, emit_code, warnings)
                    {
                        Ok((main_js, internal_script_js, styles_css, collected, is_async)) => {
                            if path == entry_path {
                                entry_is_async_setup = is_async;
                            }
                            for ext_spec in collected.external_imports {
                                push_unique_string(external_imports, ext_spec);
                            }
                            for target in collected.local_rewrites.values() {
                                if !visited.contains(target) {
                                    queue.push_back(target.clone());
                                }
                            }
                            if !styles_css.trim().is_empty() && seen_css.insert(path.clone()) {
                                let mut ancestors = BTreeSet::from([path.clone()]);
                                let expanded = expand_local_css_imports(
                                    &path,
                                    &styles_css,
                                    file_map,
                                    pending_set,
                                    &mut ancestors,
                                    warnings,
                                    diagnostics,
                                );
                                collected_css.push((path.clone(), expanded));
                            }
                            if emit_code {
                                if let Some(inner_js) = internal_script_js {
                                    let (rewritten_inner, _) = rewrite_compiled_js_local_imports(
                                        &inner_js,
                                        &collected.local_rewrites,
                                        file_map,
                                        pending_set,
                                        pending_demands,
                                    );
                                    compiled_modules.insert(
                                        format!("{VUE_SFC_SCRIPT_INTERNAL_PREFIX}{path}"),
                                        rewritten_inner,
                                    );
                                    compiled_modules.insert(path, main_js);
                                } else {
                                    let (rewritten, _) = rewrite_compiled_js_local_imports(
                                        &main_js,
                                        &collected.local_rewrites,
                                        file_map,
                                        pending_set,
                                        pending_demands,
                                    );
                                    compiled_modules.insert(path, rewritten);
                                }
                            }
                        }
                        Err(errs) => {
                            if allow_pending_fallback && is_pending_target {
                                pending_demands.entry(path.clone()).or_default();
                                push_warning(
                                    warnings,
                                    format!("模块 {path} 构建中，已使用占位骨架预览"),
                                );
                            } else {
                                diagnostics.extend(errs);
                            }
                        }
                    }
                }
                "css" => {
                    let mut ancestors = BTreeSet::from([path.clone()]);
                    let expanded = expand_local_css_imports(
                        &path,
                        &file.content,
                        file_map,
                        pending_set,
                        &mut ancestors,
                        warnings,
                        diagnostics,
                    );
                    if seen_css.insert(path.clone()) && !expanded.trim().is_empty() {
                        collected_css.push((path.clone(), expanded.clone()));
                    }
                    if emit_code {
                        let css_json =
                            serde_json::to_string(&expanded).unwrap_or_else(|_| "\"\"".to_owned());
                        compiled_modules.insert(path, format!("export default {css_json};\n"));
                    }
                }
                "json" => match compile_json_module(&path, &file.content) {
                    Ok(js) => {
                        if emit_code {
                            compiled_modules.insert(path, js);
                        }
                    }
                    Err(diag) => {
                        if allow_pending_fallback && is_pending_target {
                            pending_demands.entry(path.clone()).or_default();
                            push_warning(
                                warnings,
                                format!("模块 {path} 构建中，已使用占位骨架预览"),
                            );
                        } else {
                            diagnostics.push(diag);
                        }
                    }
                },
                "svg" => match compile_svg_module(&path, &file.content, warnings) {
                    Ok(js) => {
                        if emit_code {
                            compiled_modules.insert(path, js);
                        }
                    }
                    Err(diag) => {
                        if allow_pending_fallback && is_pending_target {
                            pending_demands.entry(path.clone()).or_default();
                        } else {
                            diagnostics.push(diag);
                        }
                    }
                },
                "html" => {
                    if emit_code && path != entry_path {
                        let html_json = serde_json::to_string(&file.content)
                            .unwrap_or_else(|_| "\"\"".to_owned());
                        compiled_modules.insert(path, format!("export default {html_json};\n"));
                    }
                }
                _ => {
                    diagnostics.push(single_diagnostic(
                        Some(&path),
                        None,
                        None,
                        format!("不支持的画布虚拟文件类型: {path}"),
                    ));
                }
            }
        }

        if emit_code {
            for (pending_path, demand) in pending_demands.iter() {
                if !compiled_modules.contains_key(pending_path) {
                    compiled_modules.insert(
                        pending_path.clone(),
                        synthesize_pending_module(kind, pending_path, demand),
                    );
                    push_warning(
                        warnings,
                        format!("模块 {pending_path} 构建中，已使用占位骨架预览"),
                    );
                }
            }
        }

        entry_is_async_setup
    }

    pub(super) fn compile_app_bundle(
        framework: AppFramework,
        files: &[CanvasVirtualFile],
        entry_file: Option<&str>,
        pending_paths: &[String],
        validate_all_files: bool,
        emit_code: bool,
    ) -> std::result::Result<CompiledAppBundle, (Vec<CanvasDiagnostic>, Vec<String>)> {
        let kind = match framework {
            AppFramework::React => CanvasKind::React,
            AppFramework::Vue => CanvasKind::Vue,
        };
        let ext_priority = match framework {
            AppFramework::React => REACT_EXT_PRIORITY,
            AppFramework::Vue => VUE_EXT_PRIORITY,
        };

        let mut prepared = prepare_bundle(kind, files, entry_file, pending_paths)
            .map_err(|diags| (diags, Vec::new()))?;

        let mut initial_queue = VecDeque::new();
        initial_queue.push_back(prepared.entry_path.clone());
        if validate_all_files {
            for path in prepared.file_map.keys() {
                if path != &prepared.entry_path {
                    initial_queue.push_back(path.clone());
                }
            }
        }

        let mut compiled_modules = BTreeMap::new();
        let mut collected_css = Vec::new();
        let mut external_imports = Vec::new();
        let mut pending_demands = BTreeMap::new();
        if !prepared.file_map.contains_key(&prepared.entry_path)
            && prepared.pending_set.contains(&prepared.entry_path)
        {
            pending_demands.insert(
                prepared.entry_path.clone(),
                PendingModuleDemand {
                    needs_default: true,
                    default_pascal_case: true,
                    named_exports: BTreeSet::new(),
                },
            );
        }
        let mut diagnostics = Vec::new();

        let entry_is_async_setup = process_module_worklist(
            kind,
            &prepared.entry_path,
            &prepared.file_map,
            &prepared.pending_set,
            ext_priority,
            initial_queue,
            !validate_all_files,
            emit_code,
            &mut compiled_modules,
            &mut collected_css,
            &mut external_imports,
            &mut pending_demands,
            &mut prepared.warnings,
            &mut diagnostics,
        );

        if !diagnostics.is_empty() {
            return Err((diagnostics, prepared.warnings));
        }

        let styles_css = collected_css
            .into_iter()
            .map(|(path, css)| format!("/* {path} */\n{css}"))
            .collect::<Vec<_>>()
            .join("\n\n");

        Ok(CompiledAppBundle {
            entry_path: prepared.entry_path,
            virtual_modules: compiled_modules,
            styles_css,
            external_imports,
            warnings: prepared.warnings,
            entry_is_async_setup,
        })
    }

    fn is_blocked_html_meta_http_equiv(tag: &crate::types::ParsedTag<'_>) -> bool {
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

    fn get_tag_attr<'a>(tag: &crate::types::ParsedTag<'a>, name: &str) -> Option<&'a str> {
        tag.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .and_then(|(_, v)| *v)
    }

    fn rewrite_img_src_attr(tag: &crate::types::ParsedTag<'_>, new_src: &str) -> String {
        let mut out = format!("<{}", tag.name);
        for (k, v) in &tag.attrs {
            out.push(' ');
            out.push_str(k);
            if k.eq_ignore_ascii_case("src") {
                out.push_str("=\"");
                out.push_str(new_src);
                out.push('"');
            } else if let Some(val) = v {
                out.push_str("=\"");
                out.push_str(&escape_html_text(&decode_html_entities(val)));
                out.push('"');
            }
        }
        if tag.self_closing {
            out.push_str("/>");
        } else {
            out.push('>');
        }
        out
    }

    pub(crate) fn compile_html_bundle(
        files: &[CanvasVirtualFile],
        entry_file: Option<&str>,
        pending_paths: &[String],
        validate_all_files: bool,
        emit_code: bool,
    ) -> std::result::Result<CompiledHtmlBundle, (Vec<CanvasDiagnostic>, Vec<String>)> {
        let mut prepared = prepare_bundle(CanvasKind::Html, files, entry_file, pending_paths)
            .map_err(|diags| (diags, Vec::new()))?;

        let entry_path = prepared.entry_path.clone();
        let entry_html = match prepared.file_map.get(&entry_path) {
            Some(file) => file.content.clone(),
            None if prepared.pending_set.contains(&entry_path) => {
                let escaped = escape_html_text(&entry_path);
                push_warning(
                    &mut prepared.warnings,
                    format!("入口页面 {entry_path} 构建中，已使用占位骨架预览"),
                );
                format!(
                    "<div style=\"padding:16px;border-radius:10px;border:1px dashed rgba(128,128,128,0.35);background:rgba(128,128,128,0.06);font-size:13px;opacity:0.8\">页面构建中: {escaped}</div>"
                )
            }
            None => {
                return Err((
                    vec![single_diagnostic(
                        Some(&entry_path),
                        None,
                        None,
                        format!("缺少 HTML 入口文件 '{entry_path}'"),
                    )],
                    prepared.warnings,
                ));
            }
        };

        let bytes = entry_html.as_bytes();
        let mut cleaned = String::with_capacity(entry_html.len());
        let mut head_insert_at: Option<usize> = None;
        let mut html_insert_at: Option<usize> = None;
        let mut module_queue: VecDeque<String> = VecDeque::new();
        let mut compiled_modules: BTreeMap<String, String> = BTreeMap::new();
        let mut collected_css: Vec<(String, String)> = Vec::new();
        let mut external_imports: Vec<String> = Vec::new();
        let mut pending_demands: BTreeMap<String, PendingModuleDemand> = BTreeMap::new();
        let mut diagnostics: Vec<CanvasDiagnostic> = Vec::new();
        let mut i = 0usize;

        while i < bytes.len() {
            if bytes[i] != b'<' {
                let next = entry_html[i..].find('<').map_or(bytes.len(), |off| i + off);
                cleaned.push_str(&entry_html[i..next]);
                i = next;
                continue;
            }
            if entry_html[i..].starts_with("<!--") {
                let end = entry_html[i + 4..]
                    .find("-->")
                    .map_or(bytes.len(), |off| i + 4 + off + 3);
                cleaned.push_str(&entry_html[i..end]);
                i = end;
                continue;
            }
            if entry_html[i..].starts_with("<!") || entry_html[i..].starts_with("<?") {
                let end = entry_html[i..].find('>').map_or(bytes.len(), |off| i + off + 1);
                cleaned.push_str(&entry_html[i..end]);
                i = end;
                continue;
            }
            let Some(tag) = parse_markup_tag(&entry_html, i) else {
                cleaned.push('<');
                i += 1;
                continue;
            };
            let tag_start = i;
            let lower = tag.name.to_ascii_lowercase();
            let raw_slice = &entry_html[i..tag.end];
            i = tag.end;

            if !tag.closing && lower == "base" {
                push_warning(&mut prepared.warnings, "已移除 HTML 中的 <base> 标签");
                continue;
            }
            if !tag.closing && lower == "meta" && is_blocked_html_meta_http_equiv(&tag) {
                push_warning(
                    &mut prepared.warnings,
                    "已移除 HTML 中受限的 <meta http-equiv> 指令",
                );
                continue;
            }

            if !tag.closing && lower == "link" {
                let is_stylesheet = get_tag_attr(&tag, "rel").is_some_and(|rel| {
                    decode_html_entities(rel)
                        .split_whitespace()
                        .any(|tok| tok.eq_ignore_ascii_case("stylesheet"))
                });
                if is_stylesheet
                    && let Some(raw_href) = get_tag_attr(&tag, "href")
                {
                    let href = decode_html_entities(raw_href);
                    let trimmed = href.trim();
                    if !trimmed.is_empty() && !is_remote_css_or_html_ref(trimmed) {
                        let line = count_newlines_before(&entry_html, tag_start) + 1;
                        match resolve_relative_virtual_path(
                            &entry_path,
                            trimmed,
                            &prepared.file_map,
                            &prepared.pending_set,
                            &["css"],
                        ) {
                            Ok(resolved) => {
                                if let Some(css_file) = prepared.file_map.get(&resolved) {
                                    let mut ancestors = BTreeSet::from([resolved.clone()]);
                                    let expanded = expand_local_css_imports(
                                        &resolved,
                                        &css_file.content,
                                        &prepared.file_map,
                                        &prepared.pending_set,
                                        &mut ancestors,
                                        &mut prepared.warnings,
                                        &mut diagnostics,
                                    );
                                    if emit_code {
                                        cleaned.push_str("<style>/* ");
                                        cleaned.push_str(&resolved);
                                        cleaned.push_str(" */\n");
                                        cleaned.push_str(&escape_style_closing_tags(&expanded));
                                        cleaned.push_str("</style>");
                                    }
                                } else if prepared.pending_set.contains(&resolved) {
                                    if emit_code {
                                        cleaned.push_str(&format!(
                                            "<!-- pending stylesheet: {resolved} -->"
                                        ));
                                    }
                                }
                            }
                            Err(msg) => {
                                diagnostics.push(single_diagnostic(
                                    Some(&entry_path),
                                    Some(line),
                                    Some(1),
                                    msg,
                                ));
                            }
                        }
                        continue;
                    }
                }
            }

            if !tag.closing && lower == "img"
                && let Some(raw_src) = get_tag_attr(&tag, "src")
            {
                let src = decode_html_entities(raw_src);
                let trimmed = src.trim();
                if !trimmed.is_empty() && !is_remote_css_or_html_ref(trimmed) {
                    if let Ok(resolved) = resolve_relative_virtual_path(
                        &entry_path,
                        trimmed,
                        &prepared.file_map,
                        &prepared.pending_set,
                        &["svg"],
                    ) {
                        if virtual_path_extension_lower(&resolved).as_deref() == Some("svg") {
                            if let Some(svg_file) = prepared.file_map.get(&resolved) {
                                let sanitized = sanitize_svg(&svg_file.content);
                                for w in sanitized.warnings {
                                    push_warning(&mut prepared.warnings, format!("{resolved}: {w}"));
                                }
                                if !sanitized.svg.is_empty() {
                                    let data_uri = format!(
                                        "data:image/svg+xml;base64,{}",
                                        BASE64_STANDARD.encode(sanitized.svg.as_bytes())
                                    );
                                    cleaned.push_str(&rewrite_img_src_attr(&tag, &data_uri));
                                    continue;
                                }
                            } else if prepared.pending_set.contains(&resolved) {
                                cleaned.push_str(&rewrite_img_src_attr(
                                    &tag,
                                    "data:image/svg+xml,%3Csvg%20xmlns='http://www.w3.org/2000/svg'/%3E",
                                ));
                                continue;
                            }
                        }
                    }
                }
            }

            if !tag.closing && !tag.self_closing && lower == "script" {
                let (body_end, close_end) =
                    find_raw_close_tag(&entry_html, i, b"</script").unwrap_or((bytes.len(), bytes.len()));
                let body = &entry_html[i..body_end];
                let body_line_offset = count_newlines_before(&entry_html, i);
                i = close_end;

                let script_type = get_tag_attr(&tag, "type")
                    .map(|v| decode_html_entities(v).trim().to_ascii_lowercase())
                    .unwrap_or_default();
                if script_type == "importmap" {
                    push_warning(
                        &mut prepared.warnings,
                        "已移除 HTML 中的自定义 <script type=\"importmap\">（由沙箱自动托管模块映射）",
                    );
                    continue;
                }
                let is_module = script_type == "module";
                let is_js_script = script_type.is_empty()
                    || is_module
                    || matches!(
                        script_type.as_str(),
                        "text/javascript"
                            | "application/javascript"
                            | "text/ecmascript"
                            | "application/ecmascript"
                    );
                if !is_js_script {
                    cleaned.push_str(raw_slice);
                    cleaned.push_str(body);
                    cleaned.push_str(&entry_html[body_end..close_end]);
                    continue;
                }

                if let Some(raw_src) = get_tag_attr(&tag, "src") {
                    let src = decode_html_entities(raw_src);
                    let trimmed = src.trim();
                    if !trimmed.is_empty() && !is_remote_css_or_html_ref(trimmed) {
                        let line = count_newlines_before(&entry_html, tag_start) + 1;
                        match resolve_relative_virtual_path(
                            &entry_path,
                            trimmed,
                            &prepared.file_map,
                            &prepared.pending_set,
                            HTML_EXT_PRIORITY,
                        ) {
                            Ok(resolved) => {
                                let ext = virtual_path_extension_lower(&resolved).unwrap_or_default();
                                if is_module || matches!(ext.as_str(), "ts" | "tsx" | "jsx" | "mjs") {
                                    module_queue.push_back(resolved.clone());
                                    if emit_code {
                                        let spec_json = serde_json::to_string(&format!(
                                            "{VIRTUAL_MODULE_PREFIX}{resolved}"
                                        ))
                                        .unwrap_or_else(|_| "\"\"".to_owned());
                                        cleaned.push_str(&format!(
                                            "<script type=\"module\">import {spec_json};</script>"
                                        ));
                                    }
                                } else if let Some(script_file) = prepared.file_map.get(&resolved) {
                                    let mode = LocalImportMode::Resolve {
                                        from_path: &resolved,
                                        file_map: &prepared.file_map,
                                        pending_set: &prepared.pending_set,
                                        ext_priority: HTML_EXT_PRIORITY,
                                    };
                                    match compile_js_like_file(
                                        CanvasKind::Html,
                                        &resolved,
                                        &ext,
                                        &script_file.content,
                                        0,
                                        false,
                                        &mode,
                                        emit_code,
                                    ) {
                                        Ok(compiled) => {
                                            if compiled.has_esm {
                                                module_queue.push_back(resolved.clone());
                                                if emit_code {
                                                    let spec_json = serde_json::to_string(&format!(
                                                        "{VIRTUAL_MODULE_PREFIX}{resolved}"
                                                    ))
                                                    .unwrap_or_else(|_| "\"\"".to_owned());
                                                    cleaned.push_str(&format!(
                                                        "<script type=\"module\">import {spec_json};</script>"
                                                    ));
                                                }
                                            } else if emit_code {
                                                cleaned.push_str("<script>");
                                                cleaned.push_str(&escape_script_closing_tags(&compiled.code));
                                                cleaned.push_str("</script>");
                                            }
                                        }
                                        Err(errs) => {
                                            if !validate_all_files
                                                && prepared.pending_set.contains(&resolved)
                                            {
                                                if emit_code {
                                                    cleaned.push_str(&format!(
                                                        "<!-- pending script: {resolved} -->"
                                                    ));
                                                }
                                            } else {
                                                diagnostics.extend(errs);
                                            }
                                        }
                                    }
                                } else if prepared.pending_set.contains(&resolved) {
                                    if emit_code {
                                        cleaned.push_str(&format!(
                                            "<!-- pending script: {resolved} -->"
                                        ));
                                    }
                                }
                            }
                            Err(msg) => {
                                diagnostics.push(single_diagnostic(
                                    Some(&entry_path),
                                    Some(line),
                                    Some(1),
                                    msg,
                                ));
                            }
                        }
                        continue;
                    }
                    cleaned.push_str(raw_slice);
                    cleaned.push_str(body);
                    cleaned.push_str(&entry_html[body_end..close_end]);
                    continue;
                }

                if is_module && !body.trim().is_empty() {
                    let mode = LocalImportMode::Resolve {
                        from_path: &entry_path,
                        file_map: &prepared.file_map,
                        pending_set: &prepared.pending_set,
                        ext_priority: HTML_EXT_PRIORITY,
                    };
                    match compile_js_like_file(
                        CanvasKind::Html,
                        &entry_path,
                        "mjs",
                        body,
                        body_line_offset,
                        false,
                        &mode,
                        emit_code,
                    ) {
                        Ok(compiled) => {
                            for ext_spec in compiled.imports.external_imports {
                                push_unique_string(&mut external_imports, ext_spec);
                            }
                            for target in compiled.imports.local_rewrites.values() {
                                module_queue.push_back(target.clone());
                            }
                            if emit_code {
                                let (rewritten, _) = rewrite_compiled_js_local_imports(
                                    &compiled.code,
                                    &compiled.imports.local_rewrites,
                                    &prepared.file_map,
                                    &prepared.pending_set,
                                    &mut pending_demands,
                                );
                                cleaned.push_str("<script type=\"module\">");
                                cleaned.push_str(&escape_script_closing_tags(&rewritten));
                                cleaned.push_str("</script>");
                            }
                        }
                        Err(errs) => {
                            diagnostics.extend(errs);
                        }
                    }
                    continue;
                }

                cleaned.push_str(raw_slice);
                cleaned.push_str(body);
                cleaned.push_str(&entry_html[body_end..close_end]);
                continue;
            }

            cleaned.push_str(raw_slice);
            if !tag.closing && !tag.self_closing {
                if lower == "head" && head_insert_at.is_none() {
                    head_insert_at = Some(cleaned.len());
                } else if lower == "html" && html_insert_at.is_none() {
                    html_insert_at = Some(cleaned.len());
                } else if lower == "style" {
                    let end =
                        find_raw_close_tag(&entry_html, i, b"</style").map_or(bytes.len(), |(_, e)| e);
                    cleaned.push_str(&entry_html[i..end]);
                    i = end;
                }
            }
        }

        if validate_all_files {
            for path in prepared.file_map.keys() {
                if path != &entry_path {
                    module_queue.push_back(path.clone());
                }
            }
        }

        let _ = process_module_worklist(
            CanvasKind::Html,
            &entry_path,
            &prepared.file_map,
            &prepared.pending_set,
            HTML_EXT_PRIORITY,
            module_queue,
            !validate_all_files,
            emit_code,
            &mut compiled_modules,
            &mut collected_css,
            &mut external_imports,
            &mut pending_demands,
            &mut prepared.warnings,
            &mut diagnostics,
        );

        if !diagnostics.is_empty() {
            return Err((diagnostics, prepared.warnings));
        }

        let extra_css = collected_css
            .into_iter()
            .map(|(path, css)| format!("/* {path} */\n{css}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let base_imports = build_import_map_entries(None, &external_imports);

        Ok(CompiledHtmlBundle {
            cleaned_html: cleaned,
            head_insert_at,
            html_insert_at,
            extra_css,
            base_imports,
            virtual_modules: compiled_modules,
            warnings: prepared.warnings,
        })
    }

    pub(super) fn validate_single_file(
        kind: CanvasKind,
        path: &str,
        content: &str,
        entry_file: Option<&str>,
    ) -> CanvasValidationResult {
        if !kind.supports_multi_file() {
            return CanvasValidationResult::from_diagnostics(
                vec![single_diagnostic(
                    Some(path),
                    None,
                    None,
                    format!("画布类型 '{kind}' 不支持多文件虚拟路径"),
                )],
                Vec::new(),
            );
        }
        let norm_path = match normalize_canvas_virtual_path(path) {
            Ok(p) => p,
            Err(err) => {
                return CanvasValidationResult::from_diagnostics(
                    vec![single_diagnostic(Some(path), None, None, err.to_string())],
                    Vec::new(),
                );
            }
        };
        if content.len() > CANVAS_MAX_CONTENT_BYTES {
            return CanvasValidationResult::from_diagnostics(
                vec![single_diagnostic(
                    Some(&norm_path),
                    None,
                    None,
                    "单文件内容超过 512 KiB 上限",
                )],
                Vec::new(),
            );
        }

        let resolved_entry = entry_file
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| kind.default_entry_file());
        let is_entry = resolved_entry.is_some_and(|e| e == norm_path);
        let ext = virtual_path_extension_lower(&norm_path).unwrap_or_default();
        let mut warnings = Vec::new();

        match ext.as_str() {
            "tsx" | "ts" | "jsx" | "js" | "mjs" => {
                if kind == CanvasKind::React && is_entry && content.trim().is_empty() {
                    return CanvasValidationResult::from_diagnostics(
                        vec![single_diagnostic(
                            Some(&norm_path),
                            None,
                            None,
                            "React 入口文件内容不能为空",
                        )],
                        warnings,
                    );
                }
                let mode = LocalImportMode::SyntaxOnly {
                    from_path: &norm_path,
                };
                match compile_js_like_file(
                    kind,
                    &norm_path,
                    &ext,
                    content,
                    0,
                    kind == CanvasKind::React && is_entry,
                    &mode,
                    false,
                ) {
                    Ok(_) => CanvasValidationResult::ok(warnings),
                    Err(diags) => CanvasValidationResult::from_diagnostics(diags, warnings),
                }
            }
            "vue" => {
                if kind != CanvasKind::Vue {
                    return CanvasValidationResult::from_diagnostics(
                        vec![single_diagnostic(
                            Some(&norm_path),
                            None,
                            None,
                            format!("画布类型 '{kind}' 不支持 .vue 单文件组件"),
                        )],
                        warnings,
                    );
                }
                let mode = LocalImportMode::SyntaxOnly {
                    from_path: &norm_path,
                };
                match compile_vue_file_multifile(&norm_path, content, &mode, false, &mut warnings) {
                    Ok(_) => CanvasValidationResult::ok(warnings),
                    Err(diags) => CanvasValidationResult::from_diagnostics(diags, warnings),
                }
            }
            "json" => match compile_json_module(&norm_path, content) {
                Ok(_) => CanvasValidationResult::ok(warnings),
                Err(diag) => CanvasValidationResult::from_diagnostics(vec![diag], warnings),
            },
            "svg" => match compile_svg_module(&norm_path, content, &mut warnings) {
                Ok(_) => CanvasValidationResult::ok(warnings),
                Err(diag) => CanvasValidationResult::from_diagnostics(vec![diag], warnings),
            },
            "css" => {
                let mut diagnostics = Vec::new();
                let bytes = content.as_bytes();
                let mut i = 0usize;
                while i < bytes.len() {
                    if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        i = content[i + 2..]
                            .find("*/")
                            .map_or(bytes.len(), |off| i + 2 + off + 2);
                        continue;
                    }
                    if i + 7 <= bytes.len() && bytes[i..i + 7].eq_ignore_ascii_case(b"@import") {
                        let end = content[i + 7..]
                            .find(';')
                            .map_or(bytes.len(), |off| i + 7 + off);
                        if let Some((spec, _)) = parse_css_import_specifier(&content[i..end])
                            && !is_remote_css_or_html_ref(&spec)
                            && let Err(msg) = check_local_relative_syntax(&norm_path, &spec)
                        {
                            let line = count_newlines_before(content, i) + 1;
                            diagnostics.push(single_diagnostic(
                                Some(&norm_path),
                                Some(line),
                                Some(1),
                                msg,
                            ));
                        }
                        i = (end + 1).min(bytes.len());
                        continue;
                    }
                    let ch = content[i..].chars().next().expect("valid UTF-8 char");
                    i += ch.len_utf8();
                }
                if diagnostics.is_empty() {
                    CanvasValidationResult::ok(warnings)
                } else {
                    CanvasValidationResult::from_diagnostics(diagnostics, warnings)
                }
            }
            "html" => {
                if kind == CanvasKind::Html && is_entry && content.trim().is_empty() {
                    return CanvasValidationResult::from_diagnostics(
                        vec![single_diagnostic(
                            Some(&norm_path),
                            None,
                            None,
                            "HTML 入口文件内容不能为空",
                        )],
                        warnings,
                    );
                }
                let mut diagnostics = Vec::new();
                let bytes = content.as_bytes();
                let mut i = 0usize;
                while i < bytes.len() {
                    if bytes[i] != b'<' {
                        i = content[i..].find('<').map_or(bytes.len(), |off| i + off);
                        continue;
                    }
                    if content[i..].starts_with("<!--") {
                        i = content[i + 4..]
                            .find("-->")
                            .map_or(bytes.len(), |off| i + 4 + off + 3);
                        continue;
                    }
                    let Some(tag) = parse_markup_tag(content, i) else {
                        i += 1;
                        continue;
                    };
                    let tag_start = i;
                    let lower = tag.name.to_ascii_lowercase();
                    i = tag.end;
                    if !tag.closing && lower == "base" {
                        push_warning(&mut warnings, "已移除 HTML 中的 <base> 标签");
                    } else if !tag.closing
                        && lower == "meta"
                        && is_blocked_html_meta_http_equiv(&tag)
                    {
                        push_warning(&mut warnings, "已移除 HTML 中受限的 <meta http-equiv> 指令");
                    } else if !tag.closing && lower == "link" {
                        let is_stylesheet = get_tag_attr(&tag, "rel").is_some_and(|rel| {
                            decode_html_entities(rel)
                                .split_whitespace()
                                .any(|tok| tok.eq_ignore_ascii_case("stylesheet"))
                        });
                        if is_stylesheet
                            && let Some(raw_href) = get_tag_attr(&tag, "href")
                        {
                            let href = decode_html_entities(raw_href);
                            let trimmed = href.trim();
                            if !trimmed.is_empty()
                                && !is_remote_css_or_html_ref(trimmed)
                                && let Err(msg) = check_local_relative_syntax(&norm_path, trimmed)
                            {
                                let line = count_newlines_before(content, tag_start) + 1;
                                diagnostics.push(single_diagnostic(
                                    Some(&norm_path),
                                    Some(line),
                                    Some(1),
                                    msg,
                                ));
                            }
                        }
                    } else if !tag.closing && !tag.self_closing && lower == "script" {
                        let (body_end, close_end) = find_raw_close_tag(content, i, b"</script")
                            .unwrap_or((bytes.len(), bytes.len()));
                        let body = &content[i..body_end];
                        let body_line_offset = count_newlines_before(content, i);
                        i = close_end;
                        let script_type = get_tag_attr(&tag, "type")
                            .map(|v| decode_html_entities(v).trim().to_ascii_lowercase())
                            .unwrap_or_default();
                        if let Some(raw_src) = get_tag_attr(&tag, "src") {
                            let src = decode_html_entities(raw_src);
                            let trimmed = src.trim();
                            if !trimmed.is_empty()
                                && !is_remote_css_or_html_ref(trimmed)
                                && let Err(msg) = check_local_relative_syntax(&norm_path, trimmed)
                            {
                                let line = count_newlines_before(content, tag_start) + 1;
                                diagnostics.push(single_diagnostic(
                                    Some(&norm_path),
                                    Some(line),
                                    Some(1),
                                    msg,
                                ));
                            }
                        } else if script_type == "module" && !body.trim().is_empty() {
                            let mode = LocalImportMode::SyntaxOnly {
                                from_path: &norm_path,
                            };
                            if let Err(errs) = compile_js_like_file(
                                CanvasKind::Html,
                                &norm_path,
                                "mjs",
                                body,
                                body_line_offset,
                                false,
                                &mode,
                                false,
                            ) {
                                diagnostics.extend(errs);
                            }
                        }
                    } else if !tag.closing && !tag.self_closing && lower == "style" {
                        i = find_raw_close_tag(content, i, b"</style")
                            .map_or(bytes.len(), |(_, e)| e);
                    }
                }
                if diagnostics.is_empty() {
                    CanvasValidationResult::ok(warnings)
                } else {
                    CanvasValidationResult::from_diagnostics(diagnostics, warnings)
                }
            }
            _ => CanvasValidationResult::from_diagnostics(
                vec![single_diagnostic(
                    Some(&norm_path),
                    None,
                    None,
                    format!("不支持的画布虚拟文件类型: {norm_path}"),
                )],
                warnings,
            ),
        }
    }

    pub(super) fn validate_bundle(
        kind: CanvasKind,
        files: &[CanvasVirtualFile],
        entry_file: Option<&str>,
        pending_paths: &[String],
    ) -> CanvasValidationResult {
        match kind {
            CanvasKind::React => match compile_app_bundle(
                AppFramework::React,
                files,
                entry_file,
                pending_paths,
                true,
                false,
            ) {
                Ok(out) => CanvasValidationResult::ok(out.warnings),
                Err((diags, warnings)) => CanvasValidationResult::from_diagnostics(diags, warnings),
            },
            CanvasKind::Vue => match compile_app_bundle(
                AppFramework::Vue,
                files,
                entry_file,
                pending_paths,
                true,
                false,
            ) {
                Ok(out) => CanvasValidationResult::ok(out.warnings),
                Err((diags, warnings)) => CanvasValidationResult::from_diagnostics(diags, warnings),
            },
            CanvasKind::Html => {
                match compile_html_bundle(files, entry_file, pending_paths, true, false) {
                    Ok(out) => CanvasValidationResult::ok(out.warnings),
                    Err((diags, warnings)) => {
                        CanvasValidationResult::from_diagnostics(diags, warnings)
                    }
                }
            }
            _ => CanvasValidationResult::from_diagnostics(
                vec![single_diagnostic(
                    None,
                    None,
                    None,
                    format!("画布类型 '{kind}' 不支持多文件虚拟工程校验"),
                )],
                Vec::new(),
            ),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use oxc_impl::compile_html_bundle;

/// Validates a single virtual file inside a multi-file `react`, `vue`, or `html` canvas.
///
/// Allows local `./` and `../` relative imports while validating virtual path rules, size limits,
/// OXC syntax/semantics/transforms, JSON parsing, SVG sanitization, and React entry default export.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub fn validate_canvas_single_file(
    kind: CanvasKind,
    path: &str,
    content: &str,
    entry_file: Option<&str>,
) -> CanvasValidationResult {
    oxc_impl::validate_single_file(kind, path, content, entry_file)
}

/// Validates a complete multi-file `react`, `vue`, or `html` virtual bundle via OXC cross-file
/// compilation and local import graph resolution.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub fn validate_canvas_bundle(
    kind: CanvasKind,
    files: &[CanvasVirtualFile],
    entry_file: Option<&str>,
    pending_paths: &[String],
) -> CanvasValidationResult {
    oxc_impl::validate_bundle(kind, files, entry_file, pending_paths)
}

/// Compiles a multi-file React 19 virtual bundle via OXC and wraps it in a Blob URL + importmap
/// WebView sandbox document, synthesizing safe skeleton placeholders for `pending_paths`.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub fn wrap_react_sandbox_files(
    files: &[CanvasVirtualFile],
    entry_file: Option<&str>,
    theme: CanvasTheme,
    pending_paths: &[String],
) -> WrappedAppSandbox {
    match oxc_impl::compile_app_bundle(
        AppFramework::React,
        files,
        entry_file,
        pending_paths,
        false,
        true,
    ) {
        Ok(compiled) => WrappedAppSandbox {
            ok: true,
            html: assemble_react_bundle_html(
                theme,
                &compiled.entry_path,
                &compiled.virtual_modules,
                &compiled.styles_css,
                &compiled.external_imports,
            ),
            error: None,
            warnings: compiled.warnings,
        },
        Err((diags, warnings)) => {
            let validation = CanvasValidationResult::from_diagnostics(diags, warnings);
            let msg = validation
                .error
                .unwrap_or_else(|| "ERR_CANVAS_COMPILE: React 多文件编译失败".to_owned());
            WrappedAppSandbox {
                ok: false,
                html: compile_error_html(AppFramework::React, theme, &msg),
                error: Some(msg),
                warnings: validation.warnings,
            }
        }
    }
}

/// Compiles a multi-file Vue 3 SFC virtual bundle via OXC and wraps it in a Blob URL + importmap
/// WebView sandbox document, synthesizing safe skeleton placeholders for `pending_paths`.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub fn wrap_vue_sandbox_files(
    files: &[CanvasVirtualFile],
    entry_file: Option<&str>,
    theme: CanvasTheme,
    pending_paths: &[String],
) -> WrappedAppSandbox {
    match oxc_impl::compile_app_bundle(
        AppFramework::Vue,
        files,
        entry_file,
        pending_paths,
        false,
        true,
    ) {
        Ok(compiled) => WrappedAppSandbox {
            ok: true,
            html: assemble_vue_bundle_html(
                theme,
                &compiled.entry_path,
                &compiled.virtual_modules,
                &compiled.styles_css,
                &compiled.external_imports,
                compiled.entry_is_async_setup,
            ),
            error: None,
            warnings: compiled.warnings,
        },
        Err((diags, warnings)) => {
            let validation = CanvasValidationResult::from_diagnostics(diags, warnings);
            let msg = validation
                .error
                .unwrap_or_else(|| "ERR_CANVAS_COMPILE: Vue 多文件编译失败".to_owned());
            WrappedAppSandbox {
                ok: false,
                html: compile_error_html(AppFramework::Vue, theme, &msg),
                error: Some(msg),
                warnings: validation.warnings,
            }
        }
    }
}

/// Validates a React TSX/JSX canvas source using OXC syntax, semantic, transform, and import checks.
///
/// # Errors
/// Returns an `ERR_CANVAS_COMPILE:`-prefixed error describing syntax, transform, or import
/// violations with 1-based line and column numbers.
#[cfg(not(target_arch = "wasm32"))]
pub fn validate_react_canvas(source: &str) -> Result<Vec<String>> {
    Ok(oxc_impl::compile_react(source, false)?.warnings)
}

/// Validates a Vue 3 SFC or JS/TS canvas source using OXC syntax, semantic, transform, and import checks.
///
/// # Errors
/// Returns an `ERR_CANVAS_COMPILE:`-prefixed error describing SFC block, syntax, transform, or
/// import violations with 1-based line and column numbers.
#[cfg(not(target_arch = "wasm32"))]
pub fn validate_vue_canvas(source: &str) -> Result<Vec<String>> {
    Ok(oxc_impl::compile_vue(source, false)?.warnings)
}

/// Compiles React 19 TSX/JSX source via OXC and wraps it in a CDN-backed WebView sandbox document.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub fn wrap_react_sandbox(source: &str, theme: CanvasTheme) -> WrappedAppSandbox {
    match oxc_impl::compile_react(source, true) {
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
    match oxc_impl::compile_vue(source, true) {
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
pub fn validate_canvas_single_file(
    _kind: CanvasKind,
    path: &str,
    _content: &str,
    _entry_file: Option<&str>,
) -> CanvasValidationResult {
    CanvasValidationResult::from_diagnostics(
        vec![CanvasDiagnostic {
            file_path: Some(path.to_owned()),
            line: None,
            column: None,
            message: "wasm32 目标未启用原生 OXC 编译引擎".to_owned(),
        }],
        Vec::new(),
    )
}

/// Stub for `wasm32` targets where OXC is excluded from compilation.
#[cfg(target_arch = "wasm32")]
#[must_use]
pub fn validate_canvas_bundle(
    _kind: CanvasKind,
    _files: &[CanvasVirtualFile],
    _entry_file: Option<&str>,
    _pending_paths: &[String],
) -> CanvasValidationResult {
    CanvasValidationResult::from_diagnostics(
        vec![CanvasDiagnostic {
            file_path: None,
            line: None,
            column: None,
            message: "wasm32 目标未启用原生 OXC 编译引擎".to_owned(),
        }],
        Vec::new(),
    )
}

/// Stub for `wasm32` targets where OXC is excluded from compilation.
#[cfg(target_arch = "wasm32")]
#[must_use]
pub fn wrap_react_sandbox_files(
    _files: &[CanvasVirtualFile],
    _entry_file: Option<&str>,
    theme: CanvasTheme,
    _pending_paths: &[String],
) -> WrappedAppSandbox {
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
pub fn wrap_vue_sandbox_files(
    _files: &[CanvasVirtualFile],
    _entry_file: Option<&str>,
    theme: CanvasTheme,
    _pending_paths: &[String],
) -> WrappedAppSandbox {
    let msg = "ERR_CANVAS_COMPILE: wasm32 目标未启用原生 OXC 编译引擎".to_owned();
    WrappedAppSandbox {
        ok: false,
        html: compile_error_html(AppFramework::Vue, theme, &msg),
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
