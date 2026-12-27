//! Closed-world effect analysis. No unknown operation is assigned a zero cost.
use proc_macro2::Span;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use syn::{spanned::Spanned, visit::Visit, Expr, Item, ItemFn, Lit, Pat, Stmt, Type};

type Bound = Option<u64>;
type Failure = (Span, String);
type Result<T> = std::result::Result<T, Failure>;
const KEYS: [&str; 6] = ["heap", "iterations", "calls", "io", "blocking", "device"];
const MAX_AST_DEPTH: usize = 64;
const MAX_CALL_DEPTH: usize = 32;

#[derive(Clone)]
struct PathStep {
    function: String,
    span: Span,
    contribution: Bound,
}

impl PathStep {
    fn to_json(&self) -> Value {
        let start = self.span.start();
        let end = self.span.end();
        json!({
            "function": self.function,
            "line": start.line,
            "column": start.column + 1,
            "end_line": end.line,
            "end_column": end.column + 1,
            "contribution": self.contribution,
        })
    }
}

#[derive(Clone)]
struct Cost {
    bounds: [Bound; 6],
    // Keep a call path ending at a contributing operation for each nonzero or unknown bound.
    paths: [Vec<PathStep>; 6],
}

impl Cost {
    fn zero() -> Self {
        Self {
            bounds: [Some(0); 6],
            paths: std::array::from_fn(|_| Vec::new()),
        }
    }

    fn add(&mut self, other: Self) {
        for (i, (a, b)) in self.bounds.iter_mut().zip(other.bounds).enumerate() {
            let next = a.zip(b).and_then(|(x, y)| x.checked_add(y));
            let replace_path = if b == Some(0) {
                false
            } else if *a == Some(0) || (a.is_some() && b.is_none()) {
                true
            } else if let (Some(x), Some(y)) = (*a, b) {
                next.is_none() || y > x || (y == x && other.paths[i].len() > self.paths[i].len())
            } else {
                false
            };
            if replace_path && !other.paths[i].is_empty() {
                self.paths[i] = other.paths[i].clone();
                if next.is_none() {
                    if let Some(first) = self.paths[i].first_mut() {
                        first.contribution = None;
                    }
                }
            } else if next.is_none() {
                if let Some(first) = self.paths[i].first_mut() {
                    first.contribution = None;
                }
            }
            *a = next;
        }
    }

    fn prepend_call(&mut self, caller: &str, call_span: Span) {
        for (i, bound) in self.bounds.iter().enumerate() {
            if *bound != Some(0) {
                self.paths[i].insert(
                    0,
                    PathStep {
                        function: caller.to_owned(),
                        span: call_span,
                        contribution: *bound,
                    },
                );
            }
        }
    }

    fn repeat(mut self, count: Bound, loop_fn: &str, span: Span) -> Self {
        if count == Some(0) {
            return Self::zero();
        }
        self.bounds[1] = self.bounds[1].and_then(|n| n.checked_add(1));
        for (i, a) in self.bounds.iter_mut().enumerate() {
            match (*a, count) {
                (Some(0), _) => {
                    self.paths[i].clear();
                    *a = Some(0);
                }
                (x, y) => {
                    let next = x.zip(y).and_then(|(lhs, rhs)| lhs.checked_mul(rhs));
                    if self.paths[i].is_empty() {
                        self.paths[i].push(PathStep {
                            function: loop_fn.to_owned(),
                            span,
                            contribution: next,
                        });
                    } else if i == 1 || self.paths[i][0].function == loop_fn {
                        if self.paths[i][0].function == loop_fn {
                            self.paths[i][0].contribution = next;
                        } else {
                            self.paths[i].insert(
                                0,
                                PathStep {
                                    function: loop_fn.to_owned(),
                                    span,
                                    contribution: next,
                                },
                            );
                        }
                    } else if next.is_none() {
                        self.paths[i].insert(
                            0,
                            PathStep {
                                function: loop_fn.to_owned(),
                                span,
                                contribution: None,
                            },
                        );
                    }
                    *a = next;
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

fn diagnostic_with_path(failure: Failure, code: &str, path: &[PathStep]) -> Value {
    let mut diag = diagnostic(failure, code);
    diag["call_path"] = Value::Array(path.iter().map(PathStep::to_json).collect());
    diag
}

fn diagnostic_budget(
    span: Span,
    message: String,
    resource: &str,
    limit: u64,
    bound: Bound,
    path: &[PathStep],
) -> Value {
    let mut diag = diagnostic_with_path((span, message), "R3003", path);
    diag["resource"] = json!(resource);
    diag["limit"] = json!(limit);
    diag["bound"] = json!(bound);
    diag
}

fn ident_key(id: &syn::Ident) -> String {
    id.to_string().trim_start_matches("r#").to_owned()
}

fn qualify(module: &[String], name: &str) -> String {
    if module.is_empty() {
        name.to_owned()
    } else {
        format!("{}::{name}", module.join("::"))
    }
}

fn unwrap_parens_bounded(mut expr: &Expr) -> Result<&Expr> {
    let mut depth = 0usize;
    while let Expr::Paren(p) = expr {
        if !p.attrs.is_empty() {
            return Err((p.span(), "attributes may change the verified syntax".into()));
        }
        depth += 1;
        if depth > MAX_AST_DEPTH {
            return Err((p.span(), "expression nesting exceeds analysis limit".into()));
        }
        expr = &p.expr;
    }
    Ok(expr)
}

fn unwrap_type_parens_bounded(mut ty: &Type) -> Result<&Type> {
    let mut depth = 0usize;
    while let Type::Paren(p) = ty {
        depth += 1;
        if depth > MAX_AST_DEPTH {
            return Err((p.span(), "type nesting exceeds analysis limit".into()));
        }
        ty = &p.elem;
    }
    Ok(ty)
}

fn check_depth(depth: usize, span: Span) -> Result<()> {
    if depth > MAX_AST_DEPTH {
        Err((span, "AST nesting exceeds analysis limit".into()))
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum ConstVal {
    Unsigned { value: u128, suffix: &'static str },
    Signed { value: i128, suffix: &'static str },
    Other,
}

impl ConstVal {
    fn as_usize(self) -> Bound {
        match self {
            Self::Unsigned {
                value,
                suffix: "usize",
            } => u16::try_from(value).ok().map(u64::from),
            _ => None,
        }
    }

    fn as_range_endpoint(self) -> Option<(i128, &'static str)> {
        match self {
            Self::Unsigned { value, suffix } => Some((i128::try_from(value).ok()?, suffix)),
            Self::Signed { value, suffix } => Some((value, suffix)),
            Self::Other => None,
        }
    }
}

fn int_suffix_static(s: &str) -> Option<&'static str> {
    Some(match s {
        "" => "",
        "i8" => "i8",
        "u8" => "u8",
        "i16" => "i16",
        "u16" => "u16",
        "i32" => "i32",
        "u32" => "u32",
        "i64" => "i64",
        "u64" => "u64",
        "i128" => "i128",
        "u128" => "u128",
        "isize" => "isize",
        "usize" => "usize",
        _ => return None,
    })
}

fn eval_const_item(c: &syn::ItemConst) -> Option<ConstVal> {
    if !c.generics.params.is_empty() || c.generics.where_clause.is_some() {
        return None;
    }
    let Type::Path(tp) = unwrap_type_parens_bounded(&c.ty).ok()? else {
        return None;
    };
    if tp.qself.is_some() {
        return None;
    }
    let ty_ident = tp.path.get_ident()?;
    let ty_name = ident_key(ty_ident);
    let expr = unwrap_parens_bounded(&c.expr).ok()?;
    let (negative, lit_expr) = match expr {
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) && u.attrs.is_empty() => {
            (true, unwrap_parens_bounded(&u.expr).ok()?)
        }
        _ => (false, expr),
    };
    let Expr::Lit(l) = lit_expr else {
        return None;
    };
    if !l.attrs.is_empty() {
        return None;
    }
    match ty_name.as_str() {
        "u8" | "u16" | "u32" | "u64" | "u128" | "usize" => {
            if negative {
                return None;
            }
            let suffix = int_suffix_static(&ty_name)?;
            match &l.lit {
                Lit::Byte(b) if ty_name == "u8" => Some(ConstVal::Unsigned {
                    value: u128::from(b.value()),
                    suffix,
                }),
                Lit::Int(n) => {
                    if !(n.suffix().is_empty() || n.suffix() == ty_name) {
                        return None;
                    }
                    let value: u128 = n.base10_parse().ok()?;
                    let max = match ty_name.as_str() {
                        "u8" => u8::MAX as u128,
                        "u16" | "usize" => u16::MAX as u128,
                        "u32" => u32::MAX as u128,
                        "u64" => u64::MAX as u128,
                        "u128" => u128::MAX,
                        _ => return None,
                    };
                    (value <= max).then_some(ConstVal::Unsigned { value, suffix })
                }
                _ => None,
            }
        }
        "i8" | "i16" | "i32" | "i64" | "i128" | "isize" => {
            let suffix = int_suffix_static(&ty_name)?;
            let Lit::Int(n) = &l.lit else {
                return None;
            };
            if !(n.suffix().is_empty() || n.suffix() == ty_name) {
                return None;
            }
            let mag: u128 = n.base10_parse().ok()?;
            let value = if negative {
                if mag == 0 {
                    0
                } else if mag <= (i128::MAX as u128) + 1 {
                    mag.wrapping_neg() as i128
                } else {
                    return None;
                }
            } else {
                i128::try_from(mag).ok()?
            };
            let (min, max) = match ty_name.as_str() {
                "i8" => (i8::MIN as i128, i8::MAX as i128),
                "i16" | "isize" => (i16::MIN as i128, i16::MAX as i128),
                "i32" => (i32::MIN as i128, i32::MAX as i128),
                "i64" => (i64::MIN as i128, i64::MAX as i128),
                "i128" => (i128::MIN, i128::MAX),
                _ => return None,
            };
            (min..=max)
                .contains(&value)
                .then_some(ConstVal::Signed { value, suffix })
        }
        "f32" | "f64" => match &l.lit {
            Lit::Float(f) if f.suffix().is_empty() || f.suffix() == ty_name => {
                let finite = if ty_name == "f32" {
                    f.base10_parse::<f32>().ok()?.is_finite()
                } else {
                    f.base10_parse::<f64>().ok()?.is_finite()
                };
                finite.then_some(ConstVal::Other)
            }
            Lit::Int(n) if n.suffix() == ty_name => {
                let finite = if ty_name == "f32" {
                    n.base10_digits().parse::<f32>().ok()?.is_finite()
                } else {
                    n.base10_digits().parse::<f64>().ok()?.is_finite()
                };
                finite.then_some(ConstVal::Other)
            }
            _ => None,
        },
        "bool" if !negative && matches!(l.lit, Lit::Bool(_)) => Some(ConstVal::Other),
        "char" if !negative && matches!(l.lit, Lit::Char(_)) => Some(ConstVal::Other),
        _ => None,
    }
}

#[derive(Default)]
struct Env {
    constants: BTreeMap<String, ConstVal>,
}

impl Env {
    fn resolve_path(
        &self,
        module: &[String],
        path: &syn::Path,
        shadowed: impl Fn(&str) -> bool,
    ) -> Option<String> {
        if path.leading_colon.is_some() || path.segments.is_empty() {
            return None;
        }
        let mut iter = path.segments.iter().peekable();
        let first = iter.peek()?;
        if !first.arguments.is_empty() {
            return None;
        }
        let first_raw = first.ident.to_string();
        if first_raw == "super" || first_raw == "crate" {
            return None;
        }
        let mut parts = Vec::new();
        if first_raw == "self" {
            iter.next();
            iter.peek()?;
        } else {
            let first_key = ident_key(&first.ident);
            if shadowed(&first_key) {
                return None;
            }
        }
        for seg in iter {
            if !seg.arguments.is_empty() {
                return None;
            }
            let raw = seg.ident.to_string();
            if matches!(raw.as_str(), "self" | "super" | "crate") {
                return None;
            }
            parts.push(ident_key(&seg.ident));
        }
        let rel = parts.join("::");
        Some(qualify(module, &rel))
    }

    fn resolve_const(
        &self,
        module: &[String],
        path: &syn::Path,
        shadowed: impl Fn(&str) -> bool,
    ) -> Option<ConstVal> {
        let key = self.resolve_path(module, path, shadowed)?;
        self.constants.get(&key).copied()
    }
}

fn usize_expr(expr: &Expr, env: &Env, module: &[String], shadowed: impl Fn(&str) -> bool) -> Bound {
    let expr = unwrap_parens_bounded(expr).ok()?;
    match expr {
        Expr::Lit(l) if l.attrs.is_empty() => {
            let Lit::Int(n) = &l.lit else {
                return None;
            };
            if !matches!(n.suffix(), "" | "usize") {
                return None;
            }
            n.base10_parse().ok()
        }
        Expr::Path(p) if p.qself.is_none() && p.attrs.is_empty() => {
            env.resolve_const(module, &p.path, shadowed)?.as_usize()
        }
        _ => None,
    }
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

fn signed_int_literal(expr: &Expr) -> Option<(i128, &'static str)> {
    let expr = unwrap_parens_bounded(expr).ok()?;
    let (negative, lit_expr) = match expr {
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) && u.attrs.is_empty() => {
            (true, unwrap_parens_bounded(&u.expr).ok()?)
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
    let suffix = int_suffix_static(n.suffix())?;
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
fn range_trip_count_values(lo: (i128, &str), hi: (i128, &str), limits: syn::RangeLimits) -> Bound {
    let (lo_val, lo_suf) = lo;
    let (hi_val, hi_suf) = hi;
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

enum VecLen {
    Lit(u64),
    Path(syn::Path),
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

fn safe_type(
    ty: &Type,
    env: &Env,
    module: &[String],
    shadowed: &impl Fn(&str) -> bool,
    depth: usize,
) -> bool {
    if depth > MAX_AST_DEPTH {
        return false;
    }
    match ty {
        Type::Path(t) => {
            t.qself.is_none()
                && t.path
                    .get_ident()
                    .is_some_and(|i| primitive(&i.to_string()))
        }
        Type::Reference(r) => safe_type(&r.elem, env, module, shadowed, depth + 1),
        Type::Tuple(t) => t
            .elems
            .iter()
            .all(|e| safe_type(e, env, module, shadowed, depth + 1)),
        Type::Array(a) => {
            safe_type(&a.elem, env, module, shadowed, depth + 1)
                && usize_expr(&a.len, env, module, shadowed).is_some()
        }
        Type::Slice(s) => safe_type(&s.elem, env, module, shadowed, depth + 1),
        Type::Paren(p) => safe_type(&p.elem, env, module, shadowed, depth + 1),
        _ => false,
    }
}

fn array_type_info(
    ty: &Type,
    env: &Env,
    module: &[String],
    shadowed: &impl Fn(&str) -> bool,
    depth: usize,
) -> (Bound, bool) {
    if depth > MAX_AST_DEPTH {
        return (None, false);
    }
    match ty {
        Type::Array(a) => (usize_expr(&a.len, env, module, shadowed), true),
        Type::Reference(r) => (
            array_type_info(&r.elem, env, module, shadowed, depth + 1).0,
            false,
        ),
        Type::Paren(p) => array_type_info(&p.elem, env, module, shadowed, depth + 1),
        _ => (None, false),
    }
}

fn peel_ref_type(mut ty: &Type, depth: usize) -> Option<&Type> {
    if depth > MAX_AST_DEPTH {
        return None;
    }
    let mut cur_depth = depth;
    while let Type::Paren(p) = ty {
        cur_depth += 1;
        if cur_depth > MAX_AST_DEPTH {
            return None;
        }
        ty = &p.elem;
    }
    match ty {
        Type::Reference(r) => Some(&r.elem),
        _ => None,
    }
}

fn peel_all_ref_types(mut ty: &Type, depth: usize) -> Option<&Type> {
    let mut cur_depth = depth;
    loop {
        if cur_depth > MAX_AST_DEPTH {
            return None;
        }
        match ty {
            Type::Paren(p) => {
                ty = &p.elem;
                cur_depth += 1;
            }
            Type::Reference(r) => {
                ty = &r.elem;
                cur_depth += 1;
            }
            _ => return Some(ty),
        }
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

struct Attributes {
    err: Option<Failure>,
    depth: usize,
}

impl Attributes {
    fn new() -> Self {
        Self {
            err: None,
            depth: 0,
        }
    }

    fn enter(&mut self, span: Span) -> bool {
        if self.err.is_some() {
            return false;
        }
        self.depth += 1;
        if self.depth > MAX_AST_DEPTH {
            self.err = Some((span, "AST nesting exceeds analysis limit".into()));
            self.depth -= 1;
            return false;
        }
        true
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }
}

impl<'ast> Visit<'ast> for Attributes {
    fn visit_attribute(&mut self, a: &'ast syn::Attribute) {
        if !a.path().is_ident("doc") && self.err.is_none() {
            self.err = Some((a.span(), "attributes may change the verified syntax".into()));
        }
    }

    fn visit_expr(&mut self, e: &'ast Expr) {
        if self.enter(e.span()) {
            syn::visit::visit_expr(self, e);
            self.leave();
        }
    }

    fn visit_type(&mut self, t: &'ast Type) {
        if self.enter(t.span()) {
            syn::visit::visit_type(self, t);
            self.leave();
        }
    }

    fn visit_pat(&mut self, p: &'ast Pat) {
        if self.enter(p.span()) {
            syn::visit::visit_pat(self, p);
            self.leave();
        }
    }

    fn visit_block(&mut self, b: &'ast syn::Block) {
        if self.err.is_none() {
            syn::visit::visit_block(self, b);
        }
    }

    fn visit_stmt(&mut self, s: &'ast Stmt) {
        if self.err.is_none() {
            syn::visit::visit_stmt(self, s);
        }
    }

    fn visit_item(&mut self, i: &'ast Item) {
        if self.enter(i.span()) {
            syn::visit::visit_item(self, i);
            self.leave();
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

fn check_item_attrs(attrs: &[syn::Attribute], allow_test: bool) -> Result<()> {
    for a in attrs {
        if a.path().is_ident("doc") {
            continue;
        }
        if allow_test && a.path().is_ident("test") && matches!(a.meta, syn::Meta::Path(_)) {
            continue;
        }
        return Err((
            a.span(),
            "item attributes may change verified syntax or resolution".into(),
        ));
    }
    Ok(())
}

struct FnEntry<'a> {
    display: String,
    module: Vec<String>,
    item: &'a ItemFn,
}

fn collect_env_items<'a>(
    items: &'a [Item],
    module: &[String],
    depth: usize,
    env: &mut Env,
    functions: &mut BTreeMap<String, FnEntry<'a>>,
) -> Result<()> {
    if depth > MAX_AST_DEPTH {
        let span = items.first().map_or_else(Span::call_site, Spanned::span);
        return Err((span, "module nesting exceeds analysis limit".into()));
    }
    let mut values = HashSet::new();
    let mut types = HashSet::new();
    let dup_msg = "cannot prove name resolution with imports, impls, traits, item macros or duplicate definitions";
    let mut register_value = |id: &syn::Ident| -> Result<()> {
        if !values.insert(ident_key(id)) {
            return Err((id.span(), dup_msg.into()));
        }
        Ok(())
    };
    let mut register_type = |id: &syn::Ident| -> Result<()> {
        if primitive(&id.to_string()) {
            return Err((id.span(), "primitive type shadowed".into()));
        }
        if !types.insert(ident_key(id)) {
            return Err((id.span(), dup_msg.into()));
        }
        Ok(())
    };
    for item in items {
        match item {
            Item::Fn(f) => {
                check_item_attrs(&f.attrs, depth == 0)?;
                register_value(&f.sig.ident)?;
                let key = qualify(module, &ident_key(&f.sig.ident));
                let display = qualify(module, &f.sig.ident.to_string());
                functions.insert(
                    key,
                    FnEntry {
                        display,
                        module: module.to_vec(),
                        item: f,
                    },
                );
            }
            Item::Const(c) => {
                check_item_attrs(&c.attrs, false)?;
                let key_name = ident_key(&c.ident);
                if key_name != "_" {
                    register_value(&c.ident)?;
                    if let Some(val) = eval_const_item(c) {
                        env.constants.insert(qualify(module, &key_name), val);
                    }
                }
            }
            Item::Static(s) => {
                check_item_attrs(&s.attrs, false)?;
                register_value(&s.ident)?;
            }
            Item::Struct(s) => {
                check_item_attrs(&s.attrs, false)?;
                if matches!(s.fields, syn::Fields::Unit | syn::Fields::Unnamed(_)) {
                    register_value(&s.ident)?;
                }
                register_type(&s.ident)?;
            }
            Item::Enum(e) => {
                check_item_attrs(&e.attrs, false)?;
                register_type(&e.ident)?;
            }
            Item::Mod(m) => {
                check_item_attrs(&m.attrs, false)?;
                if m.unsafety.is_some() {
                    return Err((
                        m.span(),
                        "unsafe module is outside contract analysis".into(),
                    ));
                }
                let Some((_, sub_items)) = &m.content else {
                    return Err((
                        m.span(),
                        "out-of-line module loads unchecked external source".into(),
                    ));
                };
                register_type(&m.ident)?;
                let mut child = module.to_vec();
                child.push(ident_key(&m.ident));
                collect_env_items(sub_items, &child, depth + 1, env, functions)?;
            }
            Item::Type(t) => {
                check_item_attrs(&t.attrs, false)?;
                register_type(&t.ident)?;
            }
            Item::ForeignMod(fm) => {
                check_item_attrs(&fm.attrs, false)?;
                for foreign in &fm.items {
                    match foreign {
                        syn::ForeignItem::Fn(f) => {
                            check_item_attrs(&f.attrs, false)?;
                            register_value(&f.sig.ident)?;
                        }
                        syn::ForeignItem::Static(s) => {
                            check_item_attrs(&s.attrs, false)?;
                            register_value(&s.ident)?;
                        }
                        syn::ForeignItem::Type(t) => {
                            check_item_attrs(&t.attrs, false)?;
                            register_type(&t.ident)?;
                        }
                        _ => {
                            return Err((foreign.span(), dup_msg.into()));
                        }
                    }
                }
            }
            _ => {
                return Err((item.span(), dup_msg.into()));
            }
        }
    }
    Ok(())
}

// Reject name resolution that could replace a primitive, inject extra bindings,
// load unchecked external modules, or apply non-doc item attributes.
fn environment(file: &syn::File) -> Result<(Env, BTreeMap<String, FnEntry<'_>>)> {
    if let Some(a) = file.attrs.iter().find(|a| !a.path().is_ident("doc")) {
        return Err((
            a.span(),
            "crate attributes are outside contract analysis".into(),
        ));
    }
    let mut env = Env::default();
    let mut functions = BTreeMap::new();
    collect_env_items(&file.items, &[], 0, &mut env, &mut functions)?;
    Ok((env, functions))
}

#[derive(Clone)]
struct ResolveError {
    failure: Failure,
    path: Vec<PathStep>,
    // Depth-limit rejections depend on caller stack depth and must not poison
    // the cache for shallower callers of the same function.
    cacheable: bool,
}

impl ResolveError {
    fn permanent(function: &str, failure: Failure) -> Self {
        let step = PathStep {
            function: function.to_owned(),
            span: failure.0,
            contribution: None,
        };
        Self {
            failure,
            path: vec![step],
            cacheable: true,
        }
    }

    fn transient(function: &str, failure: Failure) -> Self {
        let step = PathStep {
            function: function.to_owned(),
            span: failure.0,
            contribution: None,
        };
        Self {
            failure,
            path: vec![step],
            cacheable: false,
        }
    }

    fn prepend_call(mut self, caller: &str, call_span: Span) -> Self {
        self.path.insert(
            0,
            PathStep {
                function: caller.to_owned(),
                span: call_span,
                contribution: None,
            },
        );
        self
    }
}

type ResolveResult<T> = std::result::Result<T, ResolveError>;

struct Graph<'a> {
    env: Env,
    functions: BTreeMap<String, FnEntry<'a>>,
    visiting: HashSet<String>,
    cache: HashMap<String, std::result::Result<Cost, (Failure, Vec<PathStep>)>>,
}

impl Graph<'_> {
    fn resolve(
        &mut self,
        key: &str,
        display_call: &str,
        caller: Option<&str>,
        span: Span,
    ) -> ResolveResult<Cost> {
        if let Some(old) = self.cache.get(key) {
            return match old {
                Ok(cost) => {
                    let mut c = cost.clone();
                    if let Some(caller_name) = caller {
                        c.prepend_call(caller_name, span);
                    }
                    Ok(c)
                }
                Err((failure, path)) => {
                    let mut err = ResolveError {
                        failure: failure.clone(),
                        path: path.clone(),
                        cacheable: true,
                    };
                    if let Some(caller_name) = caller {
                        err = err.prepend_call(caller_name, span);
                    }
                    Err(err)
                }
            };
        }
        let Some((display, module, f)) = self
            .functions
            .get(key)
            .map(|entry| (entry.display.clone(), entry.module.clone(), entry.item))
        else {
            let msg = format!("unresolved call to {display_call}");
            return Err(match caller {
                Some(caller_name) => ResolveError::permanent(caller_name, (span, msg)),
                None => ResolveError::permanent(display_call, (span, msg)),
            });
        };
        if self.visiting.contains(key) {
            let mut err = ResolveError::permanent(
                &display,
                (
                    span,
                    format!("recursive or excessively deep call to {display}"),
                ),
            );
            if let Some(caller_name) = caller {
                err = err.prepend_call(caller_name, span);
            }
            return Err(err);
        }
        if self.visiting.len() >= MAX_CALL_DEPTH {
            let mut err = ResolveError::transient(
                &display,
                (
                    span,
                    format!("recursive or excessively deep call to {display}"),
                ),
            );
            if let Some(caller_name) = caller {
                err = err.prepend_call(caller_name, span);
            }
            return Err(err);
        }
        self.visiting.insert(key.into());
        let result = self.function(&display, &module, f).map_err(|mut err| {
            err.failure.1 = format!("{display} → {}", err.failure.1);
            err
        });
        self.visiting.remove(key);
        match &result {
            Ok(cost) => {
                self.cache.insert(key.into(), Ok(cost.clone()));
            }
            Err(err) if err.cacheable => {
                self.cache
                    .insert(key.into(), Err((err.failure.clone(), err.path.clone())));
            }
            Err(_) => {}
        }
        match result {
            Ok(mut cost) => {
                if let Some(caller_name) = caller {
                    cost.prepend_call(caller_name, span);
                }
                Ok(cost)
            }
            Err(mut err) => {
                if let Some(caller_name) = caller {
                    err = err.prepend_call(caller_name, span);
                }
                Err(err)
            }
        }
    }

    fn function(&mut self, display: &str, module: &[String], f: &ItemFn) -> ResolveResult<Cost> {
        let mut attrs = Attributes::new();
        attrs.visit_item_fn(f);
        if let Some(e) = attrs.err {
            return Err(ResolveError::permanent(display, e));
        }
        let sig = &f.sig;
        let no_locals = |_: &str| false;
        if sig.asyncness.is_some()
            || sig.unsafety.is_some()
            || sig.abi.is_some()
            || sig.variadic.is_some()
            || !safe_generics(&sig.generics)
            || matches!(&sig.output, syn::ReturnType::Type(_, t) if !safe_type(t, &self.env, module, &no_locals, 0))
        {
            return Err(ResolveError::permanent(
                display,
                (sig.span(), "unsupported signature or return type".into()),
            ));
        }
        let mut scope = Scope {
            graph: self,
            fn_display: display.to_owned(),
            module: module.to_vec(),
            locals: Vec::new(),
        };
        for arg in &sig.inputs {
            if let syn::FnArg::Typed(a) = arg {
                let no_shadow = |_: &str| false;
                if safe_type(&a.ty, &scope.graph.env, &scope.module, &no_shadow, 0) {
                    scope
                        .bind_with_type(&a.pat, Some(&a.ty), (None, false), 0)
                        .map_err(|e| ResolveError::permanent(display, e))?;
                    continue;
                }
            }
            return Err(ResolveError::permanent(
                display,
                (
                    arg.span(),
                    "parameter may have custom operators or destruction".into(),
                ),
            ));
        }
        let mut total = Cost::zero();
        scope.block_into(&f.block, 0, &mut total)?;
        Ok(total)
    }
}

#[derive(Clone)]
struct LocalBinding {
    name: String,
    array_len: Bound,
    // Only owned fixed arrays cannot coerce to slices on reassignment.
    owned_array: bool,
}

struct Scope<'g, 'a> {
    graph: &'g mut Graph<'a>,
    fn_display: String,
    module: Vec<String>,
    locals: Vec<LocalBinding>,
}

impl Scope<'_, '_> {
    fn has_local(&self, name: &str) -> bool {
        self.locals.iter().any(|b| b.name == name)
    }

    fn local_binding(&self, name: &str) -> Option<&LocalBinding> {
        self.locals.iter().rev().find(|b| b.name == name)
    }

    fn err(&self, failure: Failure) -> ResolveError {
        ResolveError::permanent(&self.fn_display, failure)
    }

    fn resolve_usize(&self, expr: &Expr) -> Bound {
        usize_expr(expr, &self.graph.env, &self.module, |n| self.has_local(n))
    }

    fn resolve_const(&self, path: &syn::Path) -> Option<ConstVal> {
        self.graph
            .env
            .resolve_const(&self.module, path, |n| self.has_local(n))
    }

    fn is_safe_type(&self, ty: &Type) -> bool {
        safe_type(ty, &self.graph.env, &self.module, &|n| self.has_local(n), 0)
    }

    fn bind_with_type(
        &mut self,
        p: &Pat,
        ty: Option<&Type>,
        init_info: (Bound, bool),
        depth: usize,
    ) -> Result<()> {
        check_depth(depth, p.span())?;
        match p {
            Pat::Ident(i) if i.subpat.is_none() => {
                let (array_len, owned_array) = match ty {
                    Some(t) => {
                        array_type_info(t, &self.graph.env, &self.module, &|n| self.has_local(n), 0)
                    }
                    None => {
                        let (init_len, init_owned) = init_info;
                        if i.by_ref.is_some() {
                            (
                                if i.mutability.is_some() {
                                    None
                                } else {
                                    init_len
                                },
                                false,
                            )
                        } else if i.mutability.is_some() {
                            (if init_owned { init_len } else { None }, init_owned)
                        } else {
                            (init_len, init_owned)
                        }
                    }
                };
                self.locals.push(LocalBinding {
                    name: ident_key(&i.ident),
                    array_len,
                    owned_array,
                });
            }
            Pat::Wild(_) => (),
            Pat::Type(t) if self.is_safe_type(&t.ty) => {
                // Explicit type annotation overrides initializer inference so slice
                // annotations (e.g. `let mut s: &[u8] = &[1, 2];`) never retain a fixed length.
                self.bind_with_type(&t.pat, Some(&t.ty), (None, false), depth + 1)?;
            }
            Pat::Tuple(t) => {
                let tuple_elems =
                    ty.and_then(|ty| peel_all_ref_types(ty, 0))
                        .and_then(|ty| match ty {
                            Type::Tuple(tt) if tt.elems.len() == t.elems.len() => Some(&tt.elems),
                            _ => None,
                        });
                for (idx, elem) in t.elems.iter().enumerate() {
                    let elem_ty = tuple_elems.map(|elems| &elems[idx]);
                    self.bind_with_type(elem, elem_ty, (None, false), depth + 1)?;
                }
            }
            Pat::Reference(r) => {
                let inner_ty = ty.and_then(|t| peel_ref_type(t, 0));
                self.bind_with_type(&r.pat, inner_ty, (None, false), depth + 1)?;
            }
            Pat::Paren(p) => self.bind_with_type(&p.pat, ty, init_info, depth + 1)?,
            _ => return Err((p.span(), "unsupported binding or type".into())),
        }
        Ok(())
    }

    fn expr_array_info(&self, expr: &Expr, depth: usize) -> (Bound, bool) {
        if depth > MAX_AST_DEPTH {
            return (None, false);
        }
        let Ok(expr) = unwrap_parens_bounded(expr) else {
            return (None, false);
        };
        match expr {
            Expr::Array(a) => (u64::try_from(a.elems.len()).ok(), true),
            Expr::Repeat(r) => (self.resolve_usize(&r.len), true),
            Expr::Reference(r) => (self.expr_array_info(&r.expr, depth + 1).0, false),
            Expr::Path(p) if p.qself.is_none() => p
                .path
                .get_ident()
                .and_then(|id| self.local_binding(&ident_key(id)))
                .map_or((None, false), |b| (b.array_len, b.owned_array)),
            _ => (None, false),
        }
    }

    fn range_endpoint(&self, expr: &Expr) -> Option<(i128, &'static str)> {
        let expr = unwrap_parens_bounded(expr).ok()?;
        if let Some(lit) = signed_int_literal(expr) {
            return Some(lit);
        }
        match expr {
            Expr::Path(p) if p.qself.is_none() && p.attrs.is_empty() => {
                self.resolve_const(&p.path)?.as_range_endpoint()
            }
            Expr::MethodCall(m)
                if m.attrs.is_empty()
                    && m.method == "len"
                    && m.args.is_empty()
                    && m.turbofish.is_none() =>
            {
                let len = self.expr_array_info(&m.receiver, 0).0?;
                Some((i128::from(len), "usize"))
            }
            _ => None,
        }
    }

    fn range_trip_count(&self, lo: &Expr, hi: &Expr, limits: syn::RangeLimits) -> Bound {
        let lo_val = self.range_endpoint(lo)?;
        let hi_val = self.range_endpoint(hi)?;
        range_trip_count_values(lo_val, hi_val, limits)
    }

    fn block_into(&mut self, b: &syn::Block, depth: usize, total: &mut Cost) -> ResolveResult<()> {
        check_depth(depth, b.span()).map_err(|e| self.err(e))?;
        let n = self.locals.len();
        for stmt in &b.stmts {
            match stmt {
                Stmt::Local(l) => {
                    let init_info = if let Some(init) = &l.init {
                        if init.diverge.is_some() {
                            return Err(self.err((l.span(), "let-else is unsupported".into())));
                        }
                        self.expr_into(&init.expr, depth + 1, total)?;
                        self.expr_array_info(&init.expr, 0)
                    } else {
                        return Err(self.err((l.span(), "uninitialised local".into())));
                    };
                    self.bind_with_type(&l.pat, None, init_info, 0)
                        .map_err(|e| self.err(e))?;
                }
                Stmt::Expr(x, _) => self.expr_into(x, depth + 1, total)?,
                _ => {
                    return Err(self.err((
                        stmt.span(),
                        "macro or local item has unknown effects".into(),
                    )))
                }
            }
        }
        self.locals.truncate(n);
        Ok(())
    }

    fn expr_into(&mut self, mut x: &Expr, mut depth: usize, total: &mut Cost) -> ResolveResult<()> {
        loop {
            check_depth(depth, x.span()).map_err(|e| self.err(e))?;
            match x {
                Expr::Lit(l) if !matches!(l.lit, Lit::Verbatim(_)) => return Ok(()),
                Expr::Continue(_) => return Ok(()),
                Expr::Path(p) if p.qself.is_none() => {
                    let is_local = p
                        .path
                        .get_ident()
                        .is_some_and(|i| self.has_local(&ident_key(i)));
                    if !is_local && self.resolve_const(&p.path).is_none() {
                        return Err(
                            self.err((x.span(), "expression has unverified effects".into()))
                        );
                    }
                    return Ok(());
                }
                Expr::Unary(u) => {
                    x = &u.expr;
                    depth += 1;
                }
                Expr::Reference(r) => {
                    x = &r.expr;
                    depth += 1;
                }
                Expr::Paren(p) => {
                    x = &p.expr;
                    depth += 1;
                }
                Expr::Field(f) if matches!(f.member, syn::Member::Unnamed(_)) => {
                    x = &f.base;
                    depth += 1;
                }
                Expr::Cast(c) if self.is_safe_type(&c.ty) => {
                    x = &c.expr;
                    depth += 1;
                }
                Expr::MethodCall(m)
                    if (m.method == "len" || m.method == "is_empty")
                        && m.args.is_empty()
                        && m.turbofish.is_none() =>
                {
                    x = &m.receiver;
                    depth += 1;
                }
                Expr::Repeat(r) if self.resolve_usize(&r.len).is_some() => {
                    x = &r.expr;
                    depth += 1;
                }
                Expr::Return(r) => {
                    if let Some(e) = &r.expr {
                        x = e;
                        depth += 1;
                    } else {
                        return Ok(());
                    }
                }
                Expr::Break(b) => {
                    if let Some(e) = &b.expr {
                        x = e;
                        depth += 1;
                    } else {
                        return Ok(());
                    }
                }
                Expr::Block(b) => return self.block_into(&b.block, depth + 1, total),
                Expr::Index(i) => {
                    self.expr_into(&i.expr, depth + 1, total)?;
                    let idx = unwrap_parens_bounded(&i.index).map_err(|e| self.err(e))?;
                    if let Expr::Range(r) = idx {
                        if let Some(lo) = &r.start {
                            self.expr_into(lo, depth + 1, total)?;
                        }
                        if let Some(hi) = &r.end {
                            self.expr_into(hi, depth + 1, total)?;
                        }
                    } else {
                        self.expr_into(&i.index, depth + 1, total)?;
                    }
                    return Ok(());
                }
                Expr::Assign(a) => {
                    self.expr_into(&a.left, depth + 1, total)?;
                    x = &a.right;
                    depth += 1;
                }
                Expr::Binary(a) => {
                    self.expr_into(&a.left, depth + 1, total)?;
                    x = &a.right;
                    depth += 1;
                }
                Expr::Array(a) => {
                    for e in &a.elems {
                        self.expr_into(e, depth + 1, total)?;
                    }
                    return Ok(());
                }
                Expr::Tuple(t) => {
                    for e in &t.elems {
                        self.expr_into(e, depth + 1, total)?;
                    }
                    return Ok(());
                }
                Expr::If(i) => {
                    self.expr_into(&i.cond, depth + 1, total)?;
                    self.block_into(&i.then_branch, depth + 1, total)?;
                    if let Some((_, other)) = &i.else_branch {
                        x = other;
                        depth += 1;
                    } else {
                        return Ok(());
                    }
                }
                Expr::ForLoop(f) => {
                    let iter_expr = unwrap_parens_bounded(&f.expr).map_err(|e| self.err(e))?;
                    let count = match iter_expr {
                        Expr::Range(r) => {
                            let (Some(lo), Some(hi)) = (&r.start, &r.end) else {
                                return Err(self.err((r.span(), "open range".into())));
                            };
                            self.expr_into(lo, depth + 1, total)?;
                            self.expr_into(hi, depth + 1, total)?;
                            self.range_trip_count(lo, hi, r.limits)
                        }
                        _ => {
                            let target = match iter_expr {
                                Expr::Reference(r) => {
                                    unwrap_parens_bounded(&r.expr).map_err(|e| self.err(e))?
                                }
                                other => other,
                            };
                            match target {
                                Expr::Array(a) => {
                                    for e in &a.elems {
                                        self.expr_into(e, depth + 1, total)?;
                                    }
                                    u64::try_from(a.elems.len()).ok()
                                }
                                Expr::Repeat(r) => {
                                    let len = self.resolve_usize(&r.len).ok_or_else(|| {
                                        self.err((
                                            r.span(),
                                            "expression has unverified effects".into(),
                                        ))
                                    })?;
                                    self.expr_into(&r.expr, depth + 1, total)?;
                                    Some(len)
                                }
                                _ => {
                                    self.expr_into(&f.expr, depth + 1, total)?;
                                    self.expr_array_info(iter_expr, 0).0
                                }
                            }
                        }
                    };
                    let n = self.locals.len();
                    self.bind_with_type(&f.pat, None, (None, false), 0)
                        .map_err(|e| self.err(e))?;
                    let mut body_cost = Cost::zero();
                    self.block_into(&f.body, depth + 1, &mut body_cost)?;
                    total.add(body_cost.repeat(count, &self.fn_display, f.span()));
                    self.locals.truncate(n);
                    return Ok(());
                }
                Expr::Call(c) => {
                    let path = match &*c.func {
                        Expr::Path(p) if p.qself.is_none() => &p.path,
                        _ => return Err(self.err((c.span(), "indirect call".into()))),
                    };
                    if path.leading_colon.is_some() || path.segments.is_empty() {
                        return Err(self.err((c.span(), "unresolved call".into())));
                    }
                    if path.segments.len() == 1 {
                        let id = &path.segments[0].ident;
                        let key = ident_key(id);
                        if self.has_local(&key) {
                            return Err(self.err((id.span(), "shadowed function".into())));
                        }
                    } else {
                        let first = &path.segments[0].ident;
                        let first_raw = first.to_string();
                        if first_raw == "super" {
                            return Err(self.err((
                                first.span(),
                                "super:: call paths are outside contract analysis".into(),
                            )));
                        }
                        if first_raw == "crate" {
                            return Err(self.err((
                                first.span(),
                                "crate:: call paths are outside contract analysis".into(),
                            )));
                        }
                        if first_raw != "self" && self.has_local(&ident_key(first)) {
                            return Err(self.err((first.span(), "shadowed module".into())));
                        }
                    }
                    let display_call = path
                        .segments
                        .iter()
                        .map(|s| s.ident.to_string())
                        .collect::<Vec<_>>()
                        .join("::");
                    let key = self
                        .graph
                        .env
                        .resolve_path(&self.module, path, |n| self.has_local(n))
                        .ok_or_else(|| {
                            self.err((path.span(), format!("unresolved call to {display_call}")))
                        })?;
                    let mut call_cost = Cost::zero();
                    call_cost.bounds[2] = Some(1);
                    call_cost.paths[2].push(PathStep {
                        function: self.fn_display.clone(),
                        span: c.span(),
                        contribution: Some(1),
                    });
                    let callee_cost = self.graph.resolve(
                        &key,
                        &display_call,
                        Some(&self.fn_display),
                        c.span(),
                    )?;
                    call_cost.add(callee_cost);
                    total.add(call_cost);
                    for a in &c.args {
                        self.expr_into(a, depth + 1, total)?;
                    }
                    return Ok(());
                }
                Expr::Macro(m)
                    if m.mac.path.leading_colon.is_some()
                        && m.mac.path.segments.len() == 2
                        && m.mac.path.segments[0].ident == "std"
                        && m.mac.path.segments[1].ident == "vec"
                        && m.mac.path.segments.iter().all(|s| s.arguments.is_empty()) =>
                {
                    let (elem_size, vec_len) = m
                        .mac
                        .parse_body_with(|s: syn::parse::ParseStream<'_>| {
                            let elem_size = fixed_primitive_elem_size(s)?;
                            s.parse::<syn::Token![;]>()?;
                            if s.peek(syn::LitInt) {
                                let n: syn::LitInt = s.parse()?;
                                if !matches!(n.suffix(), "" | "usize") {
                                    return Err(syn::Error::new(n.span(), "expected usize length"));
                                }
                                let count = n.base10_parse::<u64>().ok();
                                Ok((elem_size, count.map(VecLen::Lit)))
                            } else {
                                let path: syn::Path = s.parse()?;
                                Ok((elem_size, Some(VecLen::Path(path))))
                            }
                        })
                        .map_err(|_| {
                            self.err((
                                m.span(),
                                "expected ::std::vec![<fixed-width primitive literal>; N]".into(),
                            ))
                        })?;
                    let count = match vec_len {
                        Some(VecLen::Lit(n)) => Some(n),
                        None => None,
                        Some(VecLen::Path(path)) => {
                            let len = self
                                .resolve_const(&path)
                                .and_then(ConstVal::as_usize)
                                .ok_or_else(|| {
                                    self.err((
                                        path.span(),
                                        "expected literal or verified usize constant length".into(),
                                    ))
                                })?;
                            Some(len)
                        }
                    };
                    let bytes = count.and_then(|n| n.checked_mul(elem_size));
                    let mut alloc_cost = Cost::zero();
                    alloc_cost.bounds[0] = bytes;
                    if bytes != Some(0) {
                        alloc_cost.paths[0].push(PathStep {
                            function: self.fn_display.clone(),
                            span: m.span(),
                            contribution: bytes,
                        });
                    }
                    total.add(alloc_cost);
                    return Ok(());
                }
                _ => return Err(self.err((x.span(), "expression has unverified effects".into()))),
            }
        }
    }
}

struct Nested {
    errors: Vec<Value>,
    depth: usize,
    overflowed: bool,
}

impl Nested {
    fn new() -> Self {
        Self {
            errors: Vec::new(),
            depth: 0,
            overflowed: false,
        }
    }

    fn enter(&mut self, span: Span) -> bool {
        if self.overflowed {
            return false;
        }
        self.depth += 1;
        if self.depth > MAX_AST_DEPTH {
            self.overflowed = true;
            self.errors.push(diagnostic(
                (span, "AST nesting exceeds analysis limit".into()),
                "R3002",
            ));
            self.depth -= 1;
            return false;
        }
        true
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }
}

impl<'ast> Visit<'ast> for Nested {
    fn visit_attribute(&mut self, a: &'ast syn::Attribute) {
        if a.path().is_ident("budget") {
            self.errors.push(diagnostic(
                (a.span(), "budget requires a top-level free function".into()),
                "R3001",
            ));
        }
    }

    fn visit_expr(&mut self, e: &'ast Expr) {
        if self.enter(e.span()) {
            syn::visit::visit_expr(self, e);
            self.leave();
        }
    }

    fn visit_type(&mut self, t: &'ast Type) {
        if self.enter(t.span()) {
            syn::visit::visit_type(self, t);
            self.leave();
        }
    }

    fn visit_pat(&mut self, p: &'ast Pat) {
        if self.enter(p.span()) {
            syn::visit::visit_pat(self, p);
            self.leave();
        }
    }

    fn visit_block(&mut self, b: &'ast syn::Block) {
        if !self.overflowed {
            syn::visit::visit_block(self, b);
        }
    }

    fn visit_stmt(&mut self, s: &'ast Stmt) {
        if !self.overflowed {
            syn::visit::visit_stmt(self, s);
        }
    }

    fn visit_item(&mut self, i: &'ast Item) {
        if self.enter(i.span()) {
            syn::visit::visit_item(self, i);
            self.leave();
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
    let mut nested = Nested::new();
    nested.visit_file(file);
    let nested_overflow = nested.overflowed;
    errors.extend(nested.errors);

    let top_functions: BTreeMap<String, (String, Span)> = file
        .items
        .iter()
        .filter_map(|i| {
            if let Item::Fn(f) = i {
                Some((
                    ident_key(&f.sig.ident),
                    (f.sig.ident.to_string(), f.sig.ident.span()),
                ))
            } else {
                None
            }
        })
        .collect();

    let mut report = json!({});
    let env_result = if nested_overflow {
        Err((
            file.items
                .first()
                .map_or_else(Span::call_site, Spanned::span),
            "AST nesting exceeds analysis limit".into(),
        ))
    } else {
        environment(file)
    };
    match env_result {
        Err((env_span, env_msg)) => {
            for (key, (name, _)) in &top_functions {
                let budget = budgets.get(key);
                let entry = json!({
                    "contract": budget.map(|b| b.iter().map(|(&i, &n)| (KEYS[i], n)).collect::<BTreeMap<_, _>>()),
                    "unknown": env_msg,
                });
                if budget.is_some() {
                    let path = [PathStep {
                        function: name.clone(),
                        span: env_span,
                        contribution: None,
                    }];
                    errors.push(diagnostic_with_path(
                        (env_span, format!("{name}: cannot prove budget: {env_msg}")),
                        "R3002",
                        &path,
                    ));
                }
                report[name] = entry;
            }
        }
        Ok((env, functions)) => {
            let mut graph = Graph {
                env,
                functions,
                visiting: HashSet::new(),
                cache: HashMap::new(),
            };
            let keys: Vec<String> = graph.functions.keys().cloned().collect();
            for key in keys {
                let (name, span) = {
                    let entry = &graph.functions[&key];
                    (entry.display.clone(), entry.item.sig.ident.span())
                };
                let budget = budgets.get(&key);
                let mut entry = json!({
                    "contract": budget.map(|b| b.iter().map(|(&i, &n)| (KEYS[i], n)).collect::<BTreeMap<_, _>>())
                });
                match graph.resolve(&key, &name, None, span) {
                    Err(err) => {
                        entry["unknown"] = json!(err.failure.1);
                        if budget.is_some() {
                            errors.push(diagnostic_with_path(
                                (
                                    err.failure.0,
                                    format!("{name}: cannot prove budget: {}", err.failure.1),
                                ),
                                "R3002",
                                &err.path,
                            ));
                        }
                    }
                    Ok(cost) => {
                        for (i, res_key) in KEYS.iter().enumerate() {
                            let value = cost.bounds[i];
                            entry[*res_key] = json!(value);
                            if let Some(&limit) = budget.and_then(|b| b.get(&i)) {
                                if !matches!(value, Some(v) if v <= limit) {
                                    let desc = value.map_or("unknown".into(), |v| v.to_string());
                                    let path = &cost.paths[i];
                                    let leaf_span = path.last().map_or(span, |step| step.span);
                                    let chain = if path.len() > 1 {
                                        format!(
                                            " (via {})",
                                            path.iter()
                                                .map(|s| s.function.as_str())
                                                .collect::<Vec<_>>()
                                                .join(" → ")
                                        )
                                    } else {
                                        String::new()
                                    };
                                    let contrib = path
                                        .first()
                                        .and_then(|s| s.contribution)
                                        .map(|c| format!(", contribution {c}"))
                                        .unwrap_or_default();
                                    let msg = if chain.is_empty() && !contrib.is_empty() {
                                        format!(
                                            "{name}: {res_key} upper bound {desc}, required <= {limit} ({})",
                                            contrib.trim_start_matches(", ")
                                        )
                                    } else {
                                        format!(
                                            "{name}: {res_key} upper bound {desc}, required <= {limit}{chain}{contrib}"
                                        )
                                    };
                                    let fallback;
                                    let emit_path = if path.is_empty() {
                                        fallback = [PathStep {
                                            function: name.clone(),
                                            span: leaf_span,
                                            contribution: value,
                                        }];
                                        &fallback[..]
                                    } else {
                                        path.as_slice()
                                    };
                                    errors.push(diagnostic_budget(
                                        leaf_span, msg, res_key, limit, value, emit_path,
                                    ));
                                }
                            }
                        }
                    }
                }
                report[name] = entry;
            }
        }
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
        assert_eq!(e[0]["resource"], "heap");
        assert_eq!(e[0]["limit"], 7);
        assert_eq!(e[0]["bound"], 8);
        assert_eq!(e[0]["call_path"].as_array().unwrap().len(), 2);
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
        let path = e[0]["call_path"].as_array().unwrap();
        assert_eq!(path.len(), 3);
        assert_eq!(path[0]["function"], "a");
        assert_eq!(path[0]["line"], 1);
        assert_eq!(path[1]["function"], "b");
        assert_eq!(path[1]["line"], 2);
        assert_eq!(path[2]["function"], "c");
        assert_eq!(path[2]["line"], 3);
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
        assert_eq!(e[0]["resource"], "heap");
        assert_eq!(e[0]["limit"], 0);
        assert_eq!(e[0]["bound"], 3);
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

    #[test]
    fn inline_modules_compose_and_fail_closed() {
        let (r, e) = check(
            "mod math {
                pub const LEN: usize = 3;
                pub mod sub {
                    pub fn alloc_two() { let _v = ::std::vec![0u16; 2]; }
                }
                pub fn step(x: &[u8; LEN]) {
                    for _ in x {
                        sub::alloc_two();
                    }
                }
            }
            #[budget(heap=12,iterations=3,calls=4)]
            fn entry(x: &[u8; math::LEN]) {
                math::step(x);
            }",
        );
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(r["entry"]["heap"], 12);
        assert_eq!(r["entry"]["iterations"], 3);
        assert_eq!(r["entry"]["calls"], 4);

        for bad in [
            "mod m; #[budget(heap=0)] fn a(){}",
            "#[macro_use] mod m {} #[budget(heap=0)] fn a(){}",
            "#[cfg(false)] mod m {} #[budget(heap=0)] fn a(){}",
            "mod m { use std::io; } #[budget(heap=0)] fn a(){}",
            "mod m { impl Foo for Bar {} } #[budget(heap=0)] fn a(){}",
            "mod m { pub fn f() {} } mod m { pub fn g() {} } #[budget(heap=0)] fn a(){}",
            "mod m { pub fn f() { let _ = String::new(); } } #[budget(heap=0)] fn a(){ m::f(); }",
            "mod m { pub fn f() {} } #[budget(heap=0)] fn a(){ let m = 1u8; m::f(); }",
            "mod m { pub fn f() { super::g(); } } fn g() {} #[budget(heap=0)] fn a(){ m::f(); }",
            "mod m { pub fn f() { crate::g(); } } fn g() {} #[budget(heap=0)] fn a(){ m::f(); }",
        ] {
            assert!(!check(bad).1.is_empty(), "{bad}");
        }
    }

    #[test]
    fn fixed_array_bindings_and_const_limits() {
        let (r, e) = check(
            "const N: usize = 4;
            const GAIN: f32 = 0.5;
            #[budget(heap=4,iterations=16,calls=0)]
            fn run(a: &[f32; N], mut b: [u8; 4]) -> f32 {
                let mut acc = 0.0f32;
                let _v = ::std::vec![0u8; N];
                for x in a {
                    acc += *x * GAIN;
                }
                b[0] = 1;
                for _ in &b {
                    acc += 1.0f32;
                }
                let local = [1u8, 2, 3, 4];
                for i in 0..local.len() {
                    acc += local[i] as f32;
                }
                let mut owned = [0u8; N];
                owned[0] = 1;
                for _ in owned {
                    acc += 1.0f32;
                }
                acc
            }",
        );
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(r["run"]["heap"], 4);
        assert_eq!(r["run"]["iterations"], 16);

        // Mutable slice-typed or mutable ref binding must not keep a fixed length.
        for bad in [
            "#[budget(iterations=4)] fn f(s: &[u8]) { let mut a: &[u8] = &[1, 2, 3, 4]; a = s; for _ in a {} }",
            "#[budget(iterations=4)] fn f(s: &[u8]) { let mut a = &[1u8, 2, 3, 4]; a = s; for _ in a {} }",
            "const N: usize = 4; #[budget(iterations=4)] fn f(N: usize) { for _ in 0..N {} }",
            "const N: usize = 1 + 1; #[budget(iterations=2)] fn f() { for _ in 0..N {} }",
            "const N: usize = 70000; #[budget(heap=0)] fn f() { let _ = [0u8; N]; }",
            "const N: u8 = 255; #[budget(heap=0)] fn f() { let _v = ::std::vec![0u8; N]; }",
            "const X: u8 = 256; #[budget(heap=0)] fn f() { let _ = X; }",
            "const X: u8 = (#[cfg(false)] 1); #[budget(heap=0)] fn f() { let _ = X; }",
        ] {
            assert!(!check(bad).1.is_empty(), "{bad}");
        }
    }

    #[test]
    fn deep_ast_returns_error_without_overflow() {
        // Test parsed inputs just above MAX_AST_DEPTH (64) without hitting
        // syn::parse_file's own debug-build recursion limit on 2 MiB test stacks.
        let parens = format!(
            "#[budget(heap=0)] fn a() -> u8 {{ {}1u8{} }}",
            "(".repeat(72),
            ")".repeat(72)
        );
        let blocks = format!(
            "#[budget(heap=0)] fn a() {{ {} }}",
            "{ ".repeat(70) + &"}".repeat(70)
        );
        let bins = format!(
            "#[budget(heap=0)] fn a() -> u8 {{ {}1u8 }}",
            "1u8 + ".repeat(72)
        );
        let types = format!("#[budget(heap=0)] fn a(_x: {}u8) {{}}", "&".repeat(40));
        for (name, src) in [("parens", parens), ("blocks", blocks), ("bins", bins)] {
            let (_, e) = check(&src);
            assert!(!e.is_empty(), "expected clean error for deep AST: {name}");
            assert_eq!(e[0]["code"], "R3002", "{name}: {e:?}");
        }
        // Parsed 40-deep types stay within syn's 2 MiB debug stack and pass cleanly.
        assert!(check(&types).1.is_empty());

        // Also build depth-200 ASTs directly (without re-parsing through syn)
        // so contracts::analyse itself is verified well beyond MAX_AST_DEPTH.
        let leaf: Expr = syn::parse_quote!(1u8);
        let mut expr = leaf.clone();
        for _ in 0..200 {
            expr = Expr::Block(syn::ExprBlock {
                attrs: vec![],
                label: None,
                block: syn::Block {
                    brace_token: Default::default(),
                    stmts: vec![Stmt::Expr(expr, None)],
                },
            });
        }
        let mut f_block: ItemFn = syn::parse_quote!(
            #[budget(heap = 0)]
            fn a() -> u8 {
                1u8
            }
        );
        f_block.block.stmts = vec![Stmt::Expr(expr, None)];
        let mut file = syn::File {
            shebang: None,
            attrs: vec![],
            items: vec![Item::Fn(f_block)],
        };
        let (_, e) = analyse(&mut file);
        assert_eq!(e[0]["code"], "R3002", "{e:?}");

        let mut pexpr = leaf.clone();
        for _ in 0..200 {
            pexpr = Expr::Paren(syn::ExprParen {
                attrs: vec![],
                paren_token: Default::default(),
                expr: Box::new(pexpr),
            });
        }
        let mut f_paren: ItemFn = syn::parse_quote!(
            #[budget(heap = 0)]
            fn a() -> u8 {
                1u8
            }
        );
        f_paren.block.stmts = vec![Stmt::Expr(pexpr, None)];
        let mut file = syn::File {
            shebang: None,
            attrs: vec![],
            items: vec![Item::Fn(f_paren)],
        };
        let (_, e) = analyse(&mut file);
        assert_eq!(e[0]["code"], "R3002", "{e:?}");

        let mut bexpr = leaf.clone();
        for _ in 0..200 {
            bexpr = Expr::Binary(syn::ExprBinary {
                attrs: vec![],
                left: Box::new(leaf.clone()),
                op: syn::BinOp::Add(Default::default()),
                right: Box::new(bexpr),
            });
        }
        let mut f_bin: ItemFn = syn::parse_quote!(
            #[budget(heap = 0)]
            fn a() -> u8 {
                1u8
            }
        );
        f_bin.block.stmts = vec![Stmt::Expr(bexpr, None)];
        let mut file = syn::File {
            shebang: None,
            attrs: vec![],
            items: vec![Item::Fn(f_bin)],
        };
        let (_, e) = analyse(&mut file);
        assert_eq!(e[0]["code"], "R3002", "{e:?}");

        let mut ty: Type = syn::parse_quote!(u8);
        for _ in 0..200 {
            ty = Type::Reference(syn::TypeReference {
                and_token: Default::default(),
                lifetime: None,
                mutability: None,
                elem: Box::new(ty),
            });
        }
        let mut f_ty: ItemFn = syn::parse_quote!(
            #[budget(heap = 0)]
            fn a(_x: u8) {}
        );
        if let Some(syn::FnArg::Typed(arg)) = f_ty.sig.inputs.first_mut() {
            *arg.ty = ty;
        }
        let mut file = syn::File {
            shebang: None,
            attrs: vec![],
            items: vec![Item::Fn(f_ty)],
        };
        let (_, e) = analyse(&mut file);
        assert_eq!(e[0]["code"], "R3002", "{e:?}");

        let mut mod_item: Item = syn::parse_quote!(
            fn leaf() {}
        );
        for _ in 0..200 {
            mod_item = Item::Mod(syn::ItemMod {
                attrs: vec![],
                vis: syn::Visibility::Inherited,
                unsafety: None,
                mod_token: Default::default(),
                ident: syn::Ident::new("m", Span::call_site()),
                content: Some((Default::default(), vec![mod_item])),
                semi: None,
            });
        }
        let mut file = syn::File {
            shebang: None,
            attrs: vec![],
            items: vec![
                syn::parse_quote!(
                    #[budget(heap = 0)]
                    fn top() {}
                ),
                mod_item,
            ],
        };
        let (_, e) = analyse(&mut file);
        assert_eq!(e[0]["code"], "R3002", "{e:?}");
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
