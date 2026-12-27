//! Closed-world effect analysis. No unknown operation is assigned a zero cost.
use proc_macro2::Span;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use syn::{spanned::Spanned, visit::Visit, Expr, Item, ItemFn, Lit, Pat, Stmt, Type};

type Bound = Option<u64>;
type Failure = (Span, String);
type Result<T> = std::result::Result<T, Failure>;
const KEYS: [&str; 6] = ["heap", "iterations", "calls", "io", "blocking", "device"];

#[derive(Clone, Copy)]
struct Cost {
    bounds: [Bound; 6],
    // Keep a contributing operation for each nonzero or unknown bound.
    evidence: [Option<Span>; 6],
}
const ZERO: Cost = Cost {
    bounds: [Some(0); 6],
    evidence: [None; 6],
};

impl Cost {
    fn add(&mut self, other: Self) {
        for (i, (a, b)) in self.bounds.iter_mut().zip(other.bounds).enumerate() {
            if *a == Some(0) || b.is_none() {
                self.evidence[i] = other.evidence[i];
            }
            *a = a.zip(b).and_then(|(x, y)| x.checked_add(y));
        }
    }

    fn repeat(mut self, count: Bound, span: Span) -> Self {
        self.bounds[1] = self.bounds[1].and_then(|n| n.checked_add(1));
        self.evidence[1] = Some(span);
        for a in &mut self.bounds {
            *a = match (*a, count) {
                (Some(0), _) | (_, Some(0)) => Some(0),
                (Some(x), Some(y)) => x.checked_mul(y),
                _ => None,
            }
        }
        self
    }
}

fn diagnostic((span, message): Failure, code: &str) -> Value {
    let start = span.start();
    let end = span.end();
    json!({"code":code, "message":message,"line":start.line,"column":start.column+1,
        "end_line":end.line,"end_column":end.column+1})
}

fn number(expr: &Expr) -> Bound {
    if let Expr::Lit(l) = expr {
        if let Lit::Int(n) = &l.lit {
            return n.base10_parse().ok();
        }
    }
    None
}

// A parent crate can relax the overflowing_literals lint. A wrapped
// lower endpoint (255i8 becomes -1) could make a supposedly empty
// range nonempty. Unsuffixed endpoints can infer any integer type.
// Only the lower endpoint needs this guard: wrapping a nonnegative
// upper endpoint cannot increase it.
fn lower_endpoint(expr: &Expr) -> Bound {
    let value = number(expr)?;
    let Expr::Lit(syn::ExprLit {
        lit: Lit::Int(n), ..
    }) = expr
    else {
        return None;
    };
    let max = match n.suffix() {
        "" | "i8" => i8::MAX as u64,
        "u8" => u8::MAX as u64,
        "isize" | "i16" => i16::MAX as u64,
        "usize" | "u16" => u16::MAX as u64,
        "i32" => i32::MAX as u64,
        "u32" => u32::MAX as u64,
        "i64" => i64::MAX as u64,
        "u64" | "u128" | "i128" => u64::MAX,
        _ => return None,
    };
    (value <= max).then_some(value)
}

fn primitive(s: &str) -> bool {
    matches!(
        s.trim_start_matches("r#"),
        "u8" | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "bool"
            | "char"
            | "f32"
            | "f64"
            | "str"
    )
}

fn safe_type(ty: &Type) -> bool {
    match ty {
        Type::Path(t) => {
            t.qself.is_none()
                && t.path
                    .get_ident()
                    .is_some_and(|i| primitive(&i.to_string()))
        }
        Type::Reference(r) => safe_type(&r.elem),
        Type::Tuple(t) => t.elems.iter().all(safe_type),
        Type::Array(a) => safe_type(&a.elem) && number(&a.len).is_some(),
        Type::Slice(s) => safe_type(&s.elem),
        Type::Paren(p) => safe_type(&p.elem),
        _ => false,
    }
}

struct Attributes(Option<Failure>);
impl<'ast> Visit<'ast> for Attributes {
    fn visit_attribute(&mut self, a: &'ast syn::Attribute) {
        if !a.path().is_ident("doc") && self.0.is_none() {
            self.0 = Some((a.span(), "attributes may change the verified syntax".into()));
        }
    }
}

/// Dependencies are lowered into child modules. The crate embedding a checked
/// module must not replace the absolute `::std` path with an alias, including
/// one emitted by an item macro. Require the standard prelude on stable Rust.
pub fn trusted_root(file: &syn::File) -> bool {
    file.attrs.iter().all(|a| {
        ["doc", "allow", "warn", "deny", "forbid", "expect"]
            .iter()
            .any(|k| a.path().is_ident(k))
    }) && !file
        .items
        .iter()
        .any(|i| matches!(i, Item::ExternCrate(_) | Item::Macro(_) | Item::Verbatim(_)))
}

// Reject name resolution that could replace a primitive or inject extra bindings.
fn environment(file: &syn::File) -> Result<()> {
    if let Some(a) = file.attrs.iter().find(|a| !a.path().is_ident("doc")) {
        return Err((
            a.span(),
            "crate attributes are outside contract analysis".into(),
        ));
    }
    let mut seen = HashSet::new();
    for item in &file.items {
        let id = match item {
            Item::Fn(f) if seen.insert(f.sig.ident.to_string()) => continue,
            Item::Struct(s)=> &s.ident,
            Item::Enum(s)=> &s.ident,
            Item::Mod(m)=> &m.ident,
            Item::Const(_) | Item::Static(_) | Item::ForeignMod(_) => continue,
            Item::Type(t)=> &t.ident,
            _=>return Err((item.span(),"cannot prove name resolution with imports, impls, traits, item macros or duplicate functions".into())),
        };
        if primitive(&id.to_string()) {
            return Err((id.span(), "primitive type shadowed".into()));
        }
    }
    Ok(())
}

struct Graph<'a> {
    functions: BTreeMap<String, &'a ItemFn>,
    visiting: HashSet<String>,
    cache: HashMap<String, Result<Cost>>,
}

impl Graph<'_> {
    fn resolve(&mut self, name: &str, span: Span) -> Result<Cost> {
        if let Some(old) = self.cache.get(name) {
            return old.clone();
        }
        let Some(&f) = self.functions.get(name) else {
            return Err((span, format!("unresolved call to {name}")));
        };
        if self.visiting.len() >= 128 || !self.visiting.insert(name.into()) {
            return Err((
                span,
                format!("recursive or excessively deep call to {name}"),
            ));
        }
        let result = self
            .function(f)
            .map_err(|(s, m)| (s, format!("{name} → {m}")));
        self.visiting.remove(name);
        self.cache.insert(name.into(), result.clone());
        result
    }

    fn function(&mut self, f: &ItemFn) -> Result<Cost> {
        let mut attrs = Attributes(None);
        attrs.visit_item_fn(f);
        if let Some(e) = attrs.0 {
            return Err(e);
        }
        let sig = &f.sig;
        if sig.asyncness.is_some()
            || sig.unsafety.is_some()
            || sig.abi.is_some()
            || !sig.generics.params.is_empty()
            || sig.generics.where_clause.is_some()
            || matches!(&sig.output,syn::ReturnType::Type(_,t) if !safe_type(t))
        {
            return Err((sig.span(), "unsupported signature or return type".into()));
        }
        let mut scope = Scope {
            graph: self,
            locals: Vec::new(),
        };
        for arg in &sig.inputs {
            if let syn::FnArg::Typed(a) = arg {
                if safe_type(&a.ty) {
                    scope.bind(&a.pat)?;
                    continue;
                }
            }
            return Err((
                arg.span(),
                "parameter may have custom operators or destruction".into(),
            ));
        }
        scope.block(&f.block)
    }
}

struct Scope<'g, 'a> {
    graph: &'g mut Graph<'a>,
    locals: Vec<String>,
}

impl Scope<'_, '_> {
    fn bind(&mut self, p: &Pat) -> Result<()> {
        match p {
            Pat::Ident(i) if i.subpat.is_none() => self.locals.push(i.ident.to_string()),
            Pat::Wild(_) => (),
            Pat::Type(t) if safe_type(&t.ty) => self.bind(&t.pat)?,
            _ => return Err((p.span(), "unsupported binding or type".into())),
        }
        Ok(())
    }

    fn block(&mut self, b: &syn::Block) -> Result<Cost> {
        let n = self.locals.len();
        let mut total = ZERO;
        for stmt in &b.stmts {
            match stmt {
                Stmt::Local(l) => {
                    if let Some(init) = &l.init {
                        if init.diverge.is_some() {
                            return Err((l.span(), "let-else is unsupported".into()));
                        }
                        total.add(self.expr(&init.expr)?);
                    } else {
                        return Err((l.span(), "uninitialised local".into()));
                    }
                    self.bind(&l.pat)?;
                }
                Stmt::Expr(x, _) => total.add(self.expr(x)?),
                _ => {
                    return Err((
                        stmt.span(),
                        "macro or local item has unknown effects".into(),
                    ))
                }
            }
        }
        self.locals.truncate(n);
        Ok(total)
    }

    fn expr(&mut self, x: &Expr) -> Result<Cost> {
        let mut total = ZERO;
        match x {
            Expr::Lit(_) | Expr::Continue(_) => (),
            Expr::Path(p)
                if p.qself.is_none()
                    && p.path
                        .get_ident()
                        .is_some_and(|i| self.locals.contains(&i.to_string())) => {}
            Expr::Unary(u) => return self.expr(&u.expr),
            Expr::Reference(r) => return self.expr(&r.expr),
            Expr::Paren(p) => return self.expr(&p.expr),
            Expr::Cast(c) if safe_type(&c.ty) => return self.expr(&c.expr),
            Expr::MethodCall(m)
                if m.method == "len" && m.args.is_empty() && m.turbofish.is_none() =>
            {
                return self.expr(&m.receiver)
            }
            Expr::Block(b) => return self.block(&b.block),
            Expr::Index(i) => {
                total.add(self.expr(&i.expr)?);
                total.add(self.expr(&i.index)?);
            }
            Expr::Assign(a) => {
                total.add(self.expr(&a.left)?);
                total.add(self.expr(&a.right)?);
            }
            Expr::Binary(a) => {
                total.add(self.expr(&a.left)?);
                total.add(self.expr(&a.right)?);
            }
            Expr::Array(a) => {
                for e in &a.elems {
                    total.add(self.expr(e)?)
                }
            }
            Expr::Tuple(t) => {
                for e in &t.elems {
                    total.add(self.expr(e)?)
                }
            }
            Expr::Repeat(r) if number(&r.len).is_some() => return self.expr(&r.expr),
            Expr::Return(r) => {
                if let Some(e) = &r.expr {
                    return self.expr(e);
                }
            }
            Expr::Break(b) => {
                if let Some(e) = &b.expr {
                    return self.expr(e);
                }
            }
            Expr::If(i) => {
                total.add(self.expr(&i.cond)?);
                total.add(self.block(&i.then_branch)?);
                if let Some((_, other)) = &i.else_branch {
                    total.add(self.expr(other)?)
                }
            }
            Expr::ForLoop(f) => {
                let count = if let Expr::Range(r) = &*f.expr {
                    let (Some(lo), Some(hi)) = (&r.start, &r.end) else {
                        return Err((r.span(), "open range".into()));
                    };
                    total.add(self.expr(lo)?);
                    total.add(self.expr(hi)?);
                    lower_endpoint(lo).zip(number(hi)).and_then(|(a, b)| {
                        if a > b {
                            Some(0)
                        } else {
                            (b - a).checked_add(u64::from(matches!(
                                r.limits,
                                syn::RangeLimits::Closed(_)
                            )))
                        }
                    })
                } else {
                    total.add(self.expr(&f.expr)?);
                    None
                };
                let n = self.locals.len();
                self.bind(&f.pat)?;
                total.add(self.block(&f.body)?.repeat(count, f.span()));
                self.locals.truncate(n);
            }
            Expr::Call(c) => {
                let id = match &*c.func {
                    Expr::Path(p) if p.qself.is_none() => p.path.get_ident(),
                    _ => None,
                }
                .ok_or_else(|| (c.span(), "indirect call".into()))?;
                let name = id.to_string();
                if self.locals.contains(&name) {
                    return Err((id.span(), "shadowed function".into()));
                }
                total.bounds[2] = Some(1);
                total.evidence[2] = Some(c.span());
                total.add(self.graph.resolve(&name, id.span())?);
                for a in &c.args {
                    total.add(self.expr(a)?)
                }
            }
            Expr::Macro(m)
                if m.mac.path.leading_colon.is_some()
                    && m.mac.path.segments.len() == 2
                    && m.mac.path.segments[0].ident == "std"
                    && m.mac.path.segments[1].ident == "vec" =>
            {
                let r = m
                    .mac
                    .parse_body_with(|s: syn::parse::ParseStream<'_>| {
                        let lit: syn::LitInt = s.parse()?;
                        s.parse::<syn::Token![;]>()?;
                        let n: syn::LitInt = s.parse()?;
                        Ok((lit, n))
                    })
                    .map_err(|_| (m.span(), "expected ::std::vec![0u8; N]".into()))?;
                if r.0.suffix() != "u8" {
                    return Err((m.span(), "expected u8 element".into()));
                }
                total.bounds[0] = r.1.base10_parse().ok();
                total.evidence[0] = Some(m.span());
            }
            _ => return Err((x.span(), "expression has unverified effects".into())),
        }
        Ok(total)
    }
}

#[derive(Default)]
struct Nested(Vec<Value>);
impl<'ast> Visit<'ast> for Nested {
    fn visit_attribute(&mut self, a: &'ast syn::Attribute) {
        if a.path().is_ident("budget") {
            self.0.push(diagnostic(
                (a.span(), "budget requires a top-level free function".into()),
                "R3001",
            ));
        }
    }
}

pub fn analyse(file: &mut syn::File) -> (Value, Vec<Value>) {
    let mut errors = vec![];
    let mut budgets = BTreeMap::new();
    for item in &mut file.items {
        if let Item::Fn(f) = item {
            f.attrs.retain(|a| {
                if !a.path().is_ident("budget") {
                    return true;
                }
                let mut constraints = BTreeMap::new();
                let parsed = a.parse_nested_meta(|meta| {
                    let k = KEYS
                        .iter()
                        .position(|k| meta.path.is_ident(k))
                        .ok_or_else(|| {
                            meta.error("unsupported resource (machine stack is not certified)")
                        })?;
                    let expr: Expr = meta.value()?.parse()?;
                    let bound = match (k, &expr) {
                        (
                            3 | 4,
                            Expr::Lit(syn::ExprLit {
                                lit: Lit::Bool(b), ..
                            }),
                        ) => u64::from(b.value),
                        _ => number(&expr)
                            .ok_or_else(|| meta.error("expected unsigned integer limit"))?,
                    };
                    if constraints.insert(k, bound).is_some() {
                        return Err(meta.error("duplicate limit"));
                    }
                    Ok(())
                });
                if let Err(e) = parsed {
                    errors.push(diagnostic((e.span(), e.to_string()), "R3001"));
                } else if constraints.is_empty()
                    || budgets
                        .insert(f.sig.ident.to_string(), constraints)
                        .is_some()
                {
                    errors.push(diagnostic(
                        (a.span(), "empty or duplicate budget".into()),
                        "R3001",
                    ));
                }
                false
            });
        }
    }
    let mut nested = Nested::default();
    nested.visit_file(file);
    errors.extend(nested.0);
    let mut graph = Graph {
        functions: file
            .items
            .iter()
            .filter_map(|i| {
                if let Item::Fn(f) = i {
                    Some((f.sig.ident.to_string(), f))
                } else {
                    None
                }
            })
            .collect(),
        visiting: HashSet::new(),
        cache: HashMap::new(),
    };
    let mut report = json!({});
    let env = environment(file);
    for name in graph.functions.keys().cloned().collect::<Vec<_>>() {
        let span = graph.functions[&name].sig.ident.span();
        let budget = budgets.get(&name);
        let mut entry = json!({"contract":budget.map(|b|b.iter().map(|(&i,&n)|(KEYS[i],n)).collect::<BTreeMap<_,_>>())});
        match env.clone().and_then(|_| graph.resolve(&name, span)) {
            Err((s, m)) => {
                entry["unknown"] = json!(m);
                if budget.is_some() {
                    errors.push(diagnostic(
                        (s, format!("{name}: cannot prove budget: {m}")),
                        "R3002",
                    ))
                }
            }
            Ok(cost) => {
                for (i, key) in KEYS.iter().enumerate() {
                    let value = cost.bounds[i];
                    entry[*key] = json!(value);
                    if let Some(&limit) = budget.and_then(|b| b.get(&i)) {
                        if !matches!(value,Some(v) if v<=limit) {
                            let desc = value.map_or("unknown".into(), |v| v.to_string());
                            errors.push(diagnostic(
                                (
                                    cost.evidence[i].unwrap_or(span),
                                    format!(
                                        "{name}: {key} upper bound {desc}, required <= {limit}"
                                    ),
                                ),
                                "R3003",
                            ))
                        }
                    }
                }
            }
        }
        report[name] = entry;
    }
    (report, errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn check(src: &str) -> (Value, Vec<Value>) {
        analyse(&mut syn::parse_file(src).unwrap())
    }
    #[test]
    fn composition() {
        let (r,e)=check("#[budget(heap=0,io=false,blocking=false,device=0,iterations=9,calls=3)] fn a(){for _ in 1..=3{b()}} fn b(){for _ in 0..2 {}}");
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(r["a"]["iterations"], 9);
        assert_eq!(r["a"]["calls"], 3);
    }
    #[test]
    fn allocation() {
        let (r, e) = check(
            "#[budget(heap=7)] fn a(){for _ in 0..2{b()}} fn b(){let _v=::std::vec![0u8;4];}",
        );
        assert_eq!(r["a"]["heap"], 8, "{r}");
        assert_eq!(e[0]["code"], "R3003");
    }
    #[test]
    fn fail_closed() {
        for src in [
            "fn a(){b()} fn b(){println!();}",
            "fn a(){a()}",
            "fn a<T>(){}",
            "fn a(){let x=String::new();}",
            "fn a(){unsafe{}}",
            "fn a(){let b=0;b()} fn b(){}",
            "fn a(){} type u8=String;",
            "fn a(){let x=||0;}",
            "fn a(x:Custom){}",
            "fn a(){let _=EXTERNAL;}",
            "fn a(){use std::io;}",
            "fn a(){ let _=vec![0;8]; }",
        ] {
            assert!(
                !check(&format!("#[budget(heap=0)] {src}")).1.is_empty(),
                "{src}"
            );
        }
    }
    #[test]
    fn malformed() {
        for attr in ["heap=0,heap=1", "stack=0", "heap=n", "", "heap=-1"] {
            assert!(!check(&format!("#[budget({attr})] fn a(){{}}")).1.is_empty());
        }
        assert!(!check("mod m{#[budget(heap=0)] fn a(){}}").1.is_empty());
    }
    #[test]
    fn dynamic_loop() {
        let (r, e) =
            check("#[budget(heap=0)] fn a(s:&[u8])->u64{let mut n=0;for i in s{n+=*i as u64;}n}");
        assert!(e.is_empty(), "{e:?}");
        assert!(r["a"]["iterations"].is_null());
        assert!(
            !check("#[budget(iterations=4)] fn a(n:usize){for _ in 0..n{}}")
                .1
                .is_empty()
        );
    }

    #[test]
    fn unknown_bounds_and_overflow() {
        for src in [
            "#[budget(heap=0)] fn a(n:usize){for _ in 0..n{let v=::std::vec![0u8;1];}}",
            "#[budget(iterations=1)] fn a(){for _ in 0..=18446744073709551615u64{}}",
            "#[budget(iterations=1)] fn a(){for _ in 0..18446744073709551615u64{for _ in 0..2{}}}",
            "#[budget(calls=1)] fn a(){b();b();} fn b(){}",
            "#[budget(heap=0)] fn a(){let _v=::std::vec![0u8;1+1];}",
            "#[budget(heap=0)] fn a(){let _v=::std::vec![0u8;1];}",
        ] {
            assert!(!check(src).1.is_empty(), "{src}");
        }
    }

    #[test]
    fn error_traces_callee() {
        let (_, e) = check(
            "#[budget(heap=0)] fn a(){b()}
fn b(){c()}
fn c(){let v=String::new();}",
        );
        assert_eq!(e[0]["line"], 3);
        assert!(e[0]["message"].as_str().unwrap().contains("a → b → c"));
    }

    #[test]
    fn sums_conservative_branches() {
        let (r,e)=check("#[budget(heap=10)] fn a(x:bool){if x {let _v=::std::vec![2u8;3];} else {let _v=::std::vec![0u8;7];}}");
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(r["a"]["heap"], 10);
    }

    #[test]
    fn overflowing_lower_bound_cannot_certify_an_empty_range() {
        for range in ["255i8..10i8", "255..10i8", "65535i16..5", "256u8..5"] {
            let src = format!(
                "#[budget(heap=0)] fn a(){{for _ in {range} {{let v=::std::vec![0u8;8];}}}}"
            );
            assert!(!check(&src).1.is_empty(), "{range}");
        }
        assert!(
            check("#[budget(iterations=0)] fn a(){for _ in 255u8..10{}}")
                .1
                .is_empty()
        );
    }

    #[test]
    fn reject_replaced_standard_library() {
        for root in [
            "extern crate self as std;",
            "#![no_std]",
            "#![cfg_attr(all(),no_std)]",
            "inject!();",
        ] {
            assert!(!trusted_root(&syn::parse_file(root).unwrap()), "{root}");
        }
        assert!(trusted_root(
            &syn::parse_file("use std::io; fn main(){println!();}").unwrap()
        ));
    }

    #[test]
    fn heap_diagnostic_points_to_contributing_allocation() {
        let (_, e) = check("#[budget(heap=0)] fn a(){b()}\nfn b(){let _v=::std::vec![0u8;3];}");
        assert_eq!(e[0]["line"], 2);
    }
}
