//! Declarative chart JSON validation, cleaning, LTTB downsampling, and domain precomputation.

use crate::types::{
    CHART_DOWNSAMPLE_THRESHOLD, ChartType, NormalizedChartSpec, NormalizedSankeyLink,
    PreparedChartSpec,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    str::FromStr,
};

fn opt_nonempty_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn value_as_finite_f64(value: Option<&Value>) -> Option<f64> {
    let raw = value?;
    match raw {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

fn value_as_label(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn downsample_lttb<T: Clone>(points: &[(f64, f64, T)], threshold: usize) -> Vec<T> {
    if points.len() <= threshold || threshold < 3 {
        return points.iter().map(|(_, _, item)| item.clone()).collect();
    }
    let mut sampled = Vec::with_capacity(threshold);
    sampled.push(points[0].2.clone());
    let bucket_size = (points.len() - 2) as f64 / (threshold - 2) as f64;
    let mut a_idx = 0usize;

    for i in 0..(threshold - 2) {
        let avg_start = (((i + 1) as f64) * bucket_size).floor() as usize + 1;
        let avg_end = ((((i + 2) as f64) * bucket_size).floor() as usize + 1).min(points.len());
        let avg_slice = &points[avg_start..avg_end];
        let (avg_x, avg_y) = if avg_slice.is_empty() {
            (points[points.len() - 1].0, points[points.len() - 1].1)
        } else {
            let len = avg_slice.len() as f64;
            let sx: f64 = avg_slice.iter().map(|(x, _, _)| *x).sum();
            let sy: f64 = avg_slice.iter().map(|(_, y, _)| *y).sum();
            (sx / len, sy / len)
        };

        let range_start = ((i as f64) * bucket_size).floor() as usize + 1;
        let range_end =
            ((((i + 1) as f64) * bucket_size).floor() as usize + 1).min(points.len() - 1);
        let (ax, ay, _) = &points[a_idx];
        let mut best_area = -1.0f64;
        let mut best_idx = range_start.min(points.len() - 1);
        for (idx, (px, py, _)) in points.iter().enumerate().take(range_end).skip(range_start) {
            let area = ((ax - avg_x) * (py - ay) - (ax - px) * (avg_y - ay)).abs() * 0.5;
            if area > best_area {
                best_area = area;
                best_idx = idx;
            }
        }
        sampled.push(points[best_idx].2.clone());
        a_idx = best_idx;
    }
    sampled.push(points[points.len() - 1].2.clone());
    sampled
}

fn downsample_stride<T: Clone>(items: &[T], threshold: usize) -> Vec<T> {
    if items.len() <= threshold || threshold < 2 {
        return items.to_vec();
    }
    let mut out = Vec::with_capacity(threshold);
    let last = items.len() - 1;
    let step = last as f64 / (threshold - 1) as f64;
    for i in 0..threshold {
        let idx = if i + 1 == threshold {
            last
        } else {
            ((i as f64) * step).round() as usize
        };
        out.push(items[idx.min(last)].clone());
    }
    out
}

fn pad_numeric_domain(mut min_v: f64, mut max_v: f64, anchor_zero: bool) -> [f64; 2] {
    if anchor_zero {
        if min_v > 0.0 {
            min_v = 0.0;
        }
        if max_v < 0.0 {
            max_v = 0.0;
        }
    }
    if (max_v - min_v).abs() < f64::EPSILON {
        let pad = if min_v == 0.0 {
            1.0
        } else {
            min_v.abs() * 0.1
        };
        [min_v - pad, max_v + pad]
    } else {
        [min_v, max_v]
    }
}

fn detect_sankey_cycle(node_count: usize, links: &[NormalizedSankeyLink]) -> bool {
    let mut indegree = vec![0usize; node_count];
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for link in links {
        if link.source == link.target {
            return true;
        }
        adj[link.source].push(link.target);
        indegree[link.target] += 1;
    }
    let mut queue = VecDeque::new();
    for (idx, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            queue.push_back(idx);
        }
    }
    let mut visited = 0usize;
    while let Some(node) = queue.pop_front() {
        visited += 1;
        for &next in &adj[node] {
            indegree[next] -= 1;
            if indegree[next] == 0 {
                queue.push_back(next);
            }
        }
    }
    visited != node_count
}

struct CartesianRow {
    orig_idx: usize,
    x_num: Option<f64>,
    y_val: f64,
    series: String,
    row: Value,
}

fn downsample_cartesian_groups(
    rows: Vec<CartesianRow>,
    has_series: bool,
    use_linear_x: bool,
    spec: &mut NormalizedChartSpec,
) -> Vec<(usize, Value)> {
    let mut grouped: Vec<(String, Vec<CartesianRow>)> = Vec::new();
    let mut group_idx: HashMap<String, usize> = HashMap::new();
    for item in rows {
        let slot = if let Some(&existing) = group_idx.get(&item.series) {
            existing
        } else {
            let next = grouped.len();
            group_idx.insert(item.series.clone(), next);
            grouped.push((item.series.clone(), Vec::new()));
            next
        };
        grouped[slot].1.push(item);
    }

    let mut final_rows: Vec<(usize, Value)> = Vec::new();
    for (series_name, pts) in grouped {
        if has_series && !series_name.is_empty() {
            spec.series_names.push(series_name);
        }
        if pts.len() > CHART_DOWNSAMPLE_THRESHOLD {
            spec.downsampled = true;
            if use_linear_x {
                let lttb_input: Vec<(f64, f64, (usize, Value))> = pts
                    .into_iter()
                    .enumerate()
                    .map(|(ord, item)| {
                        (
                            item.x_num.unwrap_or(ord as f64),
                            item.y_val,
                            (item.orig_idx, item.row),
                        )
                    })
                    .collect();
                final_rows.extend(downsample_lttb(&lttb_input, CHART_DOWNSAMPLE_THRESHOLD));
            } else {
                let stride_input: Vec<(usize, Value)> = pts
                    .into_iter()
                    .map(|item| (item.orig_idx, item.row))
                    .collect();
                final_rows.extend(downsample_stride(&stride_input, CHART_DOWNSAMPLE_THRESHOLD));
            }
        } else {
            final_rows.extend(pts.into_iter().map(|item| (item.orig_idx, item.row)));
        }
    }
    final_rows.sort_by_key(|(orig_idx, _)| *orig_idx);
    final_rows
}

fn prepare_cartesian_chart(
    chart_type: ChartType,
    obj: &Map<String, Value>,
    raw_data: &[Value],
    mut spec: NormalizedChartSpec,
) -> Result<NormalizedChartSpec, String> {
    let x_field = opt_nonempty_str(obj, "xField").unwrap_or_else(|| "x".to_owned());
    let y_field = opt_nonempty_str(obj, "yField")
        .or_else(|| opt_nonempty_str(obj, "valueField"))
        .unwrap_or_else(|| "y".to_owned());
    let series_field = opt_nonempty_str(obj, "seriesField");

    let mut cleaned: Vec<CartesianRow> = Vec::with_capacity(raw_data.len());
    let mut all_x_numeric = true;

    for item in raw_data {
        let Some(row) = item.as_object() else {
            spec.dropped_rows += 1;
            continue;
        };
        let Some(y_val) = value_as_finite_f64(row.get(&y_field)) else {
            spec.dropped_rows += 1;
            continue;
        };
        let x_num = value_as_finite_f64(row.get(&x_field));
        if value_as_label(row.get(&x_field)).is_none() {
            spec.dropped_rows += 1;
            continue;
        }
        if x_num.is_none() {
            all_x_numeric = false;
        }
        let series = series_field
            .as_deref()
            .and_then(|sf| value_as_label(row.get(sf)))
            .unwrap_or_default();
        let mut clean_row = row.clone();
        clean_row.insert(y_field.clone(), Value::from(y_val));
        if let Some(xn) = x_num
            && chart_type != ChartType::Bar
        {
            clean_row.insert(x_field.clone(), Value::from(xn));
        }
        cleaned.push(CartesianRow {
            orig_idx: cleaned.len(),
            x_num,
            y_val,
            series,
            row: Value::Object(clean_row),
        });
    }

    if cleaned.is_empty() {
        return Err(format!(
            "图表缺少有效数据行（需包含字段 {x_field} 与数值字段 {y_field}）"
        ));
    }

    let use_linear_x = all_x_numeric && chart_type != ChartType::Bar;
    spec.original_point_count = cleaned.len();
    let final_rows =
        downsample_cartesian_groups(cleaned, series_field.is_some(), use_linear_x, &mut spec);

    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut seen_cats = HashSet::new();
    for (_, row) in &final_rows {
        if let Some(y_val) = value_as_finite_f64(row.get(&y_field)) {
            min_y = min_y.min(y_val);
            max_y = max_y.max(y_val);
        }
        if use_linear_x {
            if let Some(x_val) = value_as_finite_f64(row.get(&x_field)) {
                min_x = min_x.min(x_val);
                max_x = max_x.max(x_val);
            }
        } else if let Some(cat) = value_as_label(row.get(&x_field))
            && seen_cats.insert(cat.clone())
        {
            spec.x_categories.push(cat);
        }
    }

    spec.x_field = Some(x_field);
    spec.y_field = Some(y_field);
    spec.series_field = series_field;
    spec.x_scale_type = if use_linear_x {
        spec.x_domain = Some(pad_numeric_domain(min_x, max_x, false));
        "linear".to_owned()
    } else if chart_type == ChartType::Bar {
        "band".to_owned()
    } else {
        "point".to_owned()
    };
    spec.y_domain = Some(pad_numeric_domain(
        min_y,
        max_y,
        matches!(chart_type, ChartType::Bar | ChartType::Area),
    ));
    spec.data = final_rows.into_iter().map(|(_, row)| row).collect();
    spec.rendered_point_count = spec.data.len();

    if spec.downsampled {
        spec.warnings.push(format!(
            "单序列超过 {CHART_DOWNSAMPLE_THRESHOLD} 点，已自动降采样为 {} 点展示",
            spec.rendered_point_count
        ));
    }
    if spec.dropped_rows > 0 {
        spec.warnings
            .push(format!("已忽略 {} 条无效或非有限数值记录", spec.dropped_rows));
    }
    Ok(spec)
}

fn prepare_pie_chart(
    obj: &Map<String, Value>,
    raw_data: &[Value],
    mut spec: NormalizedChartSpec,
) -> Result<NormalizedChartSpec, String> {
    let label_field = opt_nonempty_str(obj, "labelField")
        .or_else(|| opt_nonempty_str(obj, "xField"))
        .or_else(|| opt_nonempty_str(obj, "seriesField"))
        .unwrap_or_else(|| "label".to_owned());
    let value_field = opt_nonempty_str(obj, "valueField")
        .or_else(|| opt_nonempty_str(obj, "yField"))
        .unwrap_or_else(|| "value".to_owned());

    let mut rows = Vec::with_capacity(raw_data.len());
    for item in raw_data {
        let Some(row) = item.as_object() else {
            spec.dropped_rows += 1;
            continue;
        };
        let Some(label) = value_as_label(row.get(&label_field)) else {
            spec.dropped_rows += 1;
            continue;
        };
        let Some(val) = value_as_finite_f64(row.get(&value_field)).filter(|&v| v > 0.0) else {
            spec.dropped_rows += 1;
            continue;
        };
        let mut clean_row = row.clone();
        clean_row.insert(label_field.clone(), Value::String(label.clone()));
        clean_row.insert(value_field.clone(), Value::from(val));
        spec.series_names.push(label);
        rows.push(Value::Object(clean_row));
    }

    if rows.is_empty() {
        return Err(format!(
            "饼图缺少有效正数数据行（需包含 {label_field} 与正数值字段 {value_field}）"
        ));
    }
    spec.label_field = Some(label_field);
    spec.value_field = Some(value_field);
    spec.x_scale_type = "none".to_owned();
    spec.original_point_count = rows.len();
    spec.rendered_point_count = rows.len();
    spec.data = rows;
    if spec.dropped_rows > 0 {
        spec.warnings
            .push(format!("已忽略 {} 条无效或非正数值扇区", spec.dropped_rows));
    }
    Ok(spec)
}

fn parse_explicit_sankey(
    raw_data: &[Value],
    raw_links: &[Value],
    fields: (&str, &str, &str, &str),
    dropped_rows: &mut usize,
) -> (Vec<Value>, Vec<NormalizedSankeyLink>) {
    let (label_field, source_field, target_field, value_field) = fields;
    let mut nodes: Vec<Value> = Vec::new();
    let mut node_index: HashMap<String, usize> = HashMap::new();
    for item in raw_data {
        let Some(row) = item.as_object() else {
            *dropped_rows += 1;
            continue;
        };
        let Some(name) =
            value_as_label(row.get(label_field)).or_else(|| value_as_label(row.get("id")))
        else {
            *dropped_rows += 1;
            continue;
        };
        let idx = nodes.len();
        node_index.entry(name.clone()).or_insert(idx);
        if let Some(id_val) = value_as_label(row.get("id")) {
            node_index.entry(id_val).or_insert(idx);
        }
        let mut clean_row = row.clone();
        clean_row.insert(label_field.to_owned(), Value::String(name));
        nodes.push(Value::Object(clean_row));
    }

    let mut links = Vec::new();
    for item in raw_links {
        let Some(row) = item.as_object() else {
            *dropped_rows += 1;
            continue;
        };
        let resolve = |raw: Option<&Value>| -> Option<usize> {
            match raw? {
                Value::Number(n) => n
                    .as_u64()
                    .and_then(|u| usize::try_from(u).ok())
                    .filter(|&i| i < nodes.len()),
                Value::String(s) => node_index.get(s.trim()).copied(),
                _ => None,
            }
        };
        let (Some(src), Some(dst), Some(val)) = (
            resolve(row.get(source_field)),
            resolve(row.get(target_field)),
            value_as_finite_f64(row.get(value_field)).filter(|&v| v > 0.0),
        ) else {
            *dropped_rows += 1;
            continue;
        };
        links.push(NormalizedSankeyLink {
            source: src,
            target: dst,
            value: val,
        });
    }
    (nodes, links)
}

fn parse_flat_sankey(
    raw_data: &[Value],
    fields: (&str, &str, &str, &str),
    dropped_rows: &mut usize,
) -> (Vec<Value>, Vec<NormalizedSankeyLink>) {
    let (label_field, source_field, target_field, value_field) = fields;
    let mut nodes: Vec<Value> = Vec::new();
    let mut node_index: HashMap<String, usize> = HashMap::new();
    let mut links = Vec::new();
    for item in raw_data {
        let Some(row) = item.as_object() else {
            *dropped_rows += 1;
            continue;
        };
        let (Some(src_name), Some(dst_name), Some(val)) = (
            value_as_label(row.get(source_field)),
            value_as_label(row.get(target_field)),
            value_as_finite_f64(row.get(value_field)).filter(|&v| v > 0.0),
        ) else {
            *dropped_rows += 1;
            continue;
        };
        let src = *node_index.entry(src_name.clone()).or_insert_with(|| {
            let idx = nodes.len();
            nodes.push(json!({ label_field: src_name }));
            idx
        });
        let dst = *node_index.entry(dst_name.clone()).or_insert_with(|| {
            let idx = nodes.len();
            nodes.push(json!({ label_field: dst_name }));
            idx
        });
        links.push(NormalizedSankeyLink {
            source: src,
            target: dst,
            value: val,
        });
    }
    (nodes, links)
}

fn prepare_sankey_chart(
    obj: &Map<String, Value>,
    raw_data: &[Value],
    mut spec: NormalizedChartSpec,
) -> Result<NormalizedChartSpec, String> {
    let label_field = opt_nonempty_str(obj, "labelField")
        .or_else(|| opt_nonempty_str(obj, "idField"))
        .unwrap_or_else(|| "name".to_owned());
    let source_field = opt_nonempty_str(obj, "sourceField").unwrap_or_else(|| "source".to_owned());
    let target_field = opt_nonempty_str(obj, "targetField").unwrap_or_else(|| "target".to_owned());
    let value_field = opt_nonempty_str(obj, "valueField").unwrap_or_else(|| "value".to_owned());
    let fields = (
        label_field.as_str(),
        source_field.as_str(),
        target_field.as_str(),
        value_field.as_str(),
    );

    let (nodes, links) = if let Some(raw_links) = obj.get("links").and_then(Value::as_array) {
        parse_explicit_sankey(raw_data, raw_links, fields, &mut spec.dropped_rows)
    } else {
        parse_flat_sankey(raw_data, fields, &mut spec.dropped_rows)
    };

    if nodes.is_empty() || links.is_empty() {
        return Err("桑基图缺少有效节点或正流量连线".to_owned());
    }
    if detect_sankey_cycle(nodes.len(), &links) {
        return Err("桑基图连线存在环路，无法布局".to_owned());
    }

    spec.label_field = Some(label_field);
    spec.value_field = Some(value_field);
    spec.x_scale_type = "none".to_owned();
    spec.original_point_count = links.len();
    spec.rendered_point_count = links.len();
    spec.data = nodes;
    spec.links = links;
    if spec.dropped_rows > 0 {
        spec.warnings
            .push(format!("已忽略 {} 条无效节点或连线记录", spec.dropped_rows));
    }
    Ok(spec)
}

fn prepare_treemap_chart(
    obj: &Map<String, Value>,
    raw_data: &[Value],
    mut spec: NormalizedChartSpec,
) -> Result<NormalizedChartSpec, String> {
    let id_field = opt_nonempty_str(obj, "idField").unwrap_or_else(|| "id".to_owned());
    let parent_field = opt_nonempty_str(obj, "parentField").unwrap_or_else(|| "parent".to_owned());
    let value_field = opt_nonempty_str(obj, "valueField").unwrap_or_else(|| "value".to_owned());
    let label_field = opt_nonempty_str(obj, "labelField").unwrap_or_else(|| id_field.clone());

    let mut rows = Vec::with_capacity(raw_data.len());
    let mut seen_ids = HashSet::new();
    for item in raw_data {
        let Some(row) = item.as_object() else {
            spec.dropped_rows += 1;
            continue;
        };
        let Some(id) = value_as_label(row.get(&id_field)) else {
            spec.dropped_rows += 1;
            continue;
        };
        if !seen_ids.insert(id.clone()) {
            spec.dropped_rows += 1;
            continue;
        }
        let mut clean_row = row.clone();
        clean_row.insert(id_field.clone(), Value::String(id.clone()));
        if let Some(val) = value_as_finite_f64(row.get(&value_field)) {
            if val < 0.0 {
                spec.dropped_rows += 1;
                continue;
            }
            clean_row.insert(value_field.clone(), Value::from(val));
        }
        if clean_row.get(&label_field).is_none() {
            clean_row.insert(label_field.clone(), Value::String(id));
        }
        rows.push(Value::Object(clean_row));
    }

    if rows.is_empty() {
        return Err(format!("矩形树图缺少有效节点数据（需包含 {id_field} 字段）"));
    }
    spec.id_field = Some(id_field);
    spec.parent_field = Some(parent_field);
    spec.value_field = Some(value_field);
    spec.label_field = Some(label_field);
    spec.x_scale_type = "none".to_owned();
    spec.original_point_count = rows.len();
    spec.rendered_point_count = rows.len();
    spec.data = rows;
    if spec.dropped_rows > 0 {
        spec.warnings
            .push(format!("已忽略 {} 条无效或重复 ID 的树节点", spec.dropped_rows));
    }
    Ok(spec)
}

/// Parses, validates, cleans, downsamples (> 500 points/series), and precomputes domains
/// for a declarative chart JSON specification.
#[must_use]
pub fn prepare_chart_spec(raw_json: &str) -> PreparedChartSpec {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() {
        return PreparedChartSpec {
            ok: false,
            error: Some("图表 JSON 内容为空".to_owned()),
            spec: None,
        };
    }
    let parsed: Value = match serde_json::from_str(trimmed) {
        Ok(val) => val,
        Err(err) => {
            return PreparedChartSpec {
                ok: false,
                error: Some(format!("图表 JSON 解析失败: {err}")),
                spec: None,
            };
        }
    };
    let Some(obj) = parsed.as_object() else {
        return PreparedChartSpec {
            ok: false,
            error: Some("图表规范顶层必须为 JSON 对象".to_owned()),
            spec: None,
        };
    };
    let Some(raw_type) = opt_nonempty_str(obj, "chartType").or_else(|| opt_nonempty_str(obj, "type"))
    else {
        return PreparedChartSpec {
            ok: false,
            error: Some("缺少图表类型字段 chartType".to_owned()),
            spec: None,
        };
    };
    let chart_type = match ChartType::from_str(&raw_type) {
        Ok(ct) => ct,
        Err(err) => {
            return PreparedChartSpec {
                ok: false,
                error: Some(err.to_string()),
                spec: None,
            };
        }
    };
    let Some(raw_data) = obj.get("data").and_then(Value::as_array) else {
        return PreparedChartSpec {
            ok: false,
            error: Some("缺少数据数组字段 data".to_owned()),
            spec: None,
        };
    };

    let options = obj
        .get("options")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));

    let base = NormalizedChartSpec {
        chart_type,
        title: opt_nonempty_str(obj, "title"),
        subtitle: opt_nonempty_str(obj, "subtitle"),
        options,
        ..NormalizedChartSpec::default()
    };

    let result = match chart_type {
        ChartType::Bar | ChartType::Line | ChartType::Area => {
            prepare_cartesian_chart(chart_type, obj, raw_data, base)
        }
        ChartType::Pie => prepare_pie_chart(obj, raw_data, base),
        ChartType::Sankey => prepare_sankey_chart(obj, raw_data, base),
        ChartType::Treemap => prepare_treemap_chart(obj, raw_data, base),
    };

    match result {
        Ok(spec) => PreparedChartSpec {
            ok: true,
            error: None,
            spec: Some(spec),
        },
        Err(error) => PreparedChartSpec {
            ok: false,
            error: Some(error),
            spec: None,
        },
    }
}

/// Validates a declarative chart JSON specification by reusing [`prepare_chart_spec`].
///
/// # Errors
/// Returns an `ERR_CANVAS_CHART_INVALID:`-prefixed error when `source` cannot be parsed or
/// normalized into a renderable chart specification.
pub fn validate_chart_canvas(source: &str) -> anyhow::Result<()> {
    let prepared = prepare_chart_spec(source);
    if !prepared.ok {
        let detail = prepared
            .error
            .as_deref()
            .map(str::trim)
            .filter(|msg| !msg.is_empty())
            .unwrap_or("图表 JSON 规范无效");
        anyhow::bail!("ERR_CANVAS_CHART_INVALID: {detail}");
    }
    Ok(())
}
