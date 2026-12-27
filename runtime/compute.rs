// Pointwise compute over two equally sized f32 slices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Auto,
    Cpu,
    Metal,
}

/// The only loads available to a lane are its own inputs.
#[derive(Clone, Copy, Debug)]
pub enum Expr<'a> {
    A,
    B,
    Add(&'a Self, &'a Self),
    Sub(&'a Self, &'a Self),
    Mul(&'a Self, &'a Self),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Length,
    Complexity,
    Unavailable,
    Capacity,
    Compile,
    Execution,
}

use self::Expr::*;

impl Expr<'_> {
    fn validate(self, remaining: &mut usize) -> Result<usize, Error> {
        *remaining = remaining.checked_sub(1).ok_or(Error::Complexity)?;
        match self {
            A | B => Ok(0),
            Add(l, r) | Sub(l, r) | Mul(l, r) => {
                Ok(1 + l.validate(remaining)? + r.validate(remaining)?)
            }
        }
    }

    fn eval(self, a: f32, b: f32) -> f32 {
        match self {
            A => a,
            B => b,
            Add(l, r) => l.eval(a, b) + r.eval(a, b),
            Sub(l, r) => l.eval(a, b) - r.eval(a, b),
            Mul(l, r) => l.eval(a, b) * r.eval(a, b),
        }
    }

    #[cfg(all(target_os = "macos", not(rum_safe)))]
    fn emit(self) -> String {
        match self {
            A => "a[i]".into(),
            B => "b[i]".into(),
            Add(l, r) => ::std::format!("({}+{})", l.emit(), r.emit()),
            Sub(l, r) => ::std::format!("({}-{})", l.emit(), r.emit()),
            Mul(l, r) => ::std::format!("({}*{})", l.emit(), r.emit()),
        }
    }
}

// A validated binary tree with at most 63 nodes has at most 31 operations.
// Assign each distinct ordered subexpression its own scratch row. Children
// always precede their parents, so rows are written exactly once per tile.
const MAX_OPS: usize = 31;
const TILE: usize = 64;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Add,
    Sub,
    Mul,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DagVal {
    A,
    B,
    Node(u8),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DagNode {
    op: Op,
    lhs: DagVal,
    rhs: DagVal,
}

fn schedule(expr: Expr<'_>) -> ([DagNode; MAX_OPS], usize) {
    let mut nodes = [DagNode {
        op: Op::Add,
        lhs: DagVal::A,
        rhs: DagVal::A,
    }; MAX_OPS];
    let mut len = 0usize;

    fn lower(expr: Expr<'_>, nodes: &mut [DagNode; MAX_OPS], len: &mut usize) -> DagVal {
        let (op, l, r) = match expr {
            A => return DagVal::A,
            B => return DagVal::B,
            Add(l, r) => (Op::Add, *l, *r),
            Sub(l, r) => (Op::Sub, *l, *r),
            Mul(l, r) => (Op::Mul, *l, *r),
        };
        let lhs = lower(l, nodes, len);
        let rhs = lower(r, nodes, len);
        let node = DagNode { op, lhs, rhs };
        for (idx, existing) in nodes[..*len].iter().enumerate() {
            if *existing == node {
                return DagVal::Node(idx as u8);
            }
        }
        let idx = *len;
        nodes[idx] = node;
        *len = idx + 1;
        DagVal::Node(idx as u8)
    }

    lower(expr, &mut nodes, &mut len);

    (nodes, len)
}

fn tiled(expr: Expr<'_>, a: &[f32], b: &[f32], dst: &mut [f32]) {
    let (nodes, len) = schedule(expr);
    let mut rows = [[0.0f32; TILE]; MAX_OPS];
    for ((x, y), out) in a.chunks(TILE).zip(b.chunks(TILE)).zip(dst.chunks_mut(TILE)) {
        let n = out.len();
        for (i, node) in nodes[..len].iter().enumerate() {
            let (previous, rest) = rows.split_at_mut(i);
            let read = |v| -> &[f32] {
                match v {
                    DagVal::A => x,
                    DagVal::B => y,
                    DagVal::Node(j) => &previous[j as usize][..n],
                }
            };
            let l = read(node.lhs);
            let r = read(node.rhs);
            let target = if i + 1 == len {
                &mut *out
            } else {
                &mut rest[0][..n]
            };
            let lanes = target.iter_mut().zip(l).zip(r);
            match node.op {
                Op::Add => {
                    for ((v, u), w) in lanes {
                        *v = u + w;
                    }
                }
                Op::Sub => {
                    for ((v, u), w) in lanes {
                        *v = u - w;
                    }
                }
                Op::Mul => {
                    for ((v, u), w) in lanes {
                        *v = u * w;
                    }
                }
            }
        }
    }
}

fn cpu(expr: Expr<'_>, a: &[f32], b: &[f32], dst: &mut [f32]) {
    fn map(a: &[f32], b: &[f32], dst: &mut [f32], f: impl Fn(f32, f32) -> f32) {
        for ((&x, &y), out) in a.iter().zip(b).zip(dst) {
            *out = f(x, y);
        }
    }
    match expr {
        A => dst.copy_from_slice(a),
        B => dst.copy_from_slice(b),
        Add(A, B) => map(a, b, dst, |x, y| x + y),
        Sub(A, B) => map(a, b, dst, |x, y| x - y),
        Mul(A, B) => map(a, b, dst, |x, y| x * y),
        _ if a.len() < 16 => map(a, b, dst, |x, y| expr.eval(x, y)),
        _ => tiled(expr, a, b, dst),
    }
}

/// Device bytes count only the three payload buffers. Queue, pipeline, driver,
/// and allocator overhead are deliberately excluded.
#[derive(Clone, Copy, Debug, Default)]
pub struct Config {
    /// Permit Auto to choose a GPU that may flush subnormal values to zero.
    /// Explicit Metal already opts into device arithmetic.
    pub allow_flush_to_zero: bool,
    pub max_device_bytes: Option<usize>,
    pub workgroup: Option<usize>,
}

/// Run on a scoped worker. Output remains exclusively borrowed until scope exit.
pub fn dispatch_async<'scope, 'env>(
    scope: &'scope ::std::thread::Scope<'scope, 'env>,
    target: Target,
    expr: Expr<'scope>,
    a: &'scope [f32],
    b: &'scope [f32],
    dst: &'scope mut [f32],
) -> ::std::thread::ScopedJoinHandle<'scope, Result<Target, Error>> {
    scope.spawn(move || dispatch(target, expr, a, b, dst))
}

/// Synchronous. Explicit Metal never falls back. Empty operations use Cpu.
pub fn dispatch(
    target: Target,
    expr: Expr<'_>,
    a: &[f32],
    b: &[f32],
    dst: &mut [f32],
) -> Result<Target, Error> {
    dispatch_with(Config::default(), target, expr, a, b, dst)
}

pub fn dispatch_with(
    config: Config,
    target: Target,
    expr: Expr<'_>,
    a: &[f32],
    b: &[f32],
    dst: &mut [f32],
) -> Result<Target, Error> {
    if a.len() != b.len() || a.len() != dst.len() {
        return Err(Error::Length);
    }
    let ops = expr.validate(&mut 63)?;
    // M1 Max measurements: ~0.08 ns per tiled CPU op, ~1 ms setup
    // and ~1.6 ns per lane on Metal. Count shared subexpressions once.
    let prefer_device = || {
        if ops <= 20 {
            return false;
        }
        let unique = schedule(expr).1;
        let work = unique.saturating_mul(a.len());
        let cost = 12_000_000usize.saturating_add(a.len().saturating_mul(20));
        work > cost
    };
    if !a.is_empty()
        && (target == Target::Metal
            || target == Target::Auto && config.allow_flush_to_zero && prefer_device())
    {
        let result = if a
            .len()
            .checked_mul(12)
            .is_none_or(|bytes| bytes > config.max_device_bytes.unwrap_or(usize::MAX))
            || config.workgroup == Some(0)
        {
            Err(Error::Capacity)
        } else {
            #[cfg(all(target_os = "macos", not(rum_safe)))]
            {
                metal::run(config.workgroup, expr, a, b, dst)
            }
            #[cfg(not(all(target_os = "macos", not(rum_safe))))]
            {
                Err(Error::Unavailable)
            }
        };
        match result {
            Ok(()) => return Ok(Target::Metal),
            Err(e) if target == Target::Metal => return Err(e),
            _ => {}
        }
    }
    cpu(expr, a, b, dst);
    Ok(Target::Cpu)
}

#[cfg(all(target_os = "macos", not(rum_safe)))]
#[allow(unsafe_code)]
mod metal {
    use super::{Error, Expr};
    use ::std::ffi::{c_char, c_void, CString};
    use ::std::ptr::{copy_nonoverlapping, null_mut};
    type Id = *mut c_void;
    #[link(name = "Metal", kind = "framework")]
    extern "C" {
        fn MTLCreateSystemDefaultDevice() -> Id;
    }
    #[link(name = "Foundation", kind = "framework")]
    extern "C" {}
    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Id;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> Id;
        fn objc_autoreleasePoolPop(token: Id);
    }
    // objc_msgSend must use each selector's exact non-variadic ABI.
    macro_rules! send {
        ($id:expr, $sel:literal, $ret:ty $(, $arg:expr => $ty:ty)*) => {{
            let call=::std::mem::transmute::<unsafe extern "C" fn(),unsafe extern "C" fn(Id,Id,$($ty),*)->$ret>(objc_msgSend);
            call($id,sel_registerName(::std::concat!($sel,"\0").as_ptr().cast()),$($arg),*)
        }}
    }
    struct Pool(Id);
    impl Drop for Pool {
        fn drop(&mut self) {
            unsafe { objc_autoreleasePoolPop(self.0) }
        }
    }
    struct Owned(Id);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe {
                send!(self.0, "release", ());
            }
        }
    }
    fn check(id: Id, error: Error) -> Result<Id, Error> {
        if id.is_null() {
            Err(error)
        } else {
            Ok(id)
        }
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size(usize, usize, usize);

    pub(super) fn run(
        workgroup: Option<usize>,
        expr: Expr<'_>,
        a: &[f32],
        b: &[f32],
        dst: &mut [f32],
    ) -> Result<(), Error> {
        use Error::*;
        let n = u32::try_from(a.len()).map_err(|_| Capacity)?;
        let bytes = ::std::mem::size_of_val(a);
        let source = CString::new(::std::format!(
            r#"
#include <metal_stdlib>
#pragma clang fp contract(off)
using namespace metal;
kernel void rum(device const float* a [[buffer(0)]],
                device const float* b [[buffer(1)]],
                device float* out [[buffer(2)]],
                constant uint& n [[buffer(3)]],
                uint i [[thread_position_in_grid]]) {{
    if(i<n) out[i]={};
}}"#,
            expr.emit()
        ))
        .map_err(|_| Compile)?;

        // All retained objects outlive completion. The three buffers are distinct,
        // each with exactly n floats. Only read the output after a successful wait.
        unsafe {
            let _pool = Pool(objc_autoreleasePoolPush());
            let dev = Owned(check(MTLCreateSystemDefaultDevice(), Unavailable)?);
            let limit = send!(dev.0, "maxBufferLength", usize);
            let free = send!(dev.0, "recommendedMaxWorkingSetSize", u64).saturating_sub(send!(
                dev.0,
                "currentAllocatedSize",
                usize
            )
                as u64);
            if bytes > limit || bytes.saturating_mul(3) as u64 > free {
                return Err(Capacity);
            }
            let string = objc_getClass(c"NSString".as_ptr());
            let src = check(
                send!(string,"stringWithUTF8String:",Id,source.as_ptr()=>*const c_char),
                Compile,
            )?;
            let name = check(
                send!(string,"stringWithUTF8String:",Id,c"rum".as_ptr()=>*const c_char),
                Compile,
            )?;
            let opts = Owned(check(
                send!(objc_getClass(c"MTLCompileOptions".as_ptr()), "new", Id),
                Compile,
            )?);
            send!(opts.0,"setFastMathEnabled:",(),0=>i8);
            let lib = Owned(check(
                send!(dev.0,"newLibraryWithSource:options:error:",Id,src=>Id,opts.0=>Id,null_mut()=>*mut Id),
                Compile,
            )?);
            let fun = Owned(check(
                send!(lib.0,"newFunctionWithName:",Id,name=>Id),
                Compile,
            )?);
            let pipeline = Owned(check(
                send!(dev.0,"newComputePipelineStateWithFunction:error:",Id,fun.0=>Id,null_mut()=>*mut Id),
                Compile,
            )?);
            let queue = Owned(check(send!(dev.0, "newCommandQueue", Id), Execution)?);
            let cmd = check(send!(queue.0, "commandBuffer", Id), Execution)?;
            let input = |x: &[f32]| {
                check(send!(dev.0,"newBufferWithBytes:length:options:",Id,x.as_ptr()=>*const f32,bytes=>usize,0=>usize),Capacity).map(Owned)
            };
            let left = input(a)?;
            let right = input(b)?;
            let output = Owned(check(
                send!(dev.0,"newBufferWithLength:options:",Id,bytes=>usize,0=>usize),
                Capacity,
            )?);
            let width =
                workgroup.unwrap_or_else(|| send!(pipeline.0, "threadExecutionWidth", usize));
            if width == 0 || width > send!(pipeline.0, "maxTotalThreadsPerThreadgroup", usize) {
                return Err(Capacity);
            }
            let enc = check(send!(cmd, "computeCommandEncoder", Id), Execution)?;
            send!(enc,"setComputePipelineState:",(),pipeline.0=>Id);
            for (i, buffer) in [left.0, right.0, output.0].into_iter().enumerate() {
                send!(enc,"setBuffer:offset:atIndex:",(),buffer=>Id,0=>usize,i=>usize);
            }
            send!(enc,"setBytes:length:atIndex:",(),&n=>*const u32,4=>usize,3=>usize);
            send!(enc,"dispatchThreadgroups:threadsPerThreadgroup:",(),Size(a.len().div_ceil(width),1,1)=>Size,Size(width,1,1)=>Size);
            send!(enc, "endEncoding", ());
            send!(cmd, "commit", ());
            send!(cmd, "waitUntilCompleted", ());
            if send!(cmd, "status", usize) != 4 {
                return Err(Execution);
            }
            let data = check(send!(output.0, "contents", Id), Execution)?;
            copy_nonoverlapping(data.cast::<f32>(), dst.as_mut_ptr(), dst.len());
        }
        Ok(())
    }
}
