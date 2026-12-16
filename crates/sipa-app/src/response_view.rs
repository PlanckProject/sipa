//! Presentation of plugin responses. A dump represents application bytes,
//! after protocol framing, TLS and any HTTP content decoding.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;
use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use sipa_plugin_sdk::{Payload, PluginResponse, StreamEvent};
use slint::{ModelExt, ModelRc, SharedString, VecModel};

use crate::{AppWindow, UiBodyLine, UiResponseField};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldRegion {
    pub start: usize,
    pub end: usize,
    pub summary: String,
}

fn line_direction(lines: &[String], index: usize) -> &'static str {
    let mut direction = "neutral";
    for line in &lines[..=index] {
        if line.starts_with("[sent") {
            direction = "sent";
        } else if line.starts_with("[recv") {
            direction = "received";
        } else if line.starts_with("[connected")
            || line.starts_with("[error")
            || line.starts_with("[closed")
        {
            direction = "neutral";
        }
    }
    direction
}

fn direction_for_line(line: &str) -> &'static str {
    if line.starts_with("[sent") {
        "sent"
    } else if line.starts_with("[recv") {
        "received"
    } else if line.starts_with("[connected")
        || line.starts_with("[error")
        || line.starts_with("[closed")
    {
        "neutral"
    } else {
        "neutral"
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct ResponseDetails {
    pub fields: Vec<(String, String)>,
    pub raw_fields: String,
    pub raw_body: String,
    pub format: &'static str,
    pub bytes: Arc<Vec<u8>>,
    pub body_lines: Vec<String>,
    pub fold_regions: Vec<FoldRegion>,
    pub collapsed_starts: BTreeSet<usize>,
}

impl ResponseDetails {
    pub fn unary(response: &PluginResponse) -> (Self, String) {
        let mut view = Self::from_fields(&response.metadata);
        let decode = |key| response.metadata.get(key).and_then(|value| STANDARD.decode(value).ok());
        let body = decode("sipa.presentation.body-base64")
            .unwrap_or_else(|| payload_bytes(&response.payload));
        let raw_fields = decode("sipa.presentation.fields-base64")
            .unwrap_or_else(|| view.raw_fields.as_bytes().to_vec());
        let status_line = response.metadata.get("sipa.presentation.status-line").unwrap_or(&response.status);
        let mut bytes = format!("{status_line}\r\n").into_bytes();
        bytes.extend(&raw_fields);
        bytes.extend_from_slice(b"\r\n");
        view.raw_fields = String::from_utf8_lossy(&raw_fields).into_owned();
        let mime = response
            .metadata
            .get("sipa.presentation.content-type")
            .or_else(|| response.metadata.get("content-type"))
            .or_else(|| response.metadata.get("header.content-type"))
            .map(String::as_str)
            .unwrap_or("");
        let (format, pretty) = format_body(&body, mime, &response.payload);
        view.format = format;
        view.raw_body = raw_text(&body);
        view.set_body(&pretty, false);
        bytes.extend(body);
        view.bytes = Arc::new(bytes);
        (view, pretty)
    }

    pub fn set_body(&mut self, body: &str, preserve_collapsed: bool) {
        self.body_lines = if body.is_empty() {
            Vec::new()
        } else {
            body.lines().map(str::to_owned).collect()
        };
        self.fold_regions = detect_fold_regions(self.format, &self.body_lines);
        if preserve_collapsed {
            let valid: BTreeSet<usize> = self.fold_regions.iter().map(|r| r.start).collect();
            self.collapsed_starts.retain(|s| valid.contains(s));
        } else {
            self.collapsed_starts.clear();
        }
    }

    pub fn stream_sent(&mut self, payload: &Payload) -> String {
        let bytes = payload_bytes(payload);
        let (kind, text) = format_body(&bytes, "", payload);
        self.append_stream_payload("sent", &bytes);
        format!("[sent · {kind}]\n{text}")
    }

    fn append_stream_payload(&mut self, direction: &str, bytes: &[u8]) {
        if !self.raw_body.is_empty() {
            self.raw_body.push('\n');
        }
        self.raw_body.push('[');
        self.raw_body.push_str(direction);
        self.raw_body.push_str("]\n");
        self.raw_body.push_str(&raw_text(bytes));
        let wire = Arc::make_mut(&mut self.bytes);
        if !wire.is_empty() {
            wire.push(b'\n');
        }
        wire.extend_from_slice(format!("[{direction}]\n").as_bytes());
        wire.extend_from_slice(bytes);
    }

    pub fn toggle_fold(&mut self, source_line: usize) {
        if !self.fold_regions.iter().any(|r| r.start == source_line) {
            return;
        }
        if !self.collapsed_starts.remove(&source_line) {
            self.collapsed_starts.insert(source_line);
        }
    }

    pub fn collapse_all(&mut self) {
        self.collapsed_starts = self.fold_regions.iter().map(|r| r.start).collect();
    }

    pub fn expand_all(&mut self) {
        self.collapsed_starts.clear();
    }

    pub fn visible_body_lines(&self) -> Vec<UiBodyLine> {
        let region_by_start: HashMap<usize, &FoldRegion> =
            self.fold_regions.iter().map(|r| (r.start, r)).collect();
        let mut out = Vec::with_capacity(self.body_lines.len());
        let mut i = 0;
        while i < self.body_lines.len() {
            let region = region_by_start.get(&i).copied();
            let foldable = region.is_some();
            let collapsed = foldable && self.collapsed_starts.contains(&i);
            let summary = if collapsed {
                region.map(|r| r.summary.as_str()).unwrap_or("")
            } else {
                ""
            };
            out.push(UiBodyLine {
                line_number: (i + 1) as i32,
                text: self.body_lines[i].as_str().into(),
                direction: line_direction(&self.body_lines, i).into(),
                foldable,
                collapsed,
                summary: summary.into(),
                source_line: i as i32,
            });
            if collapsed && let Some(r) = region {
                i = r.end + 1;
            } else {
                i += 1;
            }
        }
        out
    }

    pub fn from_fields(fields: &BTreeMap<String, String>) -> Self {
        let mut view = Self::default();
        for (key, value) in fields {
            let name = if let Some(header) = key.strip_prefix("header.") {
                header
            } else if key.starts_with("sipa.presentation.") {
                continue;
            } else {
                key.strip_prefix("metadata.").unwrap_or(key)
            };
            for part in value.split('\n') {
                view.fields.push((name.into(), part.into()));
                let _ = write!(view.raw_fields, "{name}: {part}\r\n");
            }
        }
        view
    }

    pub fn stream_event(&mut self, event: &StreamEvent) -> String {
        match event {
            StreamEvent::Connected { metadata } => {
                *self = Self::from_fields(metadata);
                self.format = "Stream";
                self.bytes = Arc::new(format!("{}\r\n", self.raw_fields).into_bytes());
                "[connected] Ready".into()
            }
            StreamEvent::Message { metadata, payload } => {
                let bytes = metadata
                    .get("sipa.presentation.raw-text")
                    .map(|s| s.as_bytes().to_vec())
                    .unwrap_or_else(|| payload_bytes(payload));
                let (kind, text) = format_body(&bytes, metadata.get("sipa.presentation.content-type").map(String::as_str).unwrap_or(""), payload);
                self.append_stream_payload("recv", &bytes);
                format!("[recv · {kind}]\n{text}")
            }
            StreamEvent::Error { message } => format!("[error] {message}"),
            StreamEvent::Closed { reason } => match reason {
                Some(reason) => format!("[closed] {reason}"),
                None => "[closed]".into(),
            },
        }
    }

    pub fn sync(&self, ui: &AppWindow, body: &str) {
        ui.set_response_format(self.format.into());
        ui.set_raw_fields(self.raw_fields.clone().into());
        ui.set_raw_body(self.raw_body.clone().into());
        ui.set_response_fields(ModelRc::new(VecModel::from(
            self.fields
                .iter()
                .map(|(key, value)| UiResponseField {
                    key: key.as_str().into(),
                    value: value.as_str().into(),
                })
                .collect::<Vec<_>>(),
        )));
        let mut numbers = String::new();
        if !self.format.is_empty() {
            for i in 1..=body.lines().count() {
                let _ = writeln!(numbers, "{i}");
            }
        }
        ui.set_response_numbers(numbers.into());
        let visible_lines = if !self.body_lines.is_empty() || self.format.is_empty() {
            self.visible_body_lines()
        } else {
            body.lines()
                .enumerate()
                .map(|(idx, line)| UiBodyLine {
                    line_number: (idx + 1) as i32,
                    text: line.into(),
                    direction: direction_for_line(line).into(),
                    foldable: false,
                    collapsed: false,
                    summary: "".into(),
                    source_line: idx as i32,
                })
                .collect()
        };
        ui.set_response_body_lines(ModelRc::new(VecModel::from(visible_lines)));
        ui.set_response_has_folds(!self.fold_regions.is_empty());
        ui.set_response_has_collapsed(!self.collapsed_starts.is_empty());
        // Virtualize the dump: only format the rows visible in the list.
        ui.set_dump_lines(dump_model(self.bytes.clone(), 16));
        ui.set_compact_dump_lines(dump_model(self.bytes.clone(), 8));
    }
}

fn dump_model(bytes: Arc<Vec<u8>>, width: usize) -> ModelRc<SharedString> {
    ModelRc::new(bytes.len().div_ceil(width).map(move |index| {
        let offset = index as usize * width;
        dump_line(
            offset,
            &bytes[offset..bytes.len().min(offset + width)],
            width,
        )
        .into()
    }))
}

fn dump_line(offset: usize, data: &[u8], width: usize) -> String {
    let mut line = format!("{offset:08X}  ");
    for i in 0..width {
        if i == 8 {
            line.push(' ');
        }
        if let Some(b) = data.get(i) {
            let _ = write!(line, "{b:02X} ");
        } else {
            line.push_str("   ");
        }
    }
    line.push(' ');
    for &b in data {
        line.push(if b.is_ascii_graphic() || b == b' ' {
            b as char
        } else {
            '.'
        });
    }
    line
}

fn payload_bytes(payload: &Payload) -> Vec<u8> {
    match payload {
        Payload::Empty => vec![],
        Payload::Binary(bytes) => bytes.clone(),
        Payload::Text(text) => text.as_bytes().to_vec(),
        Payload::Json(value) => value.to_string().into_bytes(),
    }
}

fn raw_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => text.to_owned(),
        _ => bytes
            .iter()
            .flat_map(|b| std::ascii::escape_default(*b))
            .map(char::from)
            .collect(),
    }
}

// A dynamic RPC need not include a descriptor. Report field numbers and wire
// representations without guessing field names or signedness.
fn protobuf_fields(remaining: &[u8]) -> Option<String> {
    let mut result = String::new();
    protobuf_fields_indented(remaining, 0, &mut result)?;
    Some(result)
}

fn protobuf_fields_indented(mut remaining: &[u8], depth: usize, result: &mut String) -> Option<()> {
    use prost::encoding::{WireType, decode_key, decode_varint};
    if depth > 16 {
        return None;
    }
    let indent = "  ".repeat(depth);
    while !remaining.is_empty() {
        let (tag, wire) = decode_key(&mut remaining).ok()?;
        let _ = write!(result, "{indent}{tag}  {wire:?}  ");
        match wire {
            WireType::Varint => {
                let _ = writeln!(result, "{}", decode_varint(&mut remaining).ok()?);
            }
            WireType::SixtyFourBit | WireType::ThirtyTwoBit | WireType::LengthDelimited => {
                let size = match wire {
                    WireType::SixtyFourBit => 8,
                    WireType::ThirtyTwoBit => 4,
                    _ => usize::try_from(decode_varint(&mut remaining).ok()?).ok()?,
                };
                let (value, rest) = remaining.split_at_checked(size)?;
                remaining = rest;
                if wire == WireType::LengthDelimited
                    && let Ok(text) = std::str::from_utf8(value)
                    && !text.chars().any(char::is_control)
                {
                    let _ = writeln!(result, "{text:?}");
                } else if wire == WireType::LengthDelimited && !value.is_empty() {
                    let mut nested = String::new();
                    if protobuf_fields_indented(value, depth + 1, &mut nested).is_some()
                        && !nested.is_empty()
                    {
                        let _ = writeln!(result, "{{");
                        result.push_str(&nested);
                        let _ = writeln!(result, "{indent}}}");
                    } else {
                        let _ = writeln!(result, "{value:02X?}");
                    }
                } else {
                    let _ = writeln!(result, "{value:02X?}");
                }
            }
            _ => return None,
        }
    }
    Some(())
}

fn format_body(bytes: &[u8], mime: &str, payload: &Payload) -> (&'static str, String) {
    if bytes.is_empty() {
        return ("Empty", "(empty response)".into());
    }
    if mime == "application/protobuf" && let Some(fields) = protobuf_fields(bytes) {
        return ("Protobuf", fields);
    }
    if let Payload::Json(value) = payload {
        return (
            "JSON",
            serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()),
        );
    }
    let Some(text) = std::str::from_utf8(bytes).ok().filter(|text| {
        !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    }) else {
        let mut preview = format!("{} bytes\n", bytes.len());
        for (i, chunk) in bytes.chunks(16).take(32).enumerate() {
            let _ = writeln!(preview, "{}", dump_line(i * 16, chunk, 16));
        }
        if bytes.len() > 512 {
            preview.push_str("Open Raw Response for all bytes.");
        }
        return ("Binary", preview);
    };
    let mime = mime.split(';').next().unwrap_or("").trim().to_lowercase();
    let trimmed = text.trim();
    if (trimmed.starts_with(['{', '[']) || mime.ends_with("json"))
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        return (
            "JSON",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
        );
    }
    if mime.ends_with("ndjson") || mime.ends_with("jsonl") {
        let parsed: Result<Vec<serde_json::Value>, _> =
            trimmed.lines().map(serde_json::from_str).collect();
        if let Ok(values) = parsed {
            return (
                "NDJSON",
                values
                    .iter()
                    .map(|v| serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
    }
    if trimmed.starts_with('<')
        && let Some(xml) = format_xml(text)
    {
        return (
            if mime.ends_with("html") {
                "HTML"
            } else {
                "XML"
            },
            xml,
        );
    }
    if mime.ends_with("yaml")
        && let Ok(value) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(text)
        && let Ok(pretty) = serde_yaml_ng::to_string(&value)
    {
        return ("YAML", pretty);
    }
    if mime.ends_with("toml")
        && let Ok(value) = toml::from_str::<toml::Table>(text)
        && let Ok(pretty) = toml::to_string_pretty(&value)
    {
        return ("TOML", pretty);
    }
    if mime == "application/x-www-form-urlencoded"
        && let Ok(fields) = serde_urlencoded::from_str::<Vec<(String, String)>>(text)
    {
        return (
            "Form",
            fields
                .into_iter()
                .map(|(k, v)| format!("{k} = {v}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    if matches!(mime.as_str(), "text/csv" | "text/tab-separated-values") {
        let delimiter = if mime == "text/csv" { b',' } else { b'\t' };
        let mut rdr = csv::ReaderBuilder::new()
            .has_headers(false)
            .delimiter(delimiter)
            .from_reader(bytes);
        if let Ok(records) = rdr.records().collect::<Result<Vec<_>, _>>() {
            let mut widths = vec![0; records.first().map_or(0, csv::StringRecord::len)];
            for record in &records {
                for (width, cell) in widths.iter_mut().zip(record) {
                    *width = (*width).max(cell.chars().count().min(48));
                }
            }
            let lines = records
                .iter()
                .map(|r| {
                    r.iter()
                        .zip(&widths)
                        .map(|(cell, width)| format!("{cell:width$}"))
                        .collect::<Vec<_>>()
                        .join(" │ ")
                })
                .collect::<Vec<_>>()
                .join("\n");
            return (if delimiter == b',' { "CSV" } else { "TSV" }, lines);
        }
    }
    (
        if mime == "text/html" { "HTML" } else { "Text" },
        text.to_owned(),
    )
}

fn format_xml(text: &str) -> Option<String> {
    use quick_xml::{Reader, Writer, events::Event};
    let mut reader = Reader::from_str(text);
    let mut writer = Writer::new_with_indent(Vec::new(), b' ', 2);
    let mut depth = 0usize;
    loop {
        let event = reader.read_event().ok()?;
        match &event {
            Event::Eof => break,
            Event::Start(_) => {
                depth += 1;
                if depth > 256 {
                    return None;
                }
            }
            Event::End(_) => depth = depth.checked_sub(1)?,
            Event::Text(t) if t.trim().is_empty() => continue,
            _ => {}
        }
        writer.write_event(event).ok()?;
    }
    if depth != 0 {
        return None;
    }
    String::from_utf8(writer.into_inner()).ok()
}

pub fn detect_fold_regions(format: &str, lines: &[String]) -> Vec<FoldRegion> {
    if lines.len() < 2 {
        return Vec::new();
    }
    let mut regions = match format {
        "JSON" | "NDJSON" => detect_brace_folds(lines),
        "XML" => detect_markup_folds(lines, false),
        "HTML" => {
            let mut r = detect_markup_folds(lines, true);
            if r.is_empty() {
                r = detect_indent_folds(lines);
            }
            r
        }
        "YAML" => detect_yaml_folds(lines),
        "TOML" => detect_toml_folds(lines),
        "Stream" => detect_stream_folds(lines),
        "Protobuf" => {
            let mut r = detect_brace_folds(lines);
            r.extend(detect_protobuf_group_folds(lines));
            r
        }
        "Binary" => {
            let last = last_non_empty(lines);
            if last > 0 {
                vec![FoldRegion {
                    start: 0,
                    end: last,
                    summary: format!("… ({last} lines)"),
                }]
            } else {
                Vec::new()
            }
        }
        "CSV" | "TSV" => {
            let last = last_non_empty(lines);
            if last > 0 {
                vec![FoldRegion {
                    start: 0,
                    end: last,
                    summary: format!("… ({last} rows)"),
                }]
            } else {
                Vec::new()
            }
        }
        "Form" => {
            let mut r = detect_form_group_folds(lines);
            if r.is_empty() {
                let last = last_non_empty(lines);
                if last > 0 {
                    r.push(FoldRegion {
                        start: 0,
                        end: last,
                        summary: format!("… ({} more fields)", last),
                    });
                }
            }
            r
        }
        "Text" => {
            let mut r = detect_brace_folds(lines);
            r.extend(detect_markdown_heading_folds(lines));
            r.extend(detect_indent_folds(lines));
            r
        }
        _ => Vec::new(),
    };
    normalize_regions(&mut regions);
    regions
}

fn normalize_regions(regions: &mut Vec<FoldRegion>) {
    regions.retain(|r| r.end > r.start);
    // Keep the widest region when multiple detectors produce the same start line.
    let mut best: BTreeMap<usize, FoldRegion> = BTreeMap::new();
    for region in regions.drain(..) {
        match best.get(&region.start) {
            Some(existing) if existing.end >= region.end => {}
            _ => {
                best.insert(region.start, region);
            }
        }
    }
    *regions = best.into_values().collect();
}

fn last_non_empty(lines: &[String]) -> usize {
    lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .unwrap_or(0)
}

fn detect_brace_folds(lines: &[String]) -> Vec<FoldRegion> {
    let mut stack: Vec<(char, usize)> = Vec::new();
    let mut regions = Vec::new();
    for (line_idx, line) in lines.iter().enumerate() {
        let mut in_string = false;
        let mut escape = false;
        for ch in line.chars() {
            if in_string {
                if escape {
                    escape = false;
                } else if ch == '\\' {
                    escape = true;
                } else if ch == '"' {
                    in_string = false;
                }
                continue;
            }
            match ch {
                '"' => in_string = true,
                '{' | '[' => stack.push((ch, line_idx)),
                '}' => {
                    if let Some(pos) = stack.iter().rposition(|(c, _)| *c == '{') {
                        let (_, start) = stack.remove(pos);
                        if line_idx > start {
                            regions.push(FoldRegion {
                                start,
                                end: line_idx,
                                summary: format!("… }} ({} lines)", line_idx - start),
                            });
                        }
                    }
                }
                ']' => {
                    if let Some(pos) = stack.iter().rposition(|(c, _)| *c == '[') {
                        let (_, start) = stack.remove(pos);
                        if line_idx > start {
                            regions.push(FoldRegion {
                                start,
                                end: line_idx,
                                summary: format!("… ] ({} lines)", line_idx - start),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }
    regions
}

fn is_html_void_tag(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn detect_markup_folds(lines: &[String], html: bool) -> Vec<FoldRegion> {
    let mut stack: Vec<(String, usize)> = Vec::new();
    let mut comment_start: Option<usize> = None;
    let mut regions = Vec::new();

    for (line_idx, line) in lines.iter().enumerate() {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if let Some(cstart) = comment_start {
                if let Some(rel) = line[i..].find("-->") {
                    if line_idx > cstart {
                        regions.push(FoldRegion {
                            start: cstart,
                            end: line_idx,
                            summary: format!("… --> ({} lines)", line_idx - cstart),
                        });
                    }
                    comment_start = None;
                    i += rel + 3;
                    continue;
                } else {
                    break;
                }
            }

            if bytes[i] != b'<' {
                i += 1;
                continue;
            }
            if line[i..].starts_with("<!--") {
                if let Some(rel) = line[i + 4..].find("-->") {
                    i += 4 + rel + 3;
                } else {
                    comment_start = Some(line_idx);
                    break;
                }
                continue;
            }
            if line[i..].starts_with("<?") || line[i..].starts_with("<!") {
                if let Some(rel) = line[i..].find('>') {
                    i += rel + 1;
                } else {
                    break;
                }
                continue;
            }
            let Some(rel_end) = line[i..].find('>') else {
                break;
            };
            let tag_inner = line[i + 1..i + rel_end].trim();
            i += rel_end + 1;
            if tag_inner.is_empty() {
                continue;
            }
            if let Some(closing) = tag_inner.strip_prefix('/') {
                let name = closing
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if let Some(pos) = stack.iter().rposition(|(t, _)| *t == name) {
                    let (orig_tag, start) = stack.remove(pos);
                    stack.truncate(pos);
                    if line_idx > start {
                        regions.push(FoldRegion {
                            start,
                            end: line_idx,
                            summary: format!("… </{orig_tag}> ({} lines)", line_idx - start),
                        });
                    }
                }
            } else if !tag_inner.ends_with('/') {
                let name = tag_inner
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or("");
                if !name.is_empty() && !(html && is_html_void_tag(name)) {
                    stack.push((name.to_ascii_lowercase(), line_idx));
                }
            }
        }
    }
    regions
}

fn leading_spaces(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 2 } else { 1 })
        .sum()
}

fn detect_indent_folds(lines: &[String]) -> Vec<FoldRegion> {
    let mut regions = Vec::new();
    for start in 0..lines.len() {
        let trimmed = lines[start].trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let base_indent = leading_spaces(&lines[start]);
        let mut next = start + 1;
        while next < lines.len() && lines[next].trim().is_empty() {
            next += 1;
        }
        if next >= lines.len() || leading_spaces(&lines[next]) <= base_indent {
            continue;
        }
        let mut end = next;
        let mut j = next + 1;
        while j < lines.len() {
            if lines[j].trim().is_empty() {
                j += 1;
                continue;
            }
            if leading_spaces(&lines[j]) > base_indent {
                end = j;
                j += 1;
            } else {
                break;
            }
        }
        if end > start {
            regions.push(FoldRegion {
                start,
                end,
                summary: format!("… ({} lines)", end - start),
            });
        }
    }
    regions
}

fn detect_yaml_folds(lines: &[String]) -> Vec<FoldRegion> {
    let mut regions = detect_indent_folds(lines);
    // Also fold multi-document YAML sections separated by `---`.
    let doc_starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| (l.trim() == "---").then_some(i))
        .collect();
    if doc_starts.len() > 1 {
        for (idx, &start) in doc_starts.iter().enumerate() {
            let limit = doc_starts.get(idx + 1).copied().unwrap_or(lines.len());
            let mut end = limit.saturating_sub(1);
            while end > start && lines[end].trim().is_empty() {
                end -= 1;
            }
            if end > start {
                regions.push(FoldRegion {
                    start,
                    end,
                    summary: format!("… ({} lines)", end - start),
                });
            }
        }
    }
    regions
}

fn detect_toml_folds(lines: &[String]) -> Vec<FoldRegion> {
    let mut regions = detect_brace_folds(lines);
    let section_starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let t = l.trim();
            (t.starts_with('[') && t.ends_with(']') && !t.contains('=')).then_some(i)
        })
        .collect();
    for (idx, &start) in section_starts.iter().enumerate() {
        let limit = section_starts.get(idx + 1).copied().unwrap_or(lines.len());
        let mut end = limit.saturating_sub(1);
        while end > start && lines[end].trim().is_empty() {
            end -= 1;
        }
        if end > start {
            regions.push(FoldRegion {
                start,
                end,
                summary: format!("… ({} lines)", end - start),
            });
        }
    }
    regions
}

fn detect_stream_folds(lines: &[String]) -> Vec<FoldRegion> {
    let mut regions = Vec::new();
    let mut headers: Vec<(usize, Option<String>)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("[recv")
            || trimmed.starts_with("[sent")
            || trimmed.starts_with("[connected]")
            || trimmed.starts_with("[error]")
            || trimmed.starts_with("[closed")
        {
            let inner_kind = trimmed
                .strip_prefix("[recv · ")
                .and_then(|rest| rest.strip_suffix(']'))
                .map(str::to_owned);
            headers.push((i, inner_kind));
        }
    }
    for (idx, (start, inner_kind)) in headers.iter().enumerate() {
        let limit = headers.get(idx + 1).map(|(s, _)| *s).unwrap_or(lines.len());
        let mut end = limit.saturating_sub(1);
        while end > *start && lines[end].trim().is_empty() {
            end -= 1;
        }
        if end > *start {
            regions.push(FoldRegion {
                start: *start,
                end,
                summary: format!("… ({} lines)", end - *start),
            });
            if let Some(kind) = inner_kind {
                let body_start = *start + 1;
                if end >= body_start {
                    let sub_lines = &lines[body_start..=end];
                    for mut inner in detect_fold_regions(kind, sub_lines) {
                        inner.start += body_start;
                        inner.end += body_start;
                        regions.push(inner);
                    }
                }
            }
        }
    }
    regions
}

fn detect_protobuf_group_folds(lines: &[String]) -> Vec<FoldRegion> {
    // Group consecutive top-level repeated fields with the same field tag.
    let mut regions = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].starts_with(' ') {
            i += 1;
            continue;
        }
        let Some(tag) = lines[i].split_whitespace().next() else {
            i += 1;
            continue;
        };
        if !tag.chars().all(|c| c.is_ascii_digit()) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let mut count = 1usize;
        while j < lines.len() {
            if !lines[j].starts_with(' ') {
                if lines[j].split_whitespace().next() == Some(tag) {
                    count += 1;
                    j += 1;
                    continue;
                }
                break;
            }
            j += 1;
        }
        if count > 1 && j - 1 > i {
            regions.push(FoldRegion {
                start: i,
                end: j - 1,
                summary: format!("… ({} more field #{tag} entries)", count - 1),
            });
        }
        i = j;
    }
    regions
}

fn detect_form_group_folds(lines: &[String]) -> Vec<FoldRegion> {
    let mut regions = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some((key, _)) = lines[i].split_once(" = ") else {
            i += 1;
            continue;
        };
        let mut j = i + 1;
        while j < lines.len()
            && lines[j]
                .split_once(" = ")
                .is_some_and(|(k, _)| k == key)
        {
            j += 1;
        }
        if j - 1 > i {
            regions.push(FoldRegion {
                start: i,
                end: j - 1,
                summary: format!("… ({} more `{key}`)", j - 1 - i),
            });
        }
        i = j;
    }
    regions
}

fn detect_markdown_heading_folds(lines: &[String]) -> Vec<FoldRegion> {
    let headings: Vec<(usize, usize)> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let trimmed = l.trim_start();
            let hashes = trimmed.chars().take_while(|c| *c == '#').count();
            if (1..=6).contains(&hashes) && trimmed.chars().nth(hashes) == Some(' ') {
                Some((i, hashes))
            } else {
                None
            }
        })
        .collect();
    let mut regions = Vec::new();
    for (idx, &(start, level)) in headings.iter().enumerate() {
        let limit = headings[idx + 1..]
            .iter()
            .find(|(_, l)| *l <= level)
            .map(|(s, _)| *s)
            .unwrap_or(lines.len());
        let mut end = limit.saturating_sub(1);
        while end > start && lines[end].trim().is_empty() {
            end -= 1;
        }
        if end > start {
            regions.push(FoldRegion {
                start,
                end,
                summary: format!("… ({} lines)", end - start),
            });
        }
    }
    regions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_structured_bodies_and_keeps_bad_input_readable() {
        for (mime, input, expected) in [
            ("application/json", r#"{"k":[1,2]}"#, "\n  \"k\": ["),
            ("application/xml", "<a><b>1</b></a>", "\n  <b>1</b>"),
            ("text/csv", "k,v\nx,\"y,z\"", "x │ y,z"),
            ("text/yaml", "k: [a, b]", "- a"),
            ("application/toml", "k=2", "k = 2"),
            (
                "application/x-www-form-urlencoded",
                "a=hello+world",
                "a = hello world",
            ),
            ("application/xml", "<a></b>", "<a></b>"),
        ] {
            let (_, output) =
                format_body(input.as_bytes(), mime, &Payload::Text(input.into()));
            assert!(output.contains(expected), "{mime}: {output}");
        }
    }

    #[test]
    fn stream_keeps_original_json_and_non_utf8_bytes_in_order() {
        let mut view = ResponseDetails::default();
        view.stream_event(
            &StreamEvent::Connected {
                metadata: BTreeMap::new(),
            },
        );
        let source = r#"{ "n":  1 }"#;
        let event = StreamEvent::Message {
            metadata: BTreeMap::from([("sipa.presentation.raw-text".into(), source.into())]),
            payload: Payload::Json(serde_json::json!({"n":1})),
        };
        let pretty = view.stream_event(&event);
        assert!(pretty.contains("\n  \"n\": 1"));
        assert_eq!(view.raw_body, format!("[recv]\n{source}"));
        view.stream_event(
            &StreamEvent::Message {
                metadata: BTreeMap::new(),
                payload: Payload::Binary(vec![0, 255]),
            },
        );
        assert!(view.bytes.ends_with(b"[recv]\n\0\xFF"));
        assert!(dump_line(16, &[0, 255, b'A'], 8).starts_with("00000010  00 FF 41"));
    }

    #[test]
    fn protobuf_without_descriptor_reports_wire_types() {
        let out = protobuf_fields(b"\x08\x96\x01\x12\x02ok").unwrap();
        assert!(out.contains("1  Varint  150"));
        assert!(out.contains("2  LengthDelimited  \"ok\""));
        assert!(protobuf_fields(b"\x12\xff").is_none());
    }

    #[test]
    fn folds_all_supported_response_formats() {
        // JSON nested object + array
        let json_lines: Vec<String> = serde_json::to_string_pretty(&serde_json::json!({
            "user": { "id": 1, "roles": ["admin", "dev"] },
            "ok": true
        }))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
        let json_folds = detect_fold_regions("JSON", &json_lines);
        assert!(json_folds.len() >= 3, "expected root, user, and roles folds: {json_folds:?}");

        // XML nested elements
        let xml_lines: Vec<String> = format_xml("<root><item><name>a</name></item></root>")
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        let xml_folds = detect_fold_regions("XML", &xml_lines);
        assert!(xml_folds.len() >= 2, "expected root and item folds: {xml_folds:?}");

        // HTML with void tag <br>
        let html_lines: Vec<String> = "<html>\n  <body>\n    <br>\n    <p>hi</p>\n  </body>\n</html>"
            .lines()
            .map(str::to_owned)
            .collect();
        let html_folds = detect_fold_regions("HTML", &html_lines);
        assert_eq!(html_folds.len(), 2);

        // YAML indentation blocks
        let yaml_lines: Vec<String> = "server:\n  host: localhost\n  ports:\n    - 8080\n    - 8443"
            .lines()
            .map(str::to_owned)
            .collect();
        let yaml_folds = detect_fold_regions("YAML", &yaml_lines);
        assert_eq!(yaml_folds.len(), 2);

        // TOML sections
        let toml_lines: Vec<String> = "[server]\nhost = \"localhost\"\n\n[db]\nport = 5432"
            .lines()
            .map(str::to_owned)
            .collect();
        let toml_folds = detect_fold_regions("TOML", &toml_lines);
        assert_eq!(toml_folds.len(), 2);

        // Stream with nested JSON message
        let stream_lines: Vec<String> = "[connected] Ready\n[recv · JSON]\n{\n  \"a\": 1\n}\n[sent] ping"
            .lines()
            .map(str::to_owned)
            .collect();
        let stream_folds = detect_fold_regions("Stream", &stream_lines);
        assert_eq!(stream_folds.len(), 2); // [recv · JSON] block + inner `{` block

        // Binary, CSV, Form, Text (Markdown)
        let bin_lines: Vec<String> = vec!["16 bytes".into(), "00000000  00 01".into()];
        assert_eq!(detect_fold_regions("Binary", &bin_lines).len(), 1);
        let csv_lines: Vec<String> = vec!["a │ b".into(), "1 │ 2".into(), "3 │ 4".into()];
        assert_eq!(detect_fold_regions("CSV", &csv_lines).len(), 1);
        let form_lines: Vec<String> = vec!["a = 1".into(), "b = 2".into()];
        assert_eq!(detect_fold_regions("Form", &form_lines).len(), 1);
        let md_lines: Vec<String> = "# Title\nhello\n## Sub\nworld"
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(detect_fold_regions("Text", &md_lines).len(), 2);
    }

    #[test]
    fn toggle_collapse_and_expand_skip_hidden_lines() {
        let mut details = ResponseDetails {
            format: "JSON",
            ..Default::default()
        };
        let body = "{\n  \"a\": {\n    \"b\": 1\n  },\n  \"c\": 2\n}";
        details.set_body(body, false);
        assert_eq!(details.visible_body_lines().len(), 6);

        // Collapse inner object at line index 1 ("  \"a\": {")
        details.toggle_fold(1);
        let visible = details.visible_body_lines();
        assert_eq!(visible.len(), 4);
        assert!(visible[1].collapsed);
        assert_eq!(visible[2].line_number, 5); // jumps past lines 3 and 4

        // Collapse all -> only line 0 remains visible
        details.collapse_all();
        assert_eq!(details.visible_body_lines().len(), 1);

        // Expand all -> back to 6 lines
        details.expand_all();
        assert_eq!(details.visible_body_lines().len(), 6);
    }
}
