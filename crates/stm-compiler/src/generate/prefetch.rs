//! Describe an initial array scan without evaluating any user code early.
use super::{READ_PREFIX, argument};
use proc_macro2::{Ident, TokenStream};
use quote::quote;
use stm_ir::{
    Argument, Expression, Instruction, Type, Value, VerifiedProgram,
    repeat::{Repeat, Step},
};

pub(super) struct Plan {
    lanes: Vec<TokenStream>,
    first_batch: Option<u32>,
}

impl Plan {
    // Return the setup after the count check and the optional per-iteration
    // hook. Keep the lane array outside the loop, including for short tails.
    pub(super) fn emit(
        self,
        body: &Repeat,
        count: &TokenStream,
        index: &Ident,
    ) -> (TokenStream, TokenStream) {
        let lanes = self.lanes;
        // Test the word threshold without multiplying the dynamic count.
        let threshold = u32::from(lanes.len() == 1);
        let enough = body.count.is_some().then(|| quote!(&& #count > #threshold));
        let enabled = quote!(B::PREFETCH_LOOPS && !METERED #enough);
        let Some(batch) = self.first_batch else {
            let setup = quote! {
                if #enabled {
                    Attempt::prefetch_loop(_tx, 0u32..#count, &[#(#lanes),*]);
                }
            };
            return (setup, TokenStream::new());
        };
        let setup = quote! {
            let _prefetch = #enabled;
            let _lanes: &[_] = if _prefetch { &[#(#lanes),*] } else { &[] };
            let mut _prefetch_end = 0u32;
        };
        // At zero prepare one batch. Each subsequent boundary doubles the
        // covered prefix, but only when execution actually reaches it.
        let extend = quote! {
            if _prefetch && #index == _prefetch_end {
                let _width = __cmp::max(#index, #batch);
                _prefetch_end = __cmp::min(#count, #index.saturating_add(_width));
                Attempt::prefetch_loop(_tx, #index.._prefetch_end, _lanes);
            }
        };
        (setup, extend)
    }
}

#[derive(Clone, Copy)]
enum Origin {
    Direct { start: u32, stride: u32 },
    Indirect { source: usize, mask: u32 },
    Slot(usize, Value),
    Unknown,
}

// Use SSA values, not their reused physical locations. Only track constant
// offsets and scales of the induction variable and masks of a direct read.
fn arithmetic(expr: Expression, operand: impl Fn(Value) -> Origin) -> Option<Origin> {
    use Expression::*;
    use Origin::*;
    use Value::Constant;
    match expr {
        CheckedAdd(v, Constant(k)) | CheckedAdd(Constant(k), v) => {
            let Direct { start, stride } = operand(v) else {
                return None;
            };
            Some(Direct {
                start: start.checked_add(k)?,
                stride,
            })
        }
        CheckedMul(v, Constant(k)) | CheckedMul(Constant(k), v) if k != 0 => {
            let Direct { start, stride } = operand(v) else {
                return None;
            };
            Some(Direct {
                start: start.checked_mul(k)?,
                stride: stride.checked_mul(k)?,
            })
        }
        BitAnd(v, Constant(k)) | BitAnd(Constant(k), v) => {
            let Indirect { source, mask } = operand(v) else {
                return None;
            };
            Some(Indirect {
                source,
                mask: mask & k,
            })
        }
        _ => None,
    }
}

pub(super) fn first_loop(program: &VerifiedProgram, runtime: &TokenStream) -> Option<Plan> {
    let body = program.repeats().bodies.first()?;
    // A previous access or branch would make the initial read prefix unknown.
    for op in program.instructions() {
        match op {
            Instruction::Repeat { .. } => break,
            Instruction::Let(
                _,
                Expression::Read(_)
                | Expression::ReadAt(_)
                | Expression::Alloc(_)
                | Expression::Field(..)
                | Expression::NodeValue(..),
            ) => return None,
            Instruction::Let(..) => {}
            _ => return None,
        }
    }

    use Origin::*;
    let mut origins = vec![Unknown; body.steps.len()];
    let mut lanes = Vec::new();
    let mut saw_break = false;
    for step in &body.steps {
        let (dst, expr) = match *step {
            Step::Let(dst, expr) => (dst, expr),
            Step::BreakIf(_) => {
                saw_break = true;
                continue;
            }
            Step::Call { .. } => continue, // Verified pure and left unknown.
            Step::Repeat { .. } | Step::Write(..) | Step::WriteAt(..) => return None,
        };
        let operand = |v| match v {
            Value::Scalar(0) => Direct {
                start: 0,
                stride: 1,
            },
            Value::Register(r) => origins[r],
            _ => Unknown,
        };
        origins[dst] = match expr {
            Expression::Read(_) => return None,
            Expression::Resolve(arg, index) => Slot(arg, index),
            Expression::ReadAt(reg) => {
                if saw_break || lanes.len() == READ_PREFIX {
                    return None;
                }
                let Slot(arg, index) = origins[reg] else {
                    return None;
                };
                let Argument::Array(len, Type::U32) = program.arguments()[arg] else {
                    return None;
                };
                let base = argument(arg);
                let len = len as usize;
                let common = quote!(base: self.#base, len: #len);
                match operand(index) {
                    Direct { start, stride } => {
                        let source = lanes.len();
                        lanes.push(quote!(#runtime::spi::LoopRead::Direct {
                            #common, start: #start, stride: #stride
                        }));
                        Indirect {
                            source,
                            mask: u32::MAX,
                        }
                    }
                    Indirect { source, mask } => {
                        lanes.push(quote!(#runtime::spi::LoopRead::Indirect {
                            #common, source: #source, mask: #mask
                        }));
                        Unknown
                    }
                    _ => return None,
                }
            }
            _ => arithmetic(expr, operand).unwrap_or(Unknown),
        };
    }
    let max_count = match body.count {
        Some(Value::Constant(n)) => n.min(body.limit),
        _ => body.limit,
    };
    if lanes.is_empty() || max_count <= u32::from(lanes.len() == 1) {
        return None;
    }
    let batch = (READ_PREFIX / lanes.len()) as u32;
    let first_batch = (saw_break && max_count > batch).then_some(batch);
    Some(Plan { lanes, first_batch })
}
