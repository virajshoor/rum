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

pub struct LspServer {
    documents: HashMap<String, String>,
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
                        "documentSymbolProvider": true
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
            "initialized" => Vec::new(),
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
                    self.documents.insert(uri.clone(), text.to_string());
                    let diags = self.check_document(text);
                    return vec![publish_diagnostics_notification(&uri, diags)];
                }
                Vec::new()
            }
            "textDocument/didChange" => {
                let uri = match params["textDocument"].get("uri").and_then(Value::as_str) {
                    Some(u) => u.to_string(),
                    None => return Vec::new(),
                };
                let changes = match params.get("contentChanges").and_then(Value::as_array) {
                    Some(c) => c,
                    None => return Vec::new(),
                };
                let doc = self.documents.entry(uri.clone()).or_default();
                apply_content_changes(doc, changes);
                let text = doc.clone();
                let diags = self.check_document(&text);
                vec![publish_diagnostics_notification(&uri, diags)]
            }
            "textDocument/didClose" => {
                if let Some(uri) = params["textDocument"].get("uri").and_then(Value::as_str) {
                    self.documents.remove(uri);
                    return vec![publish_diagnostics_notification(uri, Vec::new())];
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
                    .map(|src| extract_document_symbols(src))
                    .unwrap_or_default();
                vec![json_rpc_result(req_id, Value::Array(symbols))]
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

        parse_rum_diagnostics(&output.stdout)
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

fn publish_diagnostics_notification(uri: &str, diagnostics: Vec<Value>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/publishDiagnostics",
        "params": {
            "uri": uri,
            "diagnostics": diagnostics
        }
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

pub fn parse_rum_diagnostics(stdout: &[u8]) -> Vec<Value> {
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
                .saturating_sub(1);
            let col = item
                .get("column")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .saturating_sub(1);

            Some(json!({
                "range": {
                    "start": { "line": line, "character": col },
                    "end": { "line": line, "character": col + 1 }
                },
                "severity": if item["level"]=="warning" {2} else {SEVERITY_ERROR},
                "code": code,
                "source": "rum",
                "message": message
            }))
        })
        .collect()
}

fn span_to_lsp_range<S: Spanned>(node: &S) -> Value {
    let span = node.span();
    let start = span.start();
    let end = span.end();
    json!({
        "start": {
            "line": start.line.saturating_sub(1),
            "character": start.column
        },
        "end": {
            "line": end.line.saturating_sub(1),
            "character": end.column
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

fn collect_item_symbol(item: &syn::Item) -> Option<Value> {
    match item {
        syn::Item::Fn(f) => Some(make_symbol(
            f.sig.ident.to_string(),
            SYMBOL_KIND_FUNCTION,
            span_to_lsp_range(f),
            span_to_lsp_range(&f.sig.ident),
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
                            span_to_lsp_range(field),
                            span_to_lsp_range(ident),
                            Vec::new(),
                        ))
                    })
                    .collect(),
                _ => Vec::new(),
            };
            Some(make_symbol(
                s.ident.to_string(),
                SYMBOL_KIND_STRUCT,
                span_to_lsp_range(s),
                span_to_lsp_range(&s.ident),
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
                        span_to_lsp_range(v),
                        span_to_lsp_range(&v.ident),
                        Vec::new(),
                    )
                })
                .collect();
            Some(make_symbol(
                e.ident.to_string(),
                SYMBOL_KIND_ENUM,
                span_to_lsp_range(e),
                span_to_lsp_range(&e.ident),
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
                        span_to_lsp_range(m),
                        span_to_lsp_range(&m.sig.ident),
                        Vec::new(),
                    )),
                    syn::TraitItem::Const(c) => Some(make_symbol(
                        c.ident.to_string(),
                        SYMBOL_KIND_CONSTANT,
                        span_to_lsp_range(c),
                        span_to_lsp_range(&c.ident),
                        Vec::new(),
                    )),
                    syn::TraitItem::Type(ty) => Some(make_symbol(
                        ty.ident.to_string(),
                        SYMBOL_KIND_TYPE_PARAMETER,
                        span_to_lsp_range(ty),
                        span_to_lsp_range(&ty.ident),
                        Vec::new(),
                    )),
                    _ => None,
                })
                .collect();
            Some(make_symbol(
                t.ident.to_string(),
                SYMBOL_KIND_INTERFACE,
                span_to_lsp_range(t),
                span_to_lsp_range(&t.ident),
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
                        span_to_lsp_range(m),
                        span_to_lsp_range(&m.sig.ident),
                        Vec::new(),
                    )),
                    syn::ImplItem::Const(c) => Some(make_symbol(
                        c.ident.to_string(),
                        SYMBOL_KIND_CONSTANT,
                        span_to_lsp_range(c),
                        span_to_lsp_range(&c.ident),
                        Vec::new(),
                    )),
                    syn::ImplItem::Type(ty) => Some(make_symbol(
                        ty.ident.to_string(),
                        SYMBOL_KIND_TYPE_PARAMETER,
                        span_to_lsp_range(ty),
                        span_to_lsp_range(&ty.ident),
                        Vec::new(),
                    )),
                    _ => None,
                })
                .collect();
            Some(make_symbol(
                name,
                SYMBOL_KIND_CLASS,
                span_to_lsp_range(imp),
                span_to_lsp_range(&imp.self_ty),
                children,
            ))
        }
        syn::Item::Mod(m) => {
            let children = m
                .content
                .as_ref()
                .map(|(_, items)| items.iter().filter_map(collect_item_symbol).collect())
                .unwrap_or_default();
            Some(make_symbol(
                m.ident.to_string(),
                SYMBOL_KIND_MODULE,
                span_to_lsp_range(m),
                span_to_lsp_range(&m.ident),
                children,
            ))
        }
        syn::Item::Const(c) => Some(make_symbol(
            c.ident.to_string(),
            SYMBOL_KIND_CONSTANT,
            span_to_lsp_range(c),
            span_to_lsp_range(&c.ident),
            Vec::new(),
        )),
        syn::Item::Static(s) => Some(make_symbol(
            s.ident.to_string(),
            SYMBOL_KIND_VARIABLE,
            span_to_lsp_range(s),
            span_to_lsp_range(&s.ident),
            Vec::new(),
        )),
        syn::Item::Type(t) => Some(make_symbol(
            t.ident.to_string(),
            SYMBOL_KIND_TYPE_PARAMETER,
            span_to_lsp_range(t),
            span_to_lsp_range(&t.ident),
            Vec::new(),
        )),
        syn::Item::Macro(m) => m.ident.as_ref().map(|ident| {
            make_symbol(
                ident.to_string(),
                SYMBOL_KIND_FUNCTION,
                span_to_lsp_range(m),
                span_to_lsp_range(ident),
                Vec::new(),
            )
        }),
        _ => None,
    }
}

pub fn extract_document_symbols(source: &str) -> Vec<Value> {
    let normalized = rum_compiler::normalized(source).unwrap_or_default();
    let file = match syn::parse_file(&normalized) {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    file.items.iter().filter_map(collect_item_symbol).collect()
}

fn main() {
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
}
