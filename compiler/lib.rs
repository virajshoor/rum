#[path = "../barrel/mod.rs"]
pub mod barrel;
pub mod contracts;
pub mod driver;
mod kernel;
mod short;
use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use serde_json::{json, Value};
use syn::{spanned::Spanned, visit::Visit};

pub struct Unit {
    pub source: String,
    pub ast: syn::File,
    pub resources: Value,
    pub kernels: Value,
    pub symbols: Value,
    pub source_map: SourceMap,
}

#[derive(Clone, Debug, Default)]
pub struct SourceMap {
    orig_text: String,
    rewritten_text: String,
    orig_line_starts: Vec<usize>,
    rewritten_line_starts: Vec<usize>,
    /// Sorted non-overlapping byte edits applied to original source:
    /// (orig_start, orig_end, new_len)
    edits: Vec<(usize, usize, usize)>,
}

fn compute_line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

fn line_col_to_byte(
    text: &str,
    line_starts: &[usize],
    line_1based: usize,
    col_1based: usize,
) -> Option<usize> {
    if line_1based == 0 || line_1based > line_starts.len() {
        return None;
    }
    let start = line_starts[line_1based - 1];
    let mut end = line_starts.get(line_1based).copied().unwrap_or(text.len());
    if end > start && text.as_bytes()[end - 1] == b'\n' {
        end -= 1;
    }
    if end > start && text.as_bytes()[end - 1] == b'\r' {
        end -= 1;
    }
    let target_chars = col_1based.saturating_sub(1);
    let line_slice = &text[start..end];
    for (count, (idx, _)) in line_slice.char_indices().enumerate() {
        if count == target_chars {
            return Some(start + idx);
        }
    }
    Some(end)
}

fn byte_to_line_col(text: &str, line_starts: &[usize], byte: usize) -> (usize, usize) {
    let byte = byte.min(text.len());
    let line_idx = match line_starts.binary_search(&byte) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1),
    };
    let line_start = line_starts[line_idx];
    let safe_end = if text.is_char_boundary(byte) {
        byte
    } else {
        let mut b = byte;
        while b > line_start && !text.is_char_boundary(b) {
            b -= 1;
        }
        b
    };
    let col = text[line_start..safe_end].chars().count() + 1;
    (line_idx + 1, col)
}

impl SourceMap {
    fn new(orig: &str, rewritten: &str, edits: Vec<(usize, usize, usize)>) -> Self {
        Self {
            orig_line_starts: compute_line_starts(orig),
            rewritten_line_starts: compute_line_starts(rewritten),
            edits,
            orig_text: orig.to_owned(),
            rewritten_text: rewritten.to_owned(),
        }
    }

    pub fn orig_line_count(&self) -> usize {
        self.orig_line_starts.len()
    }

    fn map_byte_to_orig(&self, rewritten_byte: usize, is_end: bool) -> usize {
        let mut delta: isize = 0;
        for &(orig_start, orig_end, new_len) in &self.edits {
            let rw_start = (orig_start as isize + delta) as usize;
            let rw_end = rw_start + new_len;
            if rewritten_byte <= rw_start {
                return (rewritten_byte as isize - delta).max(0) as usize;
            }
            if rewritten_byte < rw_end {
                return if is_end { orig_end } else { orig_start };
            }
            delta += new_len as isize - (orig_end - orig_start) as isize;
        }
        (rewritten_byte as isize - delta).clamp(0, self.orig_text.len() as isize) as usize
    }

    pub fn map_line_col(
        &self,
        line_1based: usize,
        col_1based: usize,
        is_end: bool,
    ) -> (usize, usize) {
        if self.edits.is_empty() {
            return (line_1based, col_1based);
        }
        let Some(rw_byte) = line_col_to_byte(
            &self.rewritten_text,
            &self.rewritten_line_starts,
            line_1based,
            col_1based,
        ) else {
            return (line_1based, col_1based);
        };
        let orig_byte = self.map_byte_to_orig(rw_byte, is_end);
        byte_to_line_col(&self.orig_text, &self.orig_line_starts, orig_byte)
    }

    pub fn remap_diagnostic(&self, diag: &mut Value) {
        if self.edits.is_empty() {
            return;
        }
        if let (Some(line), Some(col)) = (diag["line"].as_u64(), diag["column"].as_u64()) {
            let (ol, oc) = self.map_line_col(line as usize, col as usize, false);
            diag["line"] = json!(ol);
            diag["column"] = json!(oc);
        }
        if let (Some(eline), Some(ecol)) = (diag["end_line"].as_u64(), diag["end_column"].as_u64())
        {
            let (ol, oc) = self.map_line_col(eline as usize, ecol as usize, true);
            diag["end_line"] = json!(ol);
            diag["end_column"] = json!(oc);
        }
        if let Some(steps) = diag.get_mut("call_path").and_then(Value::as_array_mut) {
            for step in steps {
                if let (Some(line), Some(col)) = (step["line"].as_u64(), step["column"].as_u64()) {
                    let (ol, oc) = self.map_line_col(line as usize, col as usize, false);
                    step["line"] = json!(ol);
                    step["column"] = json!(oc);
                }
                if let (Some(eline), Some(ecol)) =
                    (step["end_line"].as_u64(), step["end_column"].as_u64())
                {
                    let (ol, oc) = self.map_line_col(eline as usize, ecol as usize, true);
                    step["end_line"] = json!(ol);
                    step["end_column"] = json!(oc);
                }
            }
        }
    }

    pub fn remap_diagnostics(&self, diags: &mut [Value]) {
        for d in diags {
            self.remap_diagnostic(d);
        }
    }
}

pub fn diagnostic(code: &str, msg: impl ToString, span: proc_macro2::Span) -> Value {
    let p = span.start();
    let q = span.end();
    json!({"code":code,"message":msg.to_string(),"line":p.line,"column":p.column+1,"end_line":q.line,"end_column":q.column+1})
}
// Rewrite token positions only, preserving string literals, comments and source lines.
fn normalize(stream: TokenStream, edits: &mut Vec<(std::ops::Range<usize>, String)>) {
    let t: Vec<_> = stream.into_iter().collect();
    for (i, token) in t.iter().enumerate() {
        if let TokenTree::Group(g) = token {
            normalize(g.stream(), edits)
        }
        if !matches!(token, TokenTree::Punct(p) if p.as_char()=='@') {
            continue;
        }
        // Only item prefixes start an annotation. Preserve pattern bindings
        // such as Some(x @ kernel(_)) and macro metavariables.
        if let [TokenTree::Ident(id), next, ..] = &t[i + 1..] {
            if !matches!(next,TokenTree::Ident(k) if matches!(k.to_string().as_str(),"fn"|"pub"|"const"|"async"|"unsafe"|"extern"))
                && !matches!(next,TokenTree::Punct(p) if matches!(p.as_char(),'@'|'#'))
                && (id == "kernel" || id == "noalloc")
            {
                continue;
            }
            let attr = match id.to_string().as_str() {
                "kernel" => Some("kernel]"),
                "noalloc" => Some("budget(heap=0)]"),
                _ => None,
            };
            if let Some(attr) = attr {
                edits.push((token.span().byte_range(), "#[".into()));
                edits.push((id.span().byte_range(), attr.into()));
            }
        }
        if let [TokenTree::Ident(id), TokenTree::Group(g), ..] = &t[i + 1..] {
            if id == "budget" && g.delimiter() == proc_macro2::Delimiter::Parenthesis {
                edits.push((token.span().byte_range(), "#[".into()));
                for v in g.stream() {
                    if matches!(&v,TokenTree::Punct(p) if p.as_char()==':') {
                        edits.push((v.span().byte_range(), "=".into()))
                    }
                }
                let end = g.span().byte_range().end;
                edits.push((end..end, "]".into()));
            }
        }
    }
}
fn attributes_with_map(src: &str) -> Result<(String, SourceMap), Vec<Value>> {
    let stream = src
        .parse::<TokenStream>()
        .map_err(|e| vec![diagnostic("R0001", &e, e.span())])?;
    let mut edits = vec![];
    normalize(stream, &mut edits);
    let mut s = src.to_owned();
    edits.sort_by_key(|x| x.0.start);
    let map_edits: Vec<(usize, usize, usize)> = edits
        .iter()
        .map(|(r, v)| (r.start, r.end, v.len()))
        .collect();
    for (r, v) in edits.into_iter().rev() {
        s.replace_range(r, &v)
    }
    let map = SourceMap::new(src, &s, map_edits);
    Ok((s, map))
}
pub fn normalized_with_map(src: &str) -> Result<(String, SourceMap), Vec<Value>> {
    let (mut s, map) = attributes_with_map(src)?;
    if s.contains('=') {
        short::expand(&mut s).map_err(|e| {
            let mut d = vec![diagnostic("R0002", &e, e.span())];
            map.remap_diagnostics(&mut d);
            d
        })?;
    }
    Ok((s, map))
}
pub fn normalized(src: &str) -> Result<String, Vec<Value>> {
    normalized_with_map(src).map(|(s, _)| s)
}
#[derive(Default)]
struct Index {
    calls: Vec<String>,
    bindings: Vec<Value>,
}
impl<'a> Visit<'a> for Index {
    fn visit_expr_call(&mut self, c: &'a syn::ExprCall) {
        self.calls.push(c.func.to_token_stream().to_string());
        syn::visit::visit_expr_call(self, c)
    }
    fn visit_pat_ident(&mut self, p: &'a syn::PatIdent) {
        self.bindings.push(json!({"name":p.ident.to_string(),"mutable":p.mutability.is_some(),"line":p.span().start().line}));
        syn::visit::visit_pat_ident(self, p)
    }
}
#[derive(Default)]
struct Budgets(Vec<proc_macro2::Span>);
impl<'a> Visit<'a> for Budgets {
    fn visit_attribute(&mut self, a: &'a syn::Attribute) {
        if a.path().is_ident("budget") || a.path().is_ident("kernel") {
            self.0.push(a.span())
        }
    }
}
pub fn frontend(src: &str) -> Result<Unit, Vec<Value>> {
    let (mut source, source_map) = attributes_with_map(src)?;
    let mut ast = syn::parse_str::<syn::File>(&source)
        .or_else(|e| {
            if source.contains('=') && short::expand(&mut source)? {
                syn::parse_str(&source)
            } else {
                Err(e)
            }
        })
        .map_err(|e| {
            let mut errs = vec![diagnostic("R0002", &e, e.span())];
            source_map.remap_diagnostics(&mut errs);
            errs
        })?;
    let mut symbols = json!({});
    let mut budgets = Budgets::default();
    budgets.visit_file(&ast);
    let mut kernels = json!({});
    let mut generated = String::new();
    for item in &mut ast.items {
        if let syn::Item::Fn(f) = item {
            if let Some(i) = f.attrs.iter().position(|a| a.path().is_ident("kernel")) {
                let attr = f.attrs.remove(i);
                if !matches!(attr.meta, syn::Meta::Path(_)) {
                    let mut errs =
                        vec![diagnostic("R4001", "@kernel takes no options", attr.span())];
                    source_map.remap_diagnostics(&mut errs);
                    return Err(errs);
                }
                let (info, tokens) = kernel::lower(f).map_err(|e| {
                    let mut errs = vec![e];
                    source_map.remap_diagnostics(&mut errs);
                    errs
                })?;
                kernels[f.sig.ident.to_string()] = info;
                generated.push('\n');
                generated.push_str(&tokens.to_string());
            }
            let mut index = Index::default();
            index.visit_item_fn(f);
            symbols[f.sig.ident.to_string()] = json!({"signature":f.sig.to_token_stream().to_string(),"line":f.sig.ident.span().start().line,"calls":index.calls,"bindings":index.bindings});
        }
    }
    let (resources, mut errors) = contracts::analyse(&mut ast);
    let mut remaining = Budgets::default();
    remaining.visit_file(&ast);
    for span in remaining.0 {
        errors.push(diagnostic(
            "R0003",
            "unsupported budget or kernel location",
            span,
        ))
    }
    if !errors.is_empty() {
        source_map.remap_diagnostics(&mut errors);
        return Err(errors);
    }
    for span in budgets.0.into_iter().rev() {
        let r = span.byte_range();
        let blank = source[r.clone()]
            .chars()
            .map(|c| if c == '\n' { c } else { ' ' })
            .collect::<String>();
        source.replace_range(r, &blank)
    }
    source.push_str(&generated);
    Ok(Unit {
        kernels,
        source,
        ast,
        resources,
        symbols,
        source_map,
    })
}
mod check_cache;
pub mod header;
