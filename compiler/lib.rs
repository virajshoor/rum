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
fn attributes(src: &str) -> Result<String, Vec<Value>> {
    let stream = src
        .parse::<TokenStream>()
        .map_err(|e| vec![diagnostic("R0001", &e, e.span())])?;
    let mut edits = vec![];
    normalize(stream, &mut edits);
    let mut s = src.to_owned();
    edits.sort_by_key(|x| x.0.start);
    for (r, v) in edits.into_iter().rev() {
        s.replace_range(r, &v)
    }
    Ok(s)
}
pub fn normalized(src: &str) -> Result<String, Vec<Value>> {
    let mut s = attributes(src)?;
    if s.contains('=') {
        short::expand(&mut s).map_err(|e| vec![diagnostic("R0002", &e, e.span())])?;
    }
    Ok(s)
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
    let mut source = attributes(src)?;
    let mut ast = syn::parse_str::<syn::File>(&source)
        .or_else(|e| {
            if source.contains('=') && short::expand(&mut source)? {
                syn::parse_str(&source)
            } else {
                Err(e)
            }
        })
        .map_err(|e| vec![diagnostic("R0002", &e, e.span())])?;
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
                    return Err(vec![diagnostic(
                        "R4001",
                        "@kernel takes no options",
                        attr.span(),
                    )]);
                }
                let (info, tokens) = kernel::lower(f).map_err(|e| vec![e])?;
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
    })
}
mod check_cache;
pub mod header;
