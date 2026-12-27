//! Single-pass whitelist SVG sanitizer for native `<Image>` rendering.

use crate::types::{
    ParsedTag, SanitizedSvg, decode_html_entities, parse_entity, parse_markup_tag, push_warning,
};

fn escape_xml_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    let bytes = raw.as_bytes();
    while i < bytes.len() {
        match bytes[i] {
            b'<' => {
                out.push_str("&lt;");
                i += 1;
            }
            b'>' => {
                out.push_str("&gt;");
                i += 1;
            }
            b'&' => {
                if let Some((_, consumed)) = parse_entity(&raw[i..]) {
                    out.push_str(&raw[i..i + consumed]);
                    i += consumed;
                } else {
                    out.push_str("&amp;");
                    i += 1;
                }
            }
            _ => {
                let ch = raw[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

fn normalize_scheme_probe(value: &str) -> String {
    decode_html_entities(value)
        .chars()
        .filter(|ch| !ch.is_ascii_control() && !ch.is_whitespace())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

fn is_safe_svg_fragment_href(value: &str) -> bool {
    let decoded = decode_html_entities(value);
    let trimmed = decoded.trim();
    if !trimmed.starts_with('#') || trimmed.len() <= 1 {
        return false;
    }
    !trimmed.contains(':') && !trimmed.contains("//") && !trimmed.contains('\\')
}

fn is_safe_svg_raster_data_url(value: &str) -> bool {
    let probe = normalize_scheme_probe(value);
    probe.starts_with("data:image/png;base64,")
        || probe.starts_with("data:image/jpeg;base64,")
        || probe.starts_with("data:image/jpg;base64,")
        || probe.starts_with("data:image/gif;base64,")
        || probe.starts_with("data:image/webp;base64,")
}

fn strip_css_comments(css: &str) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        let ch = css[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn sanitize_css_urls(css: &str, warnings: &mut Vec<String>) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 4 <= bytes.len() && bytes[i..i + 4].eq_ignore_ascii_case(b"url(") {
            let start = i + 4;
            let mut end = start;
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
                } else if b == b'\'' || b == b'"' {
                    quote = Some(b);
                } else if b == b')' {
                    break;
                }
                end += 1;
            }
            let inner = css[start..end].trim().trim_matches(|c| c == '"' || c == '\'');
            if is_safe_svg_fragment_href(inner) {
                let close = usize::from(end < bytes.len());
                out.push_str(&css[i..end + close]);
            } else {
                push_warning(warnings, "已移除 SVG 样式中的外部或非局部 url() 引用");
                out.push_str("none");
            }
            i = (end + usize::from(end < bytes.len())).min(bytes.len());
            continue;
        }
        let ch = css[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn sanitize_svg_css(raw_css: &str, warnings: &mut Vec<String>) -> String {
    let no_comments = strip_css_comments(raw_css);
    let url_clean = sanitize_css_urls(&no_comments, warnings);
    let mut out = String::with_capacity(url_clean.len());
    for line in url_clean.split(';') {
        let probe = normalize_scheme_probe(line);
        if probe.contains("@import")
            || probe.contains("expression(")
            || probe.contains("javascript:")
            || probe.contains("vbscript:")
            || probe.contains("behavior:")
            || probe.contains("-moz-binding")
        {
            push_warning(warnings, "已移除 SVG 样式中的不安全规则");
            continue;
        }
        if !out.is_empty() {
            out.push(';');
        }
        out.push_str(line);
    }
    out.replace("</", "<\\/")
}

fn is_svg_blocked_subtree_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "foreignobject"
            | "iframe"
            | "object"
            | "embed"
            | "applet"
            | "audio"
            | "video"
            | "canvas"
            | "form"
            | "input"
            | "button"
            | "textarea"
            | "select"
            | "link"
            | "meta"
            | "base"
            | "animate"
            | "animatemotion"
            | "animatetransform"
            | "set"
            | "handler"
            | "listener"
            | "feimage"
    )
}

fn is_svg_allowed_tag(tag: &str) -> bool {
    matches!(
        tag,
        "svg"
            | "g"
            | "defs"
            | "symbol"
            | "switch"
            | "a"
            | "title"
            | "desc"
            | "path"
            | "rect"
            | "circle"
            | "ellipse"
            | "line"
            | "polyline"
            | "polygon"
            | "marker"
            | "clippath"
            | "mask"
            | "pattern"
            | "lineargradient"
            | "radialgradient"
            | "stop"
            | "use"
            | "text"
            | "tspan"
            | "textpath"
            | "image"
            | "filter"
            | "fegaussianblur"
            | "feoffset"
            | "feblend"
            | "fecolormatrix"
            | "fecomponenttransfer"
            | "fefuncr"
            | "fefuncg"
            | "fefuncb"
            | "fefunca"
            | "fecomposite"
            | "fedropshadow"
            | "feflood"
            | "femerge"
            | "femergenode"
            | "femorphology"
            | "fespecularlighting"
            | "fediffuselighting"
            | "fepointlight"
            | "fedistantlight"
            | "fespotlight"
            | "feturbulence"
            | "fedisplacementmap"
            | "feconvolvematrix"
    )
}

fn is_svg_allowed_attr(attr: &str) -> bool {
    if attr.starts_with("aria-") || attr.starts_with("data-") {
        return true;
    }
    matches!(
        attr,
        "id" | "class"
            | "role"
            | "tabindex"
            | "lang"
            | "xml:space"
            | "xmlns"
            | "xmlns:xlink"
            | "viewbox"
            | "preserveaspectratio"
            | "width"
            | "height"
            | "x"
            | "y"
            | "x1"
            | "y1"
            | "x2"
            | "y2"
            | "cx"
            | "cy"
            | "r"
            | "rx"
            | "ry"
            | "fx"
            | "fy"
            | "fr"
            | "d"
            | "points"
            | "pathlength"
            | "transform"
            | "transform-origin"
            | "fill"
            | "fill-opacity"
            | "fill-rule"
            | "stroke"
            | "stroke-opacity"
            | "stroke-width"
            | "stroke-linecap"
            | "stroke-linejoin"
            | "stroke-miterlimit"
            | "stroke-dasharray"
            | "stroke-dashoffset"
            | "opacity"
            | "color"
            | "display"
            | "visibility"
            | "overflow"
            | "paint-order"
            | "vector-effect"
            | "shape-rendering"
            | "text-rendering"
            | "image-rendering"
            | "color-interpolation"
            | "color-interpolation-filters"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "font-variant"
            | "text-anchor"
            | "text-decoration"
            | "dominant-baseline"
            | "alignment-baseline"
            | "baseline-shift"
            | "letter-spacing"
            | "word-spacing"
            | "dx"
            | "dy"
            | "rotate"
            | "textlength"
            | "lengthadjust"
            | "startoffset"
            | "method"
            | "spacing"
            | "offset"
            | "stop-color"
            | "stop-opacity"
            | "gradientunits"
            | "gradienttransform"
            | "spreadmethod"
            | "patternunits"
            | "patterncontentunits"
            | "patterntransform"
            | "clip-path"
            | "clip-rule"
            | "clippathunits"
            | "mask"
            | "maskunits"
            | "maskcontentunits"
            | "marker"
            | "marker-start"
            | "marker-mid"
            | "marker-end"
            | "markerwidth"
            | "markerheight"
            | "markerunits"
            | "refx"
            | "refy"
            | "orient"
            | "filter"
            | "filterunits"
            | "primitiveunits"
            | "stddeviation"
            | "in"
            | "in2"
            | "result"
            | "mode"
            | "type"
            | "values"
            | "operator"
            | "k1"
            | "k2"
            | "k3"
            | "k4"
            | "radius"
            | "scale"
            | "edgemode"
            | "flood-color"
            | "flood-opacity"
            | "lighting-color"
            | "style"
            | "href"
            | "xlink:href"
            | "version"
            | "focusable"
    )
}

fn sanitize_svg_attr(
    tag_lower: &str,
    name: &str,
    value: Option<&str>,
    warnings: &mut Vec<String>,
) -> Option<(String, String)> {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("on") && lower.len() > 2 {
        push_warning(warnings, "已移除 SVG 事件处理器属性");
        return None;
    }
    if matches!(
        lower.as_str(),
        "srcdoc" | "formaction" | "ping" | "dynsrc" | "lowsrc"
    ) {
        push_warning(warnings, format!("已移除不安全的 SVG 属性 {lower}"));
        return None;
    }
    if !is_svg_allowed_attr(&lower) {
        return None;
    }
    let val = value.unwrap_or("");
    if lower == "xmlns" {
        if val.trim() == "http://www.w3.org/2000/svg" {
            return Some((name.to_owned(), "http://www.w3.org/2000/svg".to_owned()));
        }
        push_warning(warnings, "已移除非标准 SVG xmlns 属性");
        return None;
    }
    if lower == "xmlns:xlink" {
        if val.trim() == "http://www.w3.org/1999/xlink" {
            return Some((
                name.to_owned(),
                "http://www.w3.org/1999/xlink".to_owned(),
            ));
        }
        push_warning(warnings, "已移除非标准 SVG xmlns:xlink 属性");
        return None;
    }
    if lower == "href" || lower == "xlink:href" {
        let allowed = if tag_lower == "image" {
            is_safe_svg_raster_data_url(val)
        } else if matches!(
            tag_lower,
            "use" | "textpath" | "lineargradient" | "radialgradient" | "pattern" | "filter" | "a"
        ) {
            is_safe_svg_fragment_href(val)
        } else {
            false
        };
        if allowed {
            return Some((name.to_owned(), decode_html_entities(val).trim().to_owned()));
        }
        push_warning(warnings, "已移除不安全的 SVG 外部或脚本引用");
        return None;
    }
    if lower == "style" {
        let cleaned = sanitize_svg_css(&decode_html_entities(val), warnings);
        let trimmed = cleaned.trim();
        return (!trimmed.is_empty()).then(|| (name.to_owned(), trimmed.to_owned()));
    }
    let probe = normalize_scheme_probe(val);
    if probe.contains("javascript:")
        || probe.contains("vbscript:")
        || probe.contains("expression(")
    {
        push_warning(warnings, "已移除 SVG 属性中的脚本表达式");
        return None;
    }
    if probe.contains("url(") {
        let cleaned = sanitize_css_urls(&decode_html_entities(val), warnings);
        return Some((name.to_owned(), cleaned));
    }
    Some((name.to_owned(), decode_html_entities(val)))
}

fn skip_doctype_or_decl(raw: &str, start: usize) -> usize {
    let bytes = raw.as_bytes();
    let mut i = start + 2;
    let mut bracket_depth = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'[' {
            bracket_depth += 1;
        } else if b == b']' && bracket_depth > 0 {
            bracket_depth -= 1;
        } else if b == b'>' && bracket_depth == 0 {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn emit_sanitized_svg_open_tag(
    out: &mut String,
    tag: &ParsedTag<'_>,
    lower: &str,
    warnings: &mut Vec<String>,
) {
    out.push('<');
    out.push_str(tag.name);
    let mut has_xmlns = false;
    for (attr_name, attr_val) in &tag.attrs {
        if let Some((k, v)) = sanitize_svg_attr(lower, attr_name, *attr_val, warnings) {
            if k.eq_ignore_ascii_case("xmlns") {
                has_xmlns = true;
            }
            out.push(' ');
            out.push_str(&k);
            out.push_str("=\"");
            out.push_str(&escape_xml_attr(&v));
            out.push('"');
        }
    }
    if lower == "svg" && !has_xmlns {
        out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
    }
    if tag.self_closing {
        out.push_str("/>");
    } else {
        out.push('>');
    }
}

fn handle_svg_tag(
    tag: &ParsedTag<'_>,
    out: &mut String,
    warnings: &mut Vec<String>,
    skip_stack: &mut Vec<String>,
    in_style: &mut bool,
    style_buf: &mut String,
) {
    let lower = tag.name.to_ascii_lowercase();
    if *in_style {
        if tag.closing && lower == "style" {
            let cleaned = sanitize_svg_css(style_buf, warnings);
            style_buf.clear();
            *in_style = false;
            if !cleaned.trim().is_empty() {
                out.push_str("<style>");
                out.push_str(&cleaned);
                out.push_str("</style>");
            }
        }
        return;
    }
    if !skip_stack.is_empty() {
        if tag.closing {
            if let Some(pos) = skip_stack.iter().rposition(|name| name == &lower) {
                skip_stack.truncate(pos);
            }
        } else if !tag.self_closing && skip_stack.last().is_some_and(|name| name == &lower) {
            skip_stack.push(lower);
        }
        return;
    }
    if is_svg_blocked_subtree_tag(&lower) {
        push_warning(warnings, format!("已移除不安全的 SVG 标签 <{lower}>"));
        if !tag.closing && !tag.self_closing {
            skip_stack.push(lower);
        }
        return;
    }
    if lower == "style" {
        if !tag.closing && !tag.self_closing {
            *in_style = true;
            style_buf.clear();
        }
        return;
    }
    if !is_svg_allowed_tag(&lower) {
        push_warning(warnings, format!("已过滤不支持的 SVG 标签 <{lower}>"));
        return;
    }
    if tag.closing {
        out.push_str("</");
        out.push_str(tag.name);
        out.push('>');
        return;
    }
    emit_sanitized_svg_open_tag(out, tag, &lower, warnings);
}

/// Sanitizes SVG markup using a single-pass, non-backtracking whitelist scanner.
///
/// Strips unsafe elements (`<script>`, `<foreignObject>`, embedded objects/media/forms),
/// `on*` event attributes, DTD/entity declarations, external `href`/`xlink:href` URLs,
/// and non-local CSS `url(...)` rules while preserving safe vector geometry and styling.
#[must_use]
pub fn sanitize_svg(raw: &str) -> SanitizedSvg {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut warnings = Vec::new();
    let mut skip_stack: Vec<String> = Vec::new();
    let mut in_style = false;
    let mut style_buf = String::new();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let next = raw[i..].find('<').map_or(bytes.len(), |off| i + off);
            let text = &raw[i..next];
            if in_style {
                style_buf.push_str(text);
            } else if skip_stack.is_empty() {
                out.push_str(&escape_xml_text(text));
            }
            i = next;
            continue;
        }
        if raw[i..].starts_with("<!--") {
            i = raw[i + 4..]
                .find("-->")
                .map_or(bytes.len(), |off| i + 4 + off + 3);
            continue;
        }
        if raw[i..].starts_with("<![CDATA[") {
            let end = raw[i + 9..]
                .find("]]>")
                .map_or(bytes.len(), |off| i + 9 + off);
            let cdata = &raw[i + 9..end];
            if in_style {
                style_buf.push_str(cdata);
            } else if skip_stack.is_empty() {
                out.push_str(&escape_xml_text(cdata));
            }
            i = (end + 3).min(bytes.len());
            continue;
        }
        if raw[i..].starts_with("<?") {
            i = raw[i + 2..]
                .find("?>")
                .map_or(bytes.len(), |off| i + 2 + off + 2);
            continue;
        }
        if raw[i..].starts_with("<!") {
            push_warning(&mut warnings, "已移除 SVG DOCTYPE/实体声明");
            i = skip_doctype_or_decl(raw, i);
            continue;
        }
        let Some(tag) = parse_markup_tag(raw, i) else {
            if skip_stack.is_empty() && !in_style {
                out.push_str("&lt;");
            }
            i += 1;
            continue;
        };
        i = tag.end;
        handle_svg_tag(
            &tag,
            &mut out,
            &mut warnings,
            &mut skip_stack,
            &mut in_style,
            &mut style_buf,
        );
    }

    SanitizedSvg {
        svg: out.trim().to_owned(),
        warnings,
    }
}
