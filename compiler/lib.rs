#[path = "../barrel/mod.rs"]
pub mod barrel;
pub mod contracts;
pub mod driver;
use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use serde_json::{json, Value};
use syn::{spanned::Spanned, visit::Visit};

pub struct Unit {
    pub source: String,
    pub ast: syn::File,
    pub resources: Value,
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
pub fn normalized(src: &str) -> Result<String, Vec<Value>> {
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
        if a.path().is_ident("budget") {
            self.0.push(a.span())
        }
    }
}
pub fn frontend(src: &str) -> Result<Unit, Vec<Value>> {
    let mut source = normalized(src)?;
    let mut ast = syn::parse_str::<syn::File>(&source)
        .map_err(|e| vec![diagnostic("R0002", &e, e.span())])?;
    let mut symbols = json!({});
    let mut budgets = Budgets::default();
    budgets.visit_file(&ast);
    for item in &ast.items {
        if let syn::Item::Fn(f) = item {
            let mut index = Index::default();
            index.visit_item_fn(f);
            symbols[f.sig.ident.to_string()] = json!({"signature":f.sig.to_token_stream().to_string(),"line":f.sig.ident.span().start().line,"calls":index.calls,"bindings":index.bindings});
        }
    }
    let (resources, mut errors) = contracts::analyse(&mut ast);
    let mut remaining = Budgets::default();
    remaining.visit_file(&ast);
    for span in remaining.0 {
        errors.push(diagnostic("R0003", "unsupported budget location", span))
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
    Ok(Unit {
        source,
        ast,
        resources,
        symbols,
    })
}
mod check_cache;
pub mod header;
