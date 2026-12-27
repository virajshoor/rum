use quote::ToTokens;
use rum_compiler::SourceMap;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use syn::spanned::Spanned;

static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

// LSP SymbolKind constants (LSP 3.17)
const SYMBOL_KIND_MODULE: u64 = 2;
const SYMBOL_KIND_CLASS: u64 = 5;
const SYMBOL_KIND_METHOD: u64 = 6;
const SYMBOL_KIND_FIELD: u64 = 8;
const SYMBOL_KIND_ENUM: u64 = 10;
const SYMBOL_KIND_INTERFACE: u64 = 11;
const SYMBOL_KIND_FUNCTION: u64 = 12;
const SYMBOL_KIND_VARIABLE: u64 = 13;
const SYMBOL_KIND_CONSTANT: u64 = 14;
const SYMBOL_KIND_ENUM_MEMBER: u64 = 22;
const SYMBOL_KIND_STRUCT: u64 = 23;
const SYMBOL_KIND_TYPE_PARAMETER: u64 = 26;

// LSP DiagnosticSeverity
const SEVERITY_ERROR: u64 = 1;

// JSON-RPC error codes
const ERR_METHOD_NOT_FOUND: i64 = -32601;

struct ScratchFile {
    path: PathBuf,
}

impl ScratchFile {
    fn create_with_content(content: &str) -> io::Result<Self> {
        let dir = env::temp_dir();
        let pid = std::process::id();
        for _ in 0..1024 {
            let seq = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("rum-lsp-{}-{}.rum", pid, seq));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    if let Err(err) = file.write_all(content.as_bytes()) {
                        let _ = fs::remove_file(&path);
                        return Err(err);
                    }
                    return Ok(Self { path });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to allocate unique scratch file",
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Clone, Debug, Default)]
struct DocumentState {
    text: String,
    version: Option<i64>,
}

pub struct LspServer {
    documents: HashMap<String, DocumentState>,
    rum_bin: PathBuf,
    shutdown_requested: bool,
    should_exit: bool,
    exit_code: i32,
}

impl LspServer {
    pub fn new() -> Self {
        Self::with_rum_bin(resolve_sibling_rum())
    }

    pub fn with_rum_bin(rum_bin: PathBuf) -> Self {
        Self {
            documents: HashMap::new(),
            rum_bin,
            shutdown_requested: false,
            should_exit: false,
            exit_code: 0,
        }
    }

    pub fn run<R: Read, W: Write>(&mut self, reader: R, mut writer: W) -> io::Result<i32> {
        let mut buf_reader = BufReader::new(reader);
        while !self.should_exit {
            let msg = match read_lsp_message(&mut buf_reader)? {
                Some(m) => m,
                None => break,
            };
            let outgoing = self.handle_message(&msg);
            for out in outgoing {
                write_lsp_message(&mut writer, &out)?;
            }
            writer.flush()?;
        }
        Ok(self.exit_code)
    }

    pub fn handle_message(&mut self, msg: &Value) -> Vec<Value> {
        let method = match msg.get("method").and_then(Value::as_str) {
            Some(m) => m,
            None => return Vec::new(),
        };
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        match method {
            "initialize" => {
                let result = json!({
                    "capabilities": {
                        "textDocumentSync": {
                            "openClose": true,
                            "change": 2
                        },
                        "documentSymbolProvider": true,
                        "hoverProvider": true,
                        "definitionProvider": true
                    },
                    "serverInfo": {
                        "name": "rum-lsp",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                });
                match id {
                    Some(req_id) => vec![json_rpc_result(req_id, result)],
                    None => Vec::new(),
                }
            }
            "initialized" | "$/cancelRequest" => Vec::new(),
            "shutdown" => {
                self.shutdown_requested = true;
                match id {
                    Some(req_id) => vec![json_rpc_result(req_id, Value::Null)],
                    None => Vec::new(),
                }
            }
            "exit" => {
                self.should_exit = true;
                self.exit_code = if self.shutdown_requested { 0 } else { 1 };
                Vec::new()
            }
            "textDocument/didOpen" => {
                let td = &params["textDocument"];
                if let (Some(uri), Some(text)) = (
                    td.get("uri").and_then(Value::as_str),
                    td.get("text").and_then(Value::as_str),
                ) {
                    let uri = uri.to_string();
                    let version = td.get("version").and_then(Value::as_i64);
                    self.documents.insert(
                        uri.clone(),
                        DocumentState {
                            text: text.to_string(),
                            version,
                        },
                    );
                    let diags = self.check_document(text);
                    return vec![publish_diagnostics_notification(&uri, version, diags)];
                }
                Vec::new()
            }
            "textDocument/didChange" => {
                let td = &params["textDocument"];
                let uri = match td.get("uri").and_then(Value::as_str) {
                    Some(u) => u.to_string(),
                    None => return Vec::new(),
                };
                let changes = match params.get("contentChanges").and_then(Value::as_array) {
                    Some(c) => c,
                    None => return Vec::new(),
                };
                let incoming_version = td.get("version").and_then(Value::as_i64);
                let doc = self.documents.entry(uri.clone()).or_default();
                if let (Some(cur), Some(inc)) = (doc.version, incoming_version) {
                    if inc < cur {
                        return Vec::new();
                    }
                }
                if incoming_version.is_some() {
                    doc.version = incoming_version;
                }
                apply_content_changes(&mut doc.text, changes);
                let text = doc.text.clone();
                let version = doc.version;
                let diags = self.check_document(&text);
                vec![publish_diagnostics_notification(&uri, version, diags)]
            }
            "textDocument/didClose" => {
                if let Some(uri) = params["textDocument"].get("uri").and_then(Value::as_str) {
                    self.documents.remove(uri);
                    return vec![publish_diagnostics_notification(uri, None, Vec::new())];
                }
                Vec::new()
            }
            "textDocument/documentSymbol" => {
                let req_id = match id {
                    Some(r) => r,
                    None => return Vec::new(),
                };
                let symbols = params["textDocument"]
                    .get("uri")
                    .and_then(Value::as_str)
                    .and_then(|uri| self.documents.get(uri))
                    .map(|doc| extract_document_symbols(&doc.text))
                    .unwrap_or_default();
                vec![json_rpc_result(req_id, Value::Array(symbols))]
            }
            "textDocument/hover" => {
                let req_id = match id {
                    Some(r) => r,
                    None => return Vec::new(),
                };
                let result = params["textDocument"]
                    .get("uri")
                    .and_then(Value::as_str)
                    .and_then(|uri| self.documents.get(uri))
                    .and_then(|doc| {
                        let line = params["position"]["line"].as_u64()? as usize;
                        let character = params["position"]["character"].as_u64()? as usize;
                        hover_at(&doc.text, line, character)
                    })
                    .unwrap_or(Value::Null);
                vec![json_rpc_result(req_id, result)]
            }
            "textDocument/definition" => {
                let req_id = match id {
                    Some(r) => r,
                    None => return Vec::new(),
                };
                let result = params["textDocument"]
                    .get("uri")
                    .and_then(Value::as_str)
                    .and_then(|uri| {
                        let doc = self.documents.get(uri)?;
                        let line = params["position"]["line"].as_u64()? as usize;
                        let character = params["position"]["character"].as_u64()? as usize;
                        definition_at(uri, &doc.text, line, character)
                    })
                    .unwrap_or(Value::Null);
                vec![json_rpc_result(req_id, result)]
            }
            _ => {
                if let Some(req_id) = id {
                    vec![json_rpc_error(
                        req_id,
                        ERR_METHOD_NOT_FOUND,
                        &format!("Method not found: {}", method),
                    )]
                } else {
                    Vec::new()
                }
            }
        }
    }

    fn check_document(&self, content: &str) -> Vec<Value> {
        let scratch = match ScratchFile::create_with_content(content) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };

        let output = match Command::new(&self.rum_bin)
            .arg("check")
            .arg(scratch.path())
            .arg("--format")
            .arg("json")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
        {
            Ok(o) => o,
            Err(_) => return Vec::new(),
        };

        parse_rum_diagnostics_for_source(&output.stdout, content)
    }
}

impl Default for LspServer {
    fn default() -> Self {
        Self::new()
    }
}

fn resolve_sibling_rum() -> PathBuf {
    let bin_name = format!("rum{}", env::consts::EXE_SUFFIX);
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join(&bin_name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(bin_name)
}

fn json_rpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn json_rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn publish_diagnostics_notification(
    uri: &str,
    version: Option<i64>,
    diagnostics: Vec<Value>,
) -> Value {
    let mut params = json!({
        "uri": uri,
        "diagnostics": diagnostics
    });
    if let Some(v) = version {
        params["version"] = json!(v);
    }
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/publishDiagnostics",
        "params": params
    })
}

pub fn read_lsp_message<R: BufRead>(reader: &mut R) -> io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let bytes_read = reader.read_line(&mut line)?;
        if bytes_read == 0 {
            return Ok(None);
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            if content_length.is_some() {
                break;
            }
            continue;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("Content-Length") {
                let len = value.trim().parse::<usize>().map_err(|e| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid Content-Length: {}", e),
                    )
                })?;
                content_length = Some(len);
            }
        }
    }

    let len = content_length.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length header")
    })?;
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    let value = serde_json::from_slice(&body)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("invalid JSON: {}", e)))?;
    Ok(Some(value))
}

pub fn write_lsp_message<W: Write>(writer: &mut W, msg: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(msg)
        .map_err(|e| io::Error::other(format!("JSON serialize error: {}", e)))?;
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    Ok(())
}

pub fn position_to_byte_offset(text: &str, target_line: usize, target_utf16_col: usize) -> usize {
    let mut line = 0usize;
    let mut line_start = 0usize;
    let bytes = text.as_bytes();

    while line < target_line && line_start < bytes.len() {
        if let Some(pos) = bytes[line_start..].iter().position(|&b| b == b'\n') {
            line_start += pos + 1;
            line += 1;
        } else {
            return text.len();
        }
    }

    if line < target_line {
        return text.len();
    }

    let line_end = bytes[line_start..]
        .iter()
        .position(|&b| b == b'\n')
        .map(|p| {
            let end = line_start + p;
            if end > line_start && bytes[end - 1] == b'\r' {
                end - 1
            } else {
                end
            }
        })
        .unwrap_or(text.len());

    let line_slice = &text[line_start..line_end];
    let mut utf16_col = 0usize;
    for (idx, ch) in line_slice.char_indices() {
        if utf16_col >= target_utf16_col {
            return line_start + idx;
        }
        utf16_col += ch.len_utf16();
    }

    line_end
}

pub fn apply_content_changes(text: &mut String, changes: &[Value]) {
    for change in changes {
        let new_text = match change.get("text").and_then(Value::as_str) {
            Some(t) => t,
            None => continue,
        };
        if let Some(range) = change.get("range").filter(|r| r.is_object()) {
            let start_line = range["start"]["line"].as_u64().unwrap_or(0) as usize;
            let start_char = range["start"]["character"].as_u64().unwrap_or(0) as usize;
            let end_line = range["end"]["line"].as_u64().unwrap_or(0) as usize;
            let end_char = range["end"]["character"].as_u64().unwrap_or(0) as usize;

            let start_byte = position_to_byte_offset(text, start_line, start_char);
            let end_byte = position_to_byte_offset(text, end_line, end_char);
            let (from, to) = if start_byte <= end_byte {
                (start_byte, end_byte)
            } else {
                (end_byte, start_byte)
            };
            text.replace_range(from..to, new_text);
        } else {
            text.clear();
            text.push_str(new_text);
        }
    }
}

pub fn char_col_to_utf16(text: &str, target_line_0based: usize, char_col_0based: usize) -> usize {
    if text.is_empty() {
        return char_col_0based;
    }
    let Some(line) = text.split('\n').nth(target_line_0based) else {
        return char_col_0based;
    };
    let line = line.strip_suffix('\r').unwrap_or(line);
    line.chars()
        .take(char_col_0based)
        .map(char::len_utf16)
        .sum()
}

pub fn parse_rum_diagnostics(stdout: &[u8]) -> Vec<Value> {
    parse_rum_diagnostics_for_source(stdout, "")
}

pub fn parse_rum_diagnostics_for_source(stdout: &[u8], source: &str) -> Vec<Value> {
    let trimmed = match std::str::from_utf8(stdout) {
        Ok(s) => s.trim(),
        Err(_) => return Vec::new(),
    };
    if trimmed.is_empty() {
        return Vec::new();
    }
    let parsed: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let arr = match parsed.as_array() {
        Some(a) => a,
        None => return Vec::new(),
    };

    arr.iter()
        .filter_map(|item| {
            let code = item.get("code").and_then(Value::as_str).unwrap_or("E0000");
            let message = item.get("message").and_then(Value::as_str)?;
            let line = item
                .get("line")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .saturating_sub(1) as usize;
            let col_chars = item
                .get("column")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .saturating_sub(1) as usize;
            let start_char = char_col_to_utf16(source, line, col_chars);

            let (end_line, end_char) = match (
                item.get("end_line").and_then(Value::as_u64),
                item.get("end_column").and_then(Value::as_u64),
            ) {
                (Some(el), Some(ec)) => {
                    let el0 = el.saturating_sub(1) as usize;
                    let ec0 = ec.saturating_sub(1) as usize;
                    let end_u16 = char_col_to_utf16(source, el0, ec0);
                    if el0 > line || (el0 == line && end_u16 > start_char) {
                        (el0, end_u16)
                    } else {
                        (line, start_char + 1)
                    }
                }
                _ => (line, start_char + 1),
            };

            Some(json!({
                "range": {
                    "start": { "line": line, "character": start_char },
                    "end": { "line": end_line, "character": end_char }
                },
                "severity": if item["level"] == "warning" { 2 } else { SEVERITY_ERROR },
                "code": code,
                "source": "rum",
                "message": message
            }))
        })
        .collect()
}

fn span_to_lsp_range<S: Spanned>(node: &S, source: &str, map: &SourceMap) -> Value {
    let span = node.span();
    let start = span.start();
    let end = span.end();
    let (sl1, sc1) = map.map_line_col(start.line, start.column + 1, false);
    let (el1, ec1) = map.map_line_col(end.line, end.column + 1, true);
    let sl0 = sl1.saturating_sub(1);
    let el0 = el1.saturating_sub(1);
    let sc_u16 = char_col_to_utf16(source, sl0, sc1.saturating_sub(1));
    let ec_u16 = char_col_to_utf16(source, el0, ec1.saturating_sub(1));
    json!({
        "start": {
            "line": sl0,
            "character": sc_u16
        },
        "end": {
            "line": el0,
            "character": ec_u16
        }
    })
}

fn make_symbol(
    name: String,
    kind: u64,
    range: Value,
    selection_range: Value,
    children: Vec<Value>,
) -> Value {
    let mut obj = json!({
        "name": name,
        "kind": kind,
        "range": range,
        "selectionRange": selection_range
    });
    if !children.is_empty() {
        obj["children"] = Value::Array(children);
    }
    obj
}

fn type_name(ty: &syn::Type) -> String {
    match ty {
        syn::Type::Path(tp) => tp
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::"),
        syn::Type::Reference(tr) => format!("&{}", type_name(&tr.elem)),
        syn::Type::Tuple(_) => "()".to_string(),
        _ => "_".to_string(),
    }
}

fn path_name(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}

fn collect_item_symbol(item: &syn::Item, source: &str, map: &SourceMap) -> Option<Value> {
    match item {
        syn::Item::Fn(f) => Some(make_symbol(
            f.sig.ident.to_string(),
            SYMBOL_KIND_FUNCTION,
            span_to_lsp_range(f, source, map),
            span_to_lsp_range(&f.sig.ident, source, map),
            Vec::new(),
        )),
        syn::Item::Struct(s) => {
            let children = match &s.fields {
                syn::Fields::Named(named) => named
                    .named
                    .iter()
                    .filter_map(|field| {
                        let ident = field.ident.as_ref()?;
                        Some(make_symbol(
                            ident.to_string(),
                            SYMBOL_KIND_FIELD,
                            span_to_lsp_range(field, source, map),
                            span_to_lsp_range(ident, source, map),
                            Vec::new(),
                        ))
                    })
                    .collect(),
                _ => Vec::new(),
            };
            Some(make_symbol(
                s.ident.to_string(),
                SYMBOL_KIND_STRUCT,
                span_to_lsp_range(s, source, map),
                span_to_lsp_range(&s.ident, source, map),
                children,
            ))
        }
        syn::Item::Enum(e) => {
            let children = e
                .variants
                .iter()
                .map(|v| {
                    make_symbol(
                        v.ident.to_string(),
                        SYMBOL_KIND_ENUM_MEMBER,
                        span_to_lsp_range(v, source, map),
                        span_to_lsp_range(&v.ident, source, map),
                        Vec::new(),
                    )
                })
                .collect();
            Some(make_symbol(
                e.ident.to_string(),
                SYMBOL_KIND_ENUM,
                span_to_lsp_range(e, source, map),
                span_to_lsp_range(&e.ident, source, map),
                children,
            ))
        }
        syn::Item::Trait(t) => {
            let children = t
                .items
                .iter()
                .filter_map(|ti| match ti {
                    syn::TraitItem::Fn(m) => Some(make_symbol(
                        m.sig.ident.to_string(),
                        SYMBOL_KIND_METHOD,
                        span_to_lsp_range(m, source, map),
                        span_to_lsp_range(&m.sig.ident, source, map),
                        Vec::new(),
                    )),
                    syn::TraitItem::Const(c) => Some(make_symbol(
                        c.ident.to_string(),
                        SYMBOL_KIND_CONSTANT,
                        span_to_lsp_range(c, source, map),
                        span_to_lsp_range(&c.ident, source, map),
                        Vec::new(),
                    )),
                    syn::TraitItem::Type(ty) => Some(make_symbol(
                        ty.ident.to_string(),
                        SYMBOL_KIND_TYPE_PARAMETER,
                        span_to_lsp_range(ty, source, map),
                        span_to_lsp_range(&ty.ident, source, map),
                        Vec::new(),
                    )),
                    _ => None,
                })
                .collect();
            Some(make_symbol(
                t.ident.to_string(),
                SYMBOL_KIND_INTERFACE,
                span_to_lsp_range(t, source, map),
                span_to_lsp_range(&t.ident, source, map),
                children,
            ))
        }
        syn::Item::Impl(imp) => {
            let self_ty = type_name(&imp.self_ty);
            let name = match &imp.trait_ {
                Some((_, path, _)) => format!("impl {} for {}", path_name(path), self_ty),
                None => format!("impl {}", self_ty),
            };
            let children = imp
                .items
                .iter()
                .filter_map(|ii| match ii {
                    syn::ImplItem::Fn(m) => Some(make_symbol(
                        m.sig.ident.to_string(),
                        SYMBOL_KIND_METHOD,
                        span_to_lsp_range(m, source, map),
                        span_to_lsp_range(&m.sig.ident, source, map),
                        Vec::new(),
                    )),
                    syn::ImplItem::Const(c) => Some(make_symbol(
                        c.ident.to_string(),
                        SYMBOL_KIND_CONSTANT,
                        span_to_lsp_range(c, source, map),
                        span_to_lsp_range(&c.ident, source, map),
                        Vec::new(),
                    )),
                    syn::ImplItem::Type(ty) => Some(make_symbol(
                        ty.ident.to_string(),
                        SYMBOL_KIND_TYPE_PARAMETER,
                        span_to_lsp_range(ty, source, map),
                        span_to_lsp_range(&ty.ident, source, map),
                        Vec::new(),
                    )),
                    _ => None,
                })
                .collect();
            Some(make_symbol(
                name,
                SYMBOL_KIND_CLASS,
                span_to_lsp_range(imp, source, map),
                span_to_lsp_range(&imp.self_ty, source, map),
                children,
            ))
        }
        syn::Item::Mod(m) => {
            let children = m
                .content
                .as_ref()
                .map(|(_, items)| {
                    items
                        .iter()
                        .filter_map(|it| collect_item_symbol(it, source, map))
                        .collect()
                })
                .unwrap_or_default();
            Some(make_symbol(
                m.ident.to_string(),
                SYMBOL_KIND_MODULE,
                span_to_lsp_range(m, source, map),
                span_to_lsp_range(&m.ident, source, map),
                children,
            ))
        }
        syn::Item::Const(c) => Some(make_symbol(
            c.ident.to_string(),
            SYMBOL_KIND_CONSTANT,
            span_to_lsp_range(c, source, map),
            span_to_lsp_range(&c.ident, source, map),
            Vec::new(),
        )),
        syn::Item::Static(s) => Some(make_symbol(
            s.ident.to_string(),
            SYMBOL_KIND_VARIABLE,
            span_to_lsp_range(s, source, map),
            span_to_lsp_range(&s.ident, source, map),
            Vec::new(),
        )),
        syn::Item::Type(t) => Some(make_symbol(
            t.ident.to_string(),
            SYMBOL_KIND_TYPE_PARAMETER,
            span_to_lsp_range(t, source, map),
            span_to_lsp_range(&t.ident, source, map),
            Vec::new(),
        )),
        syn::Item::Macro(m) => m.ident.as_ref().map(|ident| {
            make_symbol(
                ident.to_string(),
                SYMBOL_KIND_FUNCTION,
                span_to_lsp_range(m, source, map),
                span_to_lsp_range(ident, source, map),
                Vec::new(),
            )
        }),
        _ => None,
    }
}

pub fn extract_document_symbols(source: &str) -> Vec<Value> {
    let Ok((normalized, map)) = rum_compiler::normalized_with_map(source) else {
        return Vec::new();
    };
    let file = match syn::parse_file(&normalized) {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    file.items
        .iter()
        .filter_map(|it| collect_item_symbol(it, source, &map))
        .collect()
}

struct ItemDecl {
    qualified: String,
    short: String,
    declaration: String,
    range: Value,
    is_fn: bool,
}

fn collect_decls(
    items: &[syn::Item],
    prefix: &str,
    source: &str,
    map: &SourceMap,
    out: &mut Vec<ItemDecl>,
) {
    let qual = |name: &str| {
        if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}::{name}")
        }
    };
    for item in items {
        match item {
            syn::Item::Fn(f) => {
                let short = f.sig.ident.to_string();
                out.push(ItemDecl {
                    qualified: qual(&short),
                    short,
                    declaration: f.sig.to_token_stream().to_string(),
                    range: span_to_lsp_range(&f.sig.ident, source, map),
                    is_fn: true,
                });
            }
            syn::Item::Struct(s) => {
                let short = s.ident.to_string();
                out.push(ItemDecl {
                    qualified: qual(&short),
                    short: short.clone(),
                    declaration: format!("struct {short}"),
                    range: span_to_lsp_range(&s.ident, source, map),
                    is_fn: false,
                });
            }
            syn::Item::Enum(e) => {
                let short = e.ident.to_string();
                out.push(ItemDecl {
                    qualified: qual(&short),
                    short: short.clone(),
                    declaration: format!("enum {short}"),
                    range: span_to_lsp_range(&e.ident, source, map),
                    is_fn: false,
                });
            }
            syn::Item::Trait(t) => {
                let short = t.ident.to_string();
                out.push(ItemDecl {
                    qualified: qual(&short),
                    short: short.clone(),
                    declaration: format!("trait {short}"),
                    range: span_to_lsp_range(&t.ident, source, map),
                    is_fn: false,
                });
            }
            syn::Item::Const(c) => {
                let short = c.ident.to_string();
                let ty = c.ty.to_token_stream().to_string();
                out.push(ItemDecl {
                    qualified: qual(&short),
                    short: short.clone(),
                    declaration: format!("const {short}: {ty}"),
                    range: span_to_lsp_range(&c.ident, source, map),
                    is_fn: false,
                });
            }
            syn::Item::Static(s) => {
                let short = s.ident.to_string();
                let ty = s.ty.to_token_stream().to_string();
                out.push(ItemDecl {
                    qualified: qual(&short),
                    short: short.clone(),
                    declaration: format!("static {short}: {ty}"),
                    range: span_to_lsp_range(&s.ident, source, map),
                    is_fn: false,
                });
            }
            syn::Item::Type(t) => {
                let short = t.ident.to_string();
                let ty = t.ty.to_token_stream().to_string();
                out.push(ItemDecl {
                    qualified: qual(&short),
                    short: short.clone(),
                    declaration: format!("type {short} = {ty}"),
                    range: span_to_lsp_range(&t.ident, source, map),
                    is_fn: false,
                });
            }
            syn::Item::Mod(m) => {
                let short = m.ident.to_string();
                let next_prefix = qual(&short);
                out.push(ItemDecl {
                    qualified: next_prefix.clone(),
                    short: short.clone(),
                    declaration: format!("mod {short}"),
                    range: span_to_lsp_range(&m.ident, source, map),
                    is_fn: false,
                });
                if let Some((_, sub_items)) = &m.content {
                    collect_decls(sub_items, &next_prefix, source, map, out);
                }
            }
            _ => {}
        }
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn identifier_query_at(source: &str, line: usize, utf16_col: usize) -> Option<(String, String)> {
    let bytes = source.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut pos = position_to_byte_offset(source, line, utf16_col).min(bytes.len());
    if pos == bytes.len() || !is_ident_byte(bytes[pos]) {
        if pos > 0 && is_ident_byte(bytes[pos - 1]) {
            pos -= 1;
        } else {
            return None;
        }
    }
    let mut start = pos;
    while start > 0 && is_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = pos + 1;
    while end < bytes.len() && is_ident_byte(bytes[end]) {
        end += 1;
    }
    let ident = source.get(start..end)?.to_string();
    // Walk backwards across `::` segments for qualified paths such as `inner::helper`
    let mut path_start = start;
    while path_start >= 2 && &bytes[path_start - 2..path_start] == b"::" {
        let seg_end = path_start - 2;
        if seg_end == 0 || !is_ident_byte(bytes[seg_end - 1]) {
            break;
        }
        let mut seg_start = seg_end;
        while seg_start > 0 && is_ident_byte(bytes[seg_start - 1]) {
            seg_start -= 1;
        }
        path_start = seg_start;
    }
    let full = source.get(path_start..end)?.to_string();
    Some((full, ident))
}

fn resolve_decl<'a>(decls: &'a [ItemDecl], full: &str, ident: &str) -> Option<&'a ItemDecl> {
    decls
        .iter()
        .find(|d| d.qualified == full)
        .or_else(|| decls.iter().find(|d| d.short == ident))
}

pub fn hover_at(source: &str, line: usize, utf16_col: usize) -> Option<Value> {
    let (full, ident) = identifier_query_at(source, line, utf16_col)?;
    let (normalized, map) = rum_compiler::normalized_with_map(source).ok()?;
    let file = syn::parse_file(&normalized).ok()?;
    let mut decls = Vec::new();
    collect_decls(&file.items, "", source, &map, &mut decls);
    let decl = resolve_decl(&decls, &full, &ident)?;

    let mut sections = vec![format!("```rum\n{}\n```", decl.declaration)];
    if decl.is_fn {
        if let Ok(unit) = rum_compiler::frontend(source) {
            let res = unit
                .resources
                .get(&decl.qualified)
                .or_else(|| unit.resources.get(&decl.short));
            if let Some(r) = res {
                if !r["contract"].is_null() {
                    sections.push(format!("Verified contract: `{}`", r["contract"]));
                }
                let mut bounds = Vec::new();
                for key in ["heap", "iterations", "calls", "io", "blocking", "device"] {
                    if let Some(v) = r.get(key) {
                        if !v.is_null() {
                            bounds.push(format!("{key}={v}"));
                        }
                    }
                }
                if !bounds.is_empty() {
                    sections.push(format!("Static resource summary: {}", bounds.join(", ")));
                }
            }
            if let Some(k) = unit.kernels.get(&decl.short) {
                if let Some(nodes) = k.get("nodes") {
                    sections.push(format!("Compiled `@kernel` ({nodes} IR nodes)"));
                }
            }
        }
    }
    sections.push("_Syntactic declaration & contract inspection_".to_string());
    Some(json!({
        "contents": {
            "kind": "markdown",
            "value": sections.join("\n\n")
        }
    }))
}

pub fn definition_at(uri: &str, source: &str, line: usize, utf16_col: usize) -> Option<Value> {
    let (full, ident) = identifier_query_at(source, line, utf16_col)?;
    let (normalized, map) = rum_compiler::normalized_with_map(source).ok()?;
    let file = syn::parse_file(&normalized).ok()?;
    let mut decls = Vec::new();
    collect_decls(&file.items, "", source, &map, &mut decls);
    let decl = resolve_decl(&decls, &full, &ident)?;
    Some(json!({
        "uri": uri,
        "range": decl.range
    }))
}

fn main() {
    match env::args().nth(1).as_deref() {
        Some("--version" | "-V") => {
            println!("rum-lsp {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some("--help" | "-h") => {
            println!(
                "rum-lsp {} • Rum Language Server (stdio JSON-RPC)",
                env!("CARGO_PKG_VERSION")
            );
            return;
        }
        _ => {}
    }
    let mut server = LspServer::new();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let code = match server.run(stdin.lock(), stdout.lock()) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("rum-lsp fatal error: {}", err);
            1
        }
    };
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn frame_message(msg: &Value) -> Vec<u8> {
        let mut buf = Vec::new();
        write_lsp_message(&mut buf, msg).unwrap();
        buf
    }

    fn read_all_messages(bytes: &[u8]) -> Vec<Value> {
        let mut cursor = BufReader::new(Cursor::new(bytes));
        let mut out = Vec::new();
        while let Some(msg) = read_lsp_message(&mut cursor).unwrap() {
            out.push(msg);
        }
        out
    }

    #[cfg(unix)]
    fn create_mock_rum_script(script_body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let seq = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("rum-mock-{}-{}.sh", std::process::id(), seq));
        fs::write(&path, script_body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[test]
    fn test_lsp_framing_roundtrip() {
        let m1 = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}});
        let m2 = json!({"jsonrpc": "2.0", "method": "initialized", "params": {}});
        let mut wire = frame_message(&m1);
        wire.extend(frame_message(&m2));

        let decoded = read_all_messages(&wire);
        assert_eq!(decoded, vec![m1, m2]);
    }

    #[test]
    fn test_incremental_and_full_content_changes() {
        let mut doc = "fn main() {\n    let x = 1;\n}\n".to_string();
        // Replace "1" with "42" on line 1, col 12..13
        apply_content_changes(
            &mut doc,
            &[json!({
                "range": {
                    "start": {"line": 1, "character": 12},
                    "end": {"line": 1, "character": 13}
                },
                "text": "42"
            })],
        );
        assert_eq!(doc, "fn main() {\n    let x = 42;\n}\n");

        // Multi-line insertion
        apply_content_changes(
            &mut doc,
            &[json!({
                "range": {
                    "start": {"line": 1, "character": 15},
                    "end": {"line": 1, "character": 15}
                },
                "text": "\n    let y = x + 1;"
            })],
        );
        assert_eq!(doc, "fn main() {\n    let x = 42;\n    let y = x + 1;\n}\n");

        // Full document replacement (no range)
        apply_content_changes(&mut doc, &[json!({"text": "fn replaced() {}"})]);
        assert_eq!(doc, "fn replaced() {}");
    }

    #[test]
    fn test_utf16_position_mapping() {
        // '🦀' is 4 bytes in UTF-8, 2 code units in UTF-16
        let mut doc = "let s = \"🦀a\";".to_string();
        // UTF-16 offset of 'a': "let s = \"" is 9, '🦀' is 2 => 11
        apply_content_changes(
            &mut doc,
            &[json!({
                "range": {
                    "start": {"line": 0, "character": 11},
                    "end": {"line": 0, "character": 12}
                },
                "text": "b"
            })],
        );
        assert_eq!(doc, "let s = \"🦀b\";");
    }

    #[test]
    fn test_parse_rum_diagnostics() {
        let raw = br#"[{"code":"E001","message":"type mismatch","line":3,"column":5}]"#;
        let diags = parse_rum_diagnostics(raw);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0]["code"], "E001");
        assert_eq!(diags[0]["message"], "type mismatch");
        assert_eq!(diags[0]["source"], "rum");
        assert_eq!(diags[0]["severity"], SEVERITY_ERROR);
        assert_eq!(diags[0]["range"]["start"]["line"], 2);
        assert_eq!(diags[0]["range"]["start"]["character"], 4);
        assert_eq!(diags[0]["range"]["end"]["line"], 2);
        assert_eq!(diags[0]["range"]["end"]["character"], 5);
    }

    #[test]
    fn test_document_symbols_with_syn() {
        let src = r#"
const LIMIT: usize = 10;
struct Point {
    x: i32,
    y: i32,
}
enum Color {
    Red,
    Blue,
}
trait Draw {
    fn draw(&self);
}
impl Draw for Point {
    fn draw(&self) {}
}
mod inner {
    pub fn helper() {}
}
fn main() {}
"#;
        let syms = extract_document_symbols(src);
        let names: Vec<&str> = syms
            .iter()
            .filter_map(|s| s.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            names,
            vec![
                "LIMIT",
                "Point",
                "Color",
                "Draw",
                "impl Draw for Point",
                "inner",
                "main"
            ]
        );

        let point_children: Vec<&str> = syms[1]["children"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(point_children, vec!["x", "y"]);

        let color_children: Vec<&str> = syms[2]["children"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(color_children, vec!["Red", "Blue"]);

        let inner_children: Vec<&str> = syms[5]["children"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(inner_children, vec!["helper"]);

        // Syntax errors return empty symbols gracefully
        assert!(extract_document_symbols("fn broken( {").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn test_end_to_end_open_change_symbols_close_and_scratch_safety() {
        let seq = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let user_file =
            env::temp_dir().join(format!("rum-user-file-{}-{}.rum", std::process::id(), seq));
        let original_user_content = "fn original_on_disk() {}\n";
        fs::write(&user_file, original_user_content).unwrap();

        let last_checked_log = env::temp_dir().join(format!(
            "rum-checked-path-{}-{}.log",
            std::process::id(),
            seq
        ));
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = "check" ] && [ "$3" = "--format" ] && [ "$4" = "json" ]; then
    echo "$2" > "{log}"
    if grep -q "BAD" "$2"; then
        echo '[{{"code":"R100","message":"found BAD","line":2,"column":5}}]'
        exit 1
    else
        echo '[]'
        exit 0
    fi
fi
exit 2
"#,
            log = last_checked_log.display()
        );
        let mock_rum = create_mock_rum_script(&script);

        let uri = format!("file://{}", user_file.display());
        let mut input = Vec::new();
        input.extend(frame_message(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        })));
        input.extend(frame_message(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": uri,
                    "languageId": "rum",
                    "version": 1,
                    "text": "fn alpha() {\n    BAD\n}\n"
                }
            }
        })));
        input.extend(frame_message(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "textDocument/documentSymbol",
            "params": {
                "textDocument": { "uri": uri }
            }
        })));
        input.extend(frame_message(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": uri, "version": 2 },
                "contentChanges": [{
                    "range": {
                        "start": {"line": 1, "character": 4},
                        "end": {"line": 1, "character": 7}
                    },
                    "text": "let ok = 1;"
                }]
            }
        })));
        input.extend(frame_message(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didClose",
            "params": {
                "textDocument": { "uri": uri }
            }
        })));
        input.extend(frame_message(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "shutdown"
        })));
        input.extend(frame_message(&json!({
            "jsonrpc": "2.0",
            "method": "exit"
        })));

        let mut server = LspServer::with_rum_bin(mock_rum.clone());
        let mut output = Vec::new();
        let exit_code = server.run(Cursor::new(input), &mut output).unwrap();
        assert_eq!(exit_code, 0);

        let responses = read_all_messages(&output);
        // 0: initialize response
        assert_eq!(responses[0]["id"], 1);
        assert_eq!(
            responses[0]["result"]["capabilities"]["documentSymbolProvider"],
            true
        );
        assert_eq!(
            responses[0]["result"]["capabilities"]["textDocumentSync"]["change"],
            2
        );

        // 1: publishDiagnostics for didOpen (contains R100)
        assert_eq!(responses[1]["method"], "textDocument/publishDiagnostics");
        assert_eq!(
            responses[1]["params"]["diagnostics"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(responses[1]["params"]["diagnostics"][0]["code"], "R100");
        assert_eq!(
            responses[1]["params"]["diagnostics"][0]["range"]["start"]["line"],
            1
        );
        assert_eq!(
            responses[1]["params"]["diagnostics"][0]["range"]["start"]["character"],
            4
        );

        // 2: documentSymbol response (contains alpha)
        assert_eq!(responses[2]["id"], 2);
        assert_eq!(responses[2]["result"][0]["name"], "alpha");

        // 3: publishDiagnostics for didChange (cleared)
        assert_eq!(responses[3]["method"], "textDocument/publishDiagnostics");
        assert_eq!(
            responses[3]["params"]["diagnostics"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        // 4: publishDiagnostics for didClose (empty)
        assert_eq!(responses[4]["method"], "textDocument/publishDiagnostics");
        assert_eq!(
            responses[4]["params"]["diagnostics"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        // 5: shutdown response
        assert_eq!(responses[5]["id"], 3);
        assert_eq!(responses[5]["result"], Value::Null);

        // Verify user file was never overwritten
        assert_eq!(
            fs::read_to_string(&user_file).unwrap(),
            original_user_content
        );

        // Verify rum checked a scratch file, not the user file, and the scratch file was cleaned up
        let checked_path = PathBuf::from(fs::read_to_string(&last_checked_log).unwrap().trim());
        assert_ne!(checked_path, user_file);
        assert!(
            !checked_path.exists(),
            "scratch file should be removed after check"
        );

        let _ = fs::remove_file(&user_file);
        let _ = fs::remove_file(&last_checked_log);
        let _ = fs::remove_file(&mock_rum);
    }

    #[test]
    fn test_utf16_diagnostics_and_end_span() {
        // Line 0: `let s = "🦀"; let x: i32 = false;`
        // Char index of `false`: 13 chars before `false`, but `🦀` is 2 UTF-16 code units, so UTF-16 col = 14!
        let src = "let s = \"🦀\"; let x = bad;\r\nfn ok() {}\r\n";
        let char_col_1based = src
            .find("bad")
            .map(|b| src[..b].chars().count() + 1)
            .unwrap();
        let end_col_1based = char_col_1based + 3;
        let raw = serde_json::to_vec(&json!([{
            "code": "E0425",
            "message": "cannot find value `bad`",
            "line": 1,
            "column": char_col_1based,
            "end_line": 1,
            "end_column": end_col_1based
        }]))
        .unwrap();
        let diags = parse_rum_diagnostics_for_source(&raw, src);
        assert_eq!(diags.len(), 1);
        let expected_start_u16: usize = src[..src.find("bad").unwrap()]
            .chars()
            .map(char::len_utf16)
            .sum();
        assert_eq!(diags[0]["range"]["start"]["line"], 0);
        assert_eq!(diags[0]["range"]["start"]["character"], expected_start_u16);
        assert_eq!(diags[0]["range"]["end"]["line"], 0);
        assert_eq!(
            diags[0]["range"]["end"]["character"],
            expected_start_u16 + 3
        );
    }

    #[test]
    fn test_hover_definition_and_same_line_noalloc_utf16() {
        let src = "// 🥃\n@noalloc fn helper(x: i32) -> i32 { x + 1 }\nmod inner {\n    pub fn step(v: i32) -> i32 { v * 2 }\n}\nfn main() {\n    let a = helper(3);\n    let b = inner::step(a);\n    let _ = b;\n}\n";
        let uri = "file:///tmp/demo.rum";

        // Symbols should map `helper` back to its true original column (after `@noalloc fn `)
        let syms = extract_document_symbols(src);
        let helper_sym = syms.iter().find(|s| s["name"] == "helper").unwrap();
        let line1 = src.lines().nth(1).unwrap();
        let expected_col = line1.find("helper").unwrap();
        assert_eq!(helper_sym["selectionRange"]["start"]["line"], 1);
        assert_eq!(
            helper_sym["selectionRange"]["start"]["character"],
            expected_col
        );

        // Hover on `helper` call on line 6
        let call_col = src.lines().nth(6).unwrap().find("helper").unwrap();
        let hover = hover_at(src, 6, call_col + 2).expect("expected hover");
        let md = hover["contents"]["value"].as_str().unwrap();
        assert!(md.contains("fn helper"), "{md}");
        assert!(md.contains("Verified contract"), "{md}");
        assert!(
            md.contains("Syntactic declaration & contract inspection"),
            "{md}"
        );

        // Go-to-definition on `helper` call -> line 1
        let def = definition_at(uri, src, 6, call_col + 1).expect("expected def");
        assert_eq!(def["uri"], uri);
        assert_eq!(def["range"]["start"]["line"], 1);
        assert_eq!(def["range"]["start"]["character"], expected_col);

        // Go-to-definition on qualified `inner::step` -> line 3
        let step_call_col = src.lines().nth(7).unwrap().find("step").unwrap();
        let def_step =
            definition_at(uri, src, 7, step_call_col + 1).expect("expected inner::step def");
        let expected_step_col = src.lines().nth(3).unwrap().find("step").unwrap();
        assert_eq!(def_step["range"]["start"]["line"], 3);
        assert_eq!(def_step["range"]["start"]["character"], expected_step_col);
    }

    #[test]
    fn test_stale_version_ignored_and_cancel_request_handled() {
        let mut server = LspServer::with_rum_bin(PathBuf::from("/nonexistent-rum"));
        let uri = "file:///tmp/ver.rum";

        let init = server.handle_message(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        }));
        assert_eq!(init[0]["result"]["capabilities"]["hoverProvider"], true);
        assert_eq!(
            init[0]["result"]["capabilities"]["definitionProvider"],
            true
        );

        let open = server.handle_message(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": uri,
                    "version": 5,
                    "text": "fn newer() {}\n"
                }
            }
        }));
        assert_eq!(open[0]["params"]["version"], 5);

        // Stale version 3 must be ignored without clobbering document text
        let stale = server.handle_message(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": uri, "version": 3 },
                "contentChanges": [{ "text": "fn stale() {}\n" }]
            }
        }));
        assert!(stale.is_empty());

        let syms = server.handle_message(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "textDocument/documentSymbol",
            "params": { "textDocument": { "uri": uri } }
        }));
        assert_eq!(syms[0]["result"][0]["name"], "newer");

        // $/cancelRequest produces no error response
        let cancel = server.handle_message(&json!({
            "jsonrpc": "2.0",
            "method": "$/cancelRequest",
            "params": { "id": 99 }
        }));
        assert!(cancel.is_empty());
    }
}
