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
            if (*a == Some(0) && b != Some(0)) || (b.is_none() && other.evidence[i].is_some()) {
                self.evidence[i] = other.evidence[i];
            }
            *a = a.zip(b).and_then(|(x, y)| x.checked_add(y));
        }
    }

    fn repeat(mut self, count: Bound, span: Span) -> Self {
        self.bounds[1] = self.bounds[1].and_then(|n| n.checked_add(1));
        self.evidence[1] = Some(span);
        for (i, a) in self.bounds.iter_mut().enumerate() {
            *a = match (*a, count) {
                (Some(0), _) | (_, Some(0)) => {
                    self.evidence[i] = None;
                    Some(0)
                }
                (Some(x), Some(y)) => {
                    let next = x.checked_mul(y);
                    if next.is_none() && self.evidence[i].is_none() {
                        self.evidence[i] = Some(span);
                    }
                    next
                }
                _ => {
                    if self.evidence[i].is_none() {
                        self.evidence[i] = Some(span);
                    }
                    None
                }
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

fn ident_key(id: &syn::Ident) -> String {
    id.to_string().trim_start_matches("r#").to_owned()
}

fn unwrap_parens(mut expr: &Expr) -> &Expr {
    while let Expr::Paren(p) = expr {
        expr = &p.expr;
    }
    expr
}

fn usize_literal(expr: &Expr) -> Bound {
    let Expr::Lit(l) = unwrap_parens(expr) else {
        return None;
    };
    if !l.attrs.is_empty() {
        return None;
    }
    let Lit::Int(n) = &l.lit else {
        return None;
    };
    if !matches!(n.suffix(), "" | "usize") {
        return None;
    }
    n.base10_parse().ok()
}

fn budget_limit(expr: &Expr) -> Bound {
    let Expr::Lit(l) = expr else {
        return None;
    };
    if !l.attrs.is_empty() {
        return None;
    }
    let Lit::Int(n) = &l.lit else {
        return None;
    };
    let max = match n.suffix() {
        "" | "u64" | "u128" | "usize" => u64::MAX,
        "u8" => u8::MAX as u64,
        "u16" => u16::MAX as u64,
        "u32" => u32::MAX as u64,
        _ => return None,
    };
    let value: u64 = n.base10_parse().ok()?;
    (value <= max).then_some(value)
}

fn signed_int_literal(expr: &Expr) -> Option<(i128, &str)> {
    let expr = unwrap_parens(expr);
    let (negative, lit_expr) = match expr {
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) && u.attrs.is_empty() => {
            (true, unwrap_parens(&u.expr))
        }
        _ => (false, expr),
    };
    let Expr::Lit(l) = lit_expr else {
        return None;
    };
    if !l.attrs.is_empty() {
        return None;
    }
    let Lit::Int(n) = &l.lit else {
        return None;
    };
    let suffix = n.suffix();
    if !matches!(
        suffix,
        "" | "i8"
            | "u8"
            | "i16"
            | "u16"
            | "i32"
            | "u32"
            | "i64"
            | "u64"
            | "i128"
            | "u128"
            | "isize"
            | "usize"
    ) {
        return None;
    }
    let mag: u128 = n.base10_parse().ok()?;
    if negative {
        if matches!(suffix, "u8" | "u16" | "u32" | "u64" | "u128" | "usize") {
            return None;
        }
        let val = if mag == 0 {
            0
        } else if mag <= (i128::MAX as u128) + 1 {
            mag.wrapping_neg() as i128
        } else {
            return None;
        };
        Some((val, suffix))
    } else {
        Some((i128::try_from(mag).ok()?, suffix))
    }
}

// A parent crate can relax the overflowing_literals lint. A wrapped lower
// endpoint (255i8 becomes -1) or wrapped negative upper endpoint (-200i8
// becomes 56) could make a supposedly empty range nonempty or enlarge a range.
// Wrapping a nonnegative upper endpoint cannot increase it.
fn range_trip_count(lo: &Expr, hi: &Expr, limits: syn::RangeLimits) -> Bound {
    let (lo_val, lo_suf) = signed_int_literal(lo)?;
    let (hi_val, hi_suf) = signed_int_literal(hi)?;
    let suffix = match (lo_suf, hi_suf) {
        ("", s) | (s, "") => s,
        (a, b) if a == b => a,
        _ => return None,
    };
    let (min, max) = match suffix {
        "" | "i8" => (i8::MIN as i128, i8::MAX as i128),
        "u8" => (0, u8::MAX as i128),
        "isize" | "i16" => (i16::MIN as i128, i16::MAX as i128),
        "usize" | "u16" => (0, u16::MAX as i128),
        "i32" => (i32::MIN as i128, i32::MAX as i128),
        "u32" => (0, u32::MAX as i128),
        "i64" => (i64::MIN as i128, i64::MAX as i128),
        "u64" => (0, u64::MAX as i128),
        "i128" => (i128::MIN, i128::MAX),
        "u128" => (0, i128::MAX),
        _ => return None,
    };
    if !(min..=max).contains(&lo_val) {
        return None;
    }
    if hi_val < 0 && !(min..=max).contains(&hi_val) {
        return None;
    }
    if lo_val > hi_val {
        Some(0)
    } else {
        let diff = hi_val.checked_sub(lo_val)?;
        let count = diff.checked_add(i128::from(matches!(limits, syn::RangeLimits::Closed(_))))?;
        u64::try_from(count).ok()
    }
}

fn fixed_primitive_elem_size(s: syn::parse::ParseStream<'_>) -> syn::Result<u64> {
    let negative = s.parse::<syn::Token![-]>().is_ok();
    let lit: Lit = s.parse()?;
    match lit {
        Lit::Int(n) => {
            let (size, min, max) = match n.suffix() {
                // syn classifies floats without a decimal point or exponent as integers.
                "f32" => return Ok(4),
                "f64" => return Ok(8),
                "u8" => (1u64, 0i128, u8::MAX as i128),
                "i8" => (1, i8::MIN as i128, i8::MAX as i128),
                "u16" => (2, 0, u16::MAX as i128),
                "i16" => (2, i16::MIN as i128, i16::MAX as i128),
                "u32" => (4, 0, u32::MAX as i128),
                "i32" => (4, i32::MIN as i128, i32::MAX as i128),
                "u64" => (8, 0, u64::MAX as i128),
                "i64" => (8, i64::MIN as i128, i64::MAX as i128),
                "u128" => {
                    if negative {
                        return Err(syn::Error::new(n.span(), "negative unsigned literal"));
                    }
                    n.base10_parse::<u128>()?;
                    return Ok(16);
                }
                "i128" => (16, i128::MIN, i128::MAX),
                _ => {
                    return Err(syn::Error::new(
                        n.span(),
                        "expected fixed-width primitive element literal",
                    ));
                }
            };
            let mag: u128 = n.base10_parse()?;
            if negative {
                if min == 0 {
                    return Err(syn::Error::new(n.span(), "negative unsigned literal"));
                }
                let val = if mag == 0 {
                    0
                } else if mag <= (i128::MAX as u128) + 1 {
                    mag.wrapping_neg() as i128
                } else {
                    return Err(syn::Error::new(n.span(), "element literal out of range"));
                };
                if !(min..=max).contains(&val) {
                    return Err(syn::Error::new(n.span(), "element literal out of range"));
                }
            } else {
                let val = i128::try_from(mag)
                    .map_err(|_| syn::Error::new(n.span(), "element literal out of range"))?;
                if !(min..=max).contains(&val) {
                    return Err(syn::Error::new(n.span(), "element literal out of range"));
                }
            }
            Ok(size)
        }
        Lit::Float(f) => match f.suffix() {
            "f32" => Ok(4),
            "f64" => Ok(8),
            _ => Err(syn::Error::new(
                f.span(),
                "expected suffixed f32 or f64 literal",
            )),
        },
        Lit::Bool(_) | Lit::Byte(_) if !negative => Ok(1),
        Lit::Char(_) if !negative => Ok(4),
        other => Err(syn::Error::new(
            other.span(),
            "expected fixed-width primitive element literal",
        )),
    }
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
        Type::Array(a) => safe_type(&a.elem) && usize_literal(&a.len).is_some(),
        Type::Slice(s) => safe_type(&s.elem),
        Type::Paren(p) => safe_type(&p.elem),
        _ => false,
    }
}

fn safe_generics(g: &syn::Generics) -> bool {
    g.params
        .iter()
        .all(|p| matches!(p, syn::GenericParam::Lifetime(_)))
        && g.where_clause.as_ref().is_none_or(|w| {
            w.predicates
                .iter()
                .all(|p| matches!(p, syn::WherePredicate::Lifetime(_)))
        })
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
    let mut values = HashSet::new();
    let mut register_value = |id: &syn::Ident| -> Result<()> {
        if !values.insert(ident_key(id)) {
            return Err((
                id.span(),
                "cannot prove name resolution with imports, impls, traits, item macros or duplicate definitions".into(),
            ));
        }
        Ok(())
    };
    for item in &file.items {
        let type_id = match item {
            Item::Fn(f) => {
                register_value(&f.sig.ident)?;
                continue;
            }
            Item::Const(c) => {
                if ident_key(&c.ident) != "_" {
                    register_value(&c.ident)?;
                }
                continue;
            }
            Item::Static(s) => {
                register_value(&s.ident)?;
                continue;
            }
            Item::Struct(s) => {
                if matches!(s.fields, syn::Fields::Unit | syn::Fields::Unnamed(_)) {
                    register_value(&s.ident)?;
                }
                &s.ident
            }
            Item::Enum(s) => &s.ident,
            Item::Mod(m) => &m.ident,
            Item::Type(t) => &t.ident,
            Item::ForeignMod(fm) => {
                for foreign in &fm.items {
                    match foreign {
                        syn::ForeignItem::Fn(f) => register_value(&f.sig.ident)?,
                        syn::ForeignItem::Static(s) => register_value(&s.ident)?,
                        syn::ForeignItem::Type(t) => {
                            if primitive(&t.ident.to_string()) {
                                return Err((t.ident.span(), "primitive type shadowed".into()));
                            }
                        }
                        _ => {
                            return Err((
                                foreign.span(),
                                "cannot prove name resolution with imports, impls, traits, item macros or duplicate definitions".into(),
                            ));
                        }
                    }
                }
                continue;
            }
            _ => {
                return Err((
                    item.span(),
                    "cannot prove name resolution with imports, impls, traits, item macros or duplicate definitions".into(),
                ));
            }
        };
        if primitive(&type_id.to_string()) {
            return Err((type_id.span(), "primitive type shadowed".into()));
        }
    }
    Ok(())
}

struct ResolveError {
    failure: Failure,
    // Depth-limit rejections depend on caller stack depth and must not poison
    // the cache for shallower callers of the same function.
    cacheable: bool,
}

impl ResolveError {
    fn permanent(failure: Failure) -> Self {
        Self {
            failure,
            cacheable: true,
        }
    }

    fn transient(failure: Failure) -> Self {
        Self {
            failure,
            cacheable: false,
        }
    }
}

type ResolveResult<T> = std::result::Result<T, ResolveError>;

struct Graph<'a> {
    functions: BTreeMap<String, (String, &'a ItemFn)>,
    visiting: HashSet<String>,
    cache: HashMap<String, Result<Cost>>,
}

impl Graph<'_> {
    fn resolve(&mut self, key: &str, display_call: &str, span: Span) -> ResolveResult<Cost> {
        if let Some(old) = self.cache.get(key) {
            return old.clone().map_err(ResolveError::permanent);
        }
        let Some((display, f)) = self.functions.get(key).map(|(d, f)| (d.clone(), *f)) else {
            return Err(ResolveError::permanent((
                span,
                format!("unresolved call to {display_call}"),
            )));
        };
        if self.visiting.contains(key) {
            return Err(ResolveError::permanent((
                span,
                format!("recursive or excessively deep call to {display}"),
            )));
        }
        if self.visiting.len() >= 32 {
            return Err(ResolveError::transient((
                span,
                format!("recursive or excessively deep call to {display}"),
            )));
        }
        self.visiting.insert(key.into());
        let result = self.function(f).map_err(|mut err| {
            err.failure.1 = format!("{display} → {}", err.failure.1);
            err
        });
        self.visiting.remove(key);
        match &result {
            Ok(cost) => {
                self.cache.insert(key.into(), Ok(*cost));
            }
            Err(err) if err.cacheable => {
                self.cache.insert(key.into(), Err(err.failure.clone()));
            }
            Err(_) => {}
        }
        result
    }

    fn function(&mut self, f: &ItemFn) -> ResolveResult<Cost> {
        let mut attrs = Attributes(None);
        attrs.visit_item_fn(f);
        if let Some(e) = attrs.0 {
            return Err(ResolveError::permanent(e));
        }
        let sig = &f.sig;
        if sig.asyncness.is_some()
            || sig.unsafety.is_some()
            || sig.abi.is_some()
            || sig.variadic.is_some()
            || !safe_generics(&sig.generics)
            || matches!(&sig.output, syn::ReturnType::Type(_, t) if !safe_type(t))
        {
            return Err(ResolveError::permanent((
                sig.span(),
                "unsupported signature or return type".into(),
            )));
        }
        let mut scope = Scope {
            graph: self,
            locals: Vec::new(),
        };
        for arg in &sig.inputs {
            if let syn::FnArg::Typed(a) = arg {
                if safe_type(&a.ty) {
                    scope.bind(&a.pat).map_err(ResolveError::permanent)?;
                    continue;
                }
            }
            return Err(ResolveError::permanent((
                arg.span(),
                "parameter may have custom operators or destruction".into(),
            )));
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
            Pat::Ident(i) if i.subpat.is_none() => self.locals.push(ident_key(&i.ident)),
            Pat::Wild(_) => (),
            Pat::Type(t) if safe_type(&t.ty) => self.bind(&t.pat)?,
            Pat::Tuple(t) => {
                for elem in &t.elems {
                    self.bind(elem)?;
                }
            }
            Pat::Reference(r) => self.bind(&r.pat)?,
            Pat::Paren(p) => self.bind(&p.pat)?,
            _ => return Err((p.span(), "unsupported binding or type".into())),
        }
        Ok(())
    }

    fn block(&mut self, b: &syn::Block) -> ResolveResult<Cost> {
        let n = self.locals.len();
        let mut total = ZERO;
        for stmt in &b.stmts {
            match stmt {
                Stmt::Local(l) => {
                    if let Some(init) = &l.init {
                        if init.diverge.is_some() {
                            return Err(ResolveError::permanent((
                                l.span(),
                                "let-else is unsupported".into(),
                            )));
                        }
                        total.add(self.expr(&init.expr)?);
                    } else {
                        return Err(ResolveError::permanent((
                            l.span(),
                            "uninitialised local".into(),
                        )));
                    }
                    self.bind(&l.pat).map_err(ResolveError::permanent)?;
                }
                Stmt::Expr(x, _) => total.add(self.expr(x)?),
                _ => {
                    return Err(ResolveError::permanent((
                        stmt.span(),
                        "macro or local item has unknown effects".into(),
                    )))
                }
            }
        }
        self.locals.truncate(n);
        Ok(total)
    }

    fn expr(&mut self, x: &Expr) -> ResolveResult<Cost> {
        let mut total = ZERO;
        match x {
            Expr::Lit(l) if !matches!(l.lit, Lit::Verbatim(_)) => (),
            Expr::Continue(_) => (),
            Expr::Path(p)
                if p.qself.is_none()
                    && p.path
                        .get_ident()
                        .is_some_and(|i| self.locals.contains(&ident_key(i))) => {}
            Expr::Unary(u) => return self.expr(&u.expr),
            Expr::Reference(r) => return self.expr(&r.expr),
            Expr::Paren(p) => return self.expr(&p.expr),
            Expr::Field(f) if matches!(f.member, syn::Member::Unnamed(_)) => {
                return self.expr(&f.base)
            }
            Expr::Cast(c) if safe_type(&c.ty) => return self.expr(&c.expr),
            Expr::MethodCall(m)
                if (m.method == "len" || m.method == "is_empty")
                    && m.args.is_empty()
                    && m.turbofish.is_none() =>
            {
                return self.expr(&m.receiver)
            }
            Expr::Block(b) => return self.block(&b.block),
            Expr::Index(i) => {
                total.add(self.expr(&i.expr)?);
                if let Expr::Range(r) = unwrap_parens(&i.index) {
                    if let Some(lo) = &r.start {
                        total.add(self.expr(lo)?);
                    }
                    if let Some(hi) = &r.end {
                        total.add(self.expr(hi)?);
                    }
                } else {
                    total.add(self.expr(&i.index)?);
                }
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
            Expr::Repeat(r) if usize_literal(&r.len).is_some() => return self.expr(&r.expr),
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
                let iter_expr = unwrap_parens(&f.expr);
                let count = match iter_expr {
                    Expr::Range(r) => {
                        let (Some(lo), Some(hi)) = (&r.start, &r.end) else {
                            return Err(ResolveError::permanent((r.span(), "open range".into())));
                        };
                        total.add(self.expr(lo)?);
                        total.add(self.expr(hi)?);
                        range_trip_count(lo, hi, r.limits)
                    }
                    _ => {
                        let target = match iter_expr {
                            Expr::Reference(r) => unwrap_parens(&r.expr),
                            other => other,
                        };
                        match target {
                            Expr::Array(a) => {
                                for e in &a.elems {
                                    total.add(self.expr(e)?);
                                }
                                u64::try_from(a.elems.len()).ok()
                            }
                            Expr::Repeat(r) => {
                                let len = usize_literal(&r.len).ok_or_else(|| {
                                    ResolveError::permanent((
                                        r.span(),
                                        "expression has unverified effects".into(),
                                    ))
                                })?;
                                total.add(self.expr(&r.expr)?);
                                Some(len)
                            }
                            _ => {
                                total.add(self.expr(&f.expr)?);
                                None
                            }
                        }
                    }
                };
                let n = self.locals.len();
                self.bind(&f.pat).map_err(ResolveError::permanent)?;
                total.add(self.block(&f.body)?.repeat(count, f.span()));
                self.locals.truncate(n);
            }
            Expr::Call(c) => {
                let id = match &*c.func {
                    Expr::Path(p) if p.qself.is_none() => p.path.get_ident(),
                    _ => None,
                }
                .ok_or_else(|| ResolveError::permanent((c.span(), "indirect call".into())))?;
                let key = ident_key(id);
                if self.locals.contains(&key) {
                    return Err(ResolveError::permanent((
                        id.span(),
                        "shadowed function".into(),
                    )));
                }
                total.bounds[2] = Some(1);
                total.evidence[2] = Some(c.span());
                total.add(self.graph.resolve(&key, &id.to_string(), id.span())?);
                for a in &c.args {
                    total.add(self.expr(a)?)
                }
            }
            Expr::Macro(m)
                if m.mac.path.leading_colon.is_some()
                    && m.mac.path.segments.len() == 2
                    && m.mac.path.segments[0].ident == "std"
                    && m.mac.path.segments[1].ident == "vec"
                    && m.mac.path.segments.iter().all(|s| s.arguments.is_empty()) =>
            {
                let (elem_size, count) = m
                    .mac
                    .parse_body_with(|s: syn::parse::ParseStream<'_>| {
                        let elem_size = fixed_primitive_elem_size(s)?;
                        s.parse::<syn::Token![;]>()?;
                        let n: syn::LitInt = s.parse()?;
                        if !matches!(n.suffix(), "" | "usize") {
                            return Err(syn::Error::new(n.span(), "expected usize length"));
                        }
                        Ok((elem_size, n))
                    })
                    .map_err(|_| {
                        ResolveError::permanent((
                            m.span(),
                            "expected ::std::vec![<fixed-width primitive literal>; N]".into(),
                        ))
                    })?;
                let bytes = count
                    .base10_parse::<u64>()
                    .ok()
                    .and_then(|n| n.checked_mul(elem_size));
                total.bounds[0] = bytes;
                if bytes != Some(0) {
                    total.evidence[0] = Some(m.span());
                }
            }
            _ => {
                return Err(ResolveError::permanent((
                    x.span(),
                    "expression has unverified effects".into(),
                )))
            }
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
            let key = ident_key(&f.sig.ident);
            f.attrs.retain(|a| {
                if !a.path().is_ident("budget") {
                    return true;
                }
                if !matches!(a.style, syn::AttrStyle::Outer) {
                    errors.push(diagnostic(
                        (
                            a.span(),
                            "budget requires an outer attribute on a top-level free function"
                                .into(),
                        ),
                        "R3001",
                    ));
                    return false;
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
                    let bound =
                        match (k, &expr) {
                            (
                                3 | 4,
                                Expr::Lit(syn::ExprLit {
                                    attrs,
                                    lit: Lit::Bool(b),
                                }),
                            ) if attrs.is_empty() && !b.value => 0,
                            (
                                3 | 4,
                                Expr::Lit(syn::ExprLit {
                                    lit: Lit::Bool(_), ..
                                }),
                            ) => return Err(meta.error(
                                "use false or an unsigned integer limit (omit key for no limit)",
                            )),
                            _ => budget_limit(&expr)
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
                    || budgets.insert(key.clone(), constraints).is_some()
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
                    Some((ident_key(&f.sig.ident), (f.sig.ident.to_string(), f)))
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
    for key in graph.functions.keys().cloned().collect::<Vec<_>>() {
        let (name, span) = {
            let (display, f) = &graph.functions[&key];
            (display.clone(), f.sig.ident.span())
        };
        let budget = budgets.get(&key);
        let mut entry = json!({"contract":budget.map(|b|b.iter().map(|(&i,&n)|(KEYS[i],n)).collect::<BTreeMap<_,_>>())});
        match env
            .clone()
            .and_then(|_| graph.resolve(&key, &name, span).map_err(|e| e.failure))
        {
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
                        if !matches!(value, Some(v) if v <= limit) {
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

    #[test]
    fn raw_identifiers_normalize_in_scope_and_environment() {
        for src in [
            "#[budget(heap=0)] fn a(){b()} fn b(){} fn r#b(){let _=String::new();}",
            "#[budget(heap=0)] fn a(){let r#b=0; b()} fn b(){}",
            "#[budget(heap=0)] fn a(){let b=0; r#b()} fn r#b(){}",
            "#[budget(heap=0)] fn a(){} #[budget(heap=0)] fn r#a(){}",
        ] {
            assert!(!check(src).1.is_empty(), "{src}");
        }
        let (r, e) =
            check("#[budget(heap=0,calls=1)] fn a(){let r#x=1u8; let _=x + r#x; r#b()} fn b(){}");
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(r["a"]["calls"], 1);
    }

    #[test]
    fn value_namespace_collisions_and_foreign_items_are_rejected() {
        for src in [
            "const b: u8 = 1; #[budget(heap=0)] fn a(){b()} fn b(){}",
            "static b: u8 = 1; #[budget(heap=0)] fn a(){b()} fn b(){}",
            "struct b; #[budget(heap=0)] fn a(){b()} fn b(){}",
            "struct b(u8); #[budget(heap=0)] fn a(){b()} fn b(){}",
            "extern \"C\" { fn b(); } #[budget(heap=0)] fn a(){b()} fn b(){}",
            "extern \"C\" { bad_macro!(); } #[budget(heap=0)] fn a(){}",
            "extern \"C\" { type u8; } #[budget(heap=0)] fn a(){}",
            "#[budget(heap=0)] fn a(x: ...) {}",
        ] {
            assert!(!check(src).1.is_empty(), "{src}");
        }
        let (_, e) = check("const _: () = (); const _: () = (); #[budget(heap=0)] fn a(){}");
        assert!(e.is_empty(), "{e:?}");
    }

    #[test]
    fn malformed_budget_literals_and_inner_attributes() {
        for src in [
            "fn a(){ #![budget(heap=0)] }",
            "#[budget(heap=10i8)] fn a(){}",
            "#[budget(heap=10f64)] fn a(){}",
            "#[budget(heap=10bogus)] fn a(){}",
            "#[budget(heap=256u8)] fn a(){}",
            "#[budget(heap=#[cfg(false)] 0)] fn a(){}",
            "#[budget(io=true)] fn a(){}",
            "#[budget(blocking=true)] fn a(){}",
            "#[budget(io=#[cfg(false)] false)] fn a(){}",
            "#[budget(heap=false)] fn a(){}",
        ] {
            let (_, e) = check(src);
            assert!(!e.is_empty(), "{src}");
            assert_eq!(e[0]["code"], "R3001", "{src}: {e:?}");
        }
        let (_, e) = check("#[budget(heap=255u8,io=0,blocking=false)] fn a(){}");
        assert!(e.is_empty(), "{e:?}");
    }

    #[test]
    fn range_endpoints_reject_wrapped_negative_upper_and_bad_suffixes() {
        for range in [
            "-10i8..-200i8",
            "0i8..-129i8",
            "-10..-200",
            "-10isize..-40000isize",
            "0u8..10u16",
            "0..10bogus",
            "-1u8..5u8",
        ] {
            let src = format!(
                "#[budget(heap=0)] fn a(){{for _ in {range} {{let _v=::std::vec![0u8;8];}}}}"
            );
            assert!(!check(&src).1.is_empty(), "{range}");
        }

        let (r, e) = check(
            "#[budget(iterations=338)] fn a(){
                for _ in -5i8..5i8 {}
                for _ in -128i8..=127i8 {}
                for _ in 128..200u16 {}
                for _ in (0..0) { let _v = ::std::vec![0u8; 8]; }
            }",
        );
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(r["a"]["iterations"], 338);
        assert_eq!(r["a"]["heap"], 0);
    }

    #[test]
    fn depth_limit_does_not_poison_shallow_callers() {
        let mut src = String::new();
        for i in 0..130 {
            src.push_str(&format!("fn f{i:03}() {{ f{:03}(); }}\n", i + 1));
        }
        src.push_str("fn f130() {}\n");
        src.push_str("#[budget(calls=4,heap=0)] fn z_entry() { f127(); }\n");
        let (r, e) = check(&src);
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(r["z_entry"]["calls"], 4);
        assert!(r["f000"]["unknown"].is_string());
    }

    #[test]
    fn fixed_width_vec_allocations_and_zero_evidence() {
        let (r, e) = check(
            "#[budget(heap=80)] fn a() {
                let _a = ::std::vec![0u8; 0];
                let _b = ::std::vec![-128i8; 4];
                let _c = ::std::vec![0u16; 2];
                let _d = ::std::vec![0u32; 2];
                let _e = ::std::vec![-1.0f64; 2];
                let _f = ::std::vec![0f32; 2];
                let _g = ::std::vec![false; 4];
                let _h = ::std::vec![b'x'; 4];
                let _i = ::std::vec!['a'; 2];
                let _j = ::std::vec![0u128; 1usize];
                let _k = ::std::vec![0i64; 1];
            }",
        );
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(r["a"]["heap"], 80);

        // Zero-length vec followed by real allocation reports the real allocation line.
        let (_, e) = check(
            "#[budget(heap=0)] fn a() {\nlet _z = ::std::vec![0u8; 0];\nlet _x = ::std::vec![0u32; 1];\n}",
        );
        assert_eq!(e[0]["code"], "R3003");
        assert_eq!(e[0]["line"], 3);

        for bad in [
            "#[budget(heap=100)] fn a(){let _v=::std::vec![0;4];}",
            "#[budget(heap=100)] fn a(){let _v=::std::vec![0usize;4];}",
            "#[budget(heap=100)] fn a(){let _v=::std::vec![0isize;4];}",
            "#[budget(heap=100)] fn a(){let _v=::std::vec![256u8;4];}",
            "#[budget(heap=100)] fn a(){let _v=::std::vec![-1u8;4];}",
            "#[budget(heap=100)] fn a(){let _v=::std::vec![0u8;4i32];}",
            "#[budget(heap=100)] fn a(){let _v=::std::vec![0u64;4000000000000000000];}",
            "#[budget(heap=100)] fn a(){let _v=::std::vec![-false;4];}",
        ] {
            assert!(!check(bad).1.is_empty(), "{bad}");
        }
    }

    #[test]
    fn literal_array_repeat_loops_and_idiomatic_extensions() {
        let (r, e) = check(
            "#[budget(heap=0,iterations=7,calls=1)]
            fn sum<'a>(data: &'a [u8], pair: (u8, u16)) -> (&'a [u8], u64) {
                if data.is_empty() {
                    return (&data[..], 0);
                }
                let (first, second) = pair;
                let mut acc = (first as u64) + (pair.1 as u64) + (second as u64);
                for &x in &[1u8, 2, 3] {
                    acc += x as u64;
                }
                for x in [helper(); 4] {
                    acc += x as u64;
                }
                for _ in [0u8; 0] {
                    let _v = ::std::vec![0u8; 8];
                }
                (&data[1..data.len()], acc)
            }
            fn helper() -> u8 { 1 }",
        );
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(r["sum"]["heap"], 0);
        assert_eq!(r["sum"]["iterations"], 7);
        assert_eq!(r["sum"]["calls"], 1);

        // Standalone ranges, named fields, and type/const generics remain rejected.
        for bad in [
            "#[budget(heap=0)] fn a(){let _r = 0..2;}",
            "#[budget(heap=0)] fn a(x: &[u8]){let _ = x.foo;}",
            "#[budget(heap=0)] fn a<const N: usize>(){}",
            "#[budget(heap=0)] fn a<'a, T>(x: &'a [u8]){}",
            "#[budget(heap=0)] fn a(x: [u8; 4i32]){}",
            "#[budget(heap=0)] fn a(){let _ = [0u8; 4i32];}",
            "#[budget(heap=0)] fn a(){for _ in [0u8; 4i32] {}}",
        ] {
            assert!(!check(bad).1.is_empty(), "{bad}");
        }
    }
}

#[cfg(test)]
mod bounds_02 {
    use super::*;
    fn report(limit: &str, body: &str) -> (Value, Vec<Value>) {
        analyse(&mut syn::parse_file(&format!("#[budget({limit})] fn f(){{{body}}}")).unwrap())
    }

    #[test]
    fn primitive_payloads() {
        for (literal, size) in [
            ("0u8", 1),
            ("-128i8", 1),
            ("1u16", 2),
            ("false", 1),
            ("b'x'", 1),
            ("'x'", 4),
            ("1.0f32", 4),
            ("-0.5f64", 8),
            ("0u128", 16),
        ] {
            let body = format!("let _v=::std::vec![{literal};3];");
            let (r, e) = report(&format!("heap={}", size * 3), &body);
            assert!(e.is_empty(), "{literal}: {e:?}");
            assert_eq!(r["f"]["heap"], size * 3);
            assert_eq!(
                report(&format!("heap={}", size * 3 - 1), &body).1[0]["code"],
                "R3003"
            );
        }
        for body in [
            "let _v=::std::vec![0;1];",
            "let _v=::std::vec![1usize;1];",
            "let _v=::std::vec![1u128;18446744073709551615];",
        ] {
            assert!(!report("heap=0", body).1.is_empty());
        }
    }

    #[test]
    fn array_bounds_and_signed_ranges() {
        for (values, count) in [
            ("[1,2,3]", 3),
            ("[1;4]", 4),
            ("-5..=-1", 5),
            ("-128i8..=127", 256),
            ("3..=-5", 0),
        ] {
            let body = format!("for _ in {values}{{}}");
            let (r, e) = report(&format!("iterations={count}"), &body);
            assert!(e.is_empty(), "{values}: {e:?}");
            assert_eq!(r["f"]["iterations"], count);
        }
        for range in [
            "0i8..-200",
            "-129i8..0",
            "-128i128..=170141183460469231731687303715884105727i128",
        ] {
            assert!(!report("iterations=0", &format!("for _ in {range}{{}}"))
                .1
                .is_empty());
        }
    }
}
