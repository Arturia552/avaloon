//! OXC-powered React 19 TSX/JSX and Vue 3 SFC compilation, import validation,
//! and CDN-backed WebView sandbox HTML shell builders.

use crate::sandbox::{
    BridgeSandboxKind, SANDBOX_CDN_TIMEOUT_MS, SANDBOX_IS_CDN_ERROR_JS,
    sandbox_monitor_bridge_script, sandbox_storage_isolation_script,
};
use crate::types::{
    CANVAS_APP_SANDBOX_CSP, CANVAS_MAX_CONTENT_BYTES, CanvasTheme, WrappedAppSandbox,
    escape_html_text, json_for_script_tag,
};
use anyhow::{Result, bail, ensure};
use serde_json::json;
use std::collections::BTreeMap;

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

fn check_import_specifier(specifier: &str) -> std::result::Result<(), String> {
    let trimmed = specifier.trim();
    if trimmed.is_empty() {
        return Err("导入路径不能为空".to_owned());
    }
    if trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
    {
        return Err(format!(
            "单文件画布不支持本地相对或绝对路径导入 '{trimmed}'，请内联组件或使用 npm 包名"
        ));
    }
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

fn build_import_map_json(framework: AppFramework, imports: &[String]) -> String {
    let mut map = core_import_map(framework);
    let external = framework.external_query();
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
        map.insert(
            spec.clone(),
            format!("https://esm.sh/{spec}?external={external}"),
        );
    }

    json_for_script_tag(&json!({ "imports": map }))
}

fn escape_style_closing_tags(css: &str) -> String {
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

fn app_sandbox_head(
    framework: AppFramework,
    theme: CanvasTheme,
    import_map_json: &str,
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
<script type=\"importmap\">{import_map_json}</script>\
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

fn compile_error_html(framework: AppFramework, theme: CanvasTheme, error: &str) -> String {
    let (scheme, bg, fg, err_bg, err_fg, border) = match theme {
        CanvasTheme::Light => ("light", "#f6f5f1", "#1e201f", "#fdf2f1", "#a83b32", "#f2c9c4"),
        CanvasTheme::Dark => ("dark", "#141514", "#ecebe6", "#2d1c1b", "#e28479", "#59302c"),
    };
    let title = format!("{} 编译失败", framework.label());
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

fn assemble_react_html(theme: CanvasTheme, compiled_js: &str, imports: &[String]) -> String {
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

#[cfg(not(target_arch = "wasm32"))]
mod oxc_impl {
    use super::*;
    use crate::types::{find_raw_close_tag, parse_markup_tag, push_warning};
    use oxc_allocator::{Allocator, ArenaVec};
    use oxc_ast::{
        AstKind,
        ast::{
            ArrayPattern, ArrayPatternElement, BindingPattern, Declaration, Expression,
            ImportDeclarationSpecifier, ObjectPattern, Program, Statement,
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
pub fn wrap_vue_sandbox(_source: &str, theme: CanvasTheme) -> WrappedAppSandbox {
    let msg = "ERR_CANVAS_COMPILE: wasm32 目标未启用原生 OXC 编译引擎".to_owned();
    WrappedAppSandbox {
        ok: false,
        html: compile_error_html(AppFramework::Vue, theme, &msg),
        error: Some(msg),
        warnings: Vec::new(),
    }
}
