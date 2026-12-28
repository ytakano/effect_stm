//! Lower verified repetitions to Rust loops with statically allocated locals.
use super::{argument, expression, literal, prefetch, revisit, rust_type, value};
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use std::collections::BTreeSet;
use stm_ir::repeat::{Allocation, Repeat, Step};
use stm_ir::{Expression, Type, Value, VerifiedProgram};

fn helper_name(id: usize) -> Ident {
    format_ident!("_repeat_helper{id}")
}

fn called_helpers(steps: &[Step], used: &mut BTreeSet<usize>) {
    for step in steps {
        match step {
            Step::Call { helper, .. } => {
                used.insert(*helper);
            }
            Step::Repeat { body, .. } => called_helpers(&body.steps, used),
            _ => {}
        }
    }
}

// Local functions cannot capture the transaction or any enclosing generic.
// Only the same attempt's budget and the verified scalar arguments cross a call.
pub(super) fn helpers(program: &VerifiedProgram) -> TokenStream {
    let mut used = BTreeSet::new();
    for body in &program.repeats().bodies {
        called_helpers(&body.steps, &mut used);
    }
    used.into_iter()
        .map(|id| {
            let helper = &program.repeats().helpers[id];
            let name = helper_name(id);
            let params = (0..helper.arity()).map(argument);
            let frame = Frame {
                program,
                allocation: helper.allocation(),
                depth: 0,
                cursor: None,
                inputs: params.clone().map(|arg| quote!(#arg)).collect(),
            };
            let locals = frame.locals();
            let steps = frame.steps(helper.steps(), &mut revisit::Reads::default());
            let result = frame.operand(helper.result());
            let lint = (helper.arity() >= 7).then(|| quote!(#[allow(clippy::too_many_arguments)]));
            quote! {
                #lint
                #[inline]
                fn #name<const METERED: primitive::bool>(
                    state: &mut AttemptState, #(#params: primitive::u32,)*
                ) -> Result<primitive::u32, Fault> {
                    #locals
                    #steps
                    Ok(#result)
                }
            }
        })
        .collect()
}

#[derive(Default)]
pub(super) struct Hints<'a> {
    pub(super) cursor: Option<&'a Ident>,
    pub(super) prefetch: Option<prefetch::Plan>,
}

pub(super) fn emit(
    program: &VerifiedProgram,
    id: usize,
    reads: &mut revisit::Reads,
    hints: Hints<'_>,
) -> TokenStream {
    loop_expression(
        program,
        &program.repeats().bodies[id],
        program.allocation(id),
        0,
        reads,
        hints,
        |v| value(program, v),
    )
}

fn loop_expression(
    program: &VerifiedProgram,
    body: &Repeat,
    allocation: &Allocation,
    depth: usize,
    reads: &mut revisit::Reads,
    hints: Hints<'_>,
    outer: impl Fn(Value) -> TokenStream,
) -> TokenStream {
    let index = format_ident!("_index{depth}");
    let carry = format_ident!("_carry{depth}");
    let initial = outer(body.initial);
    let limit = body.limit;
    let (check, count) = match body.count {
        None => (TokenStream::new(), quote!(#limit)),
        Some(count) => {
            let count = outer(count);
            let check = quote! {
                if METERED { state.charge()?; }
                let _count: primitive::u32 = #count;
                if _count > #limit { return Err(BodyExit::Failure(Fault::OutOfBounds)); }
            };
            (check, quote!(_count))
        }
    };

    let (prefetch, extend) = hints
        .prefetch
        .map(|plan| plan.emit(body, &count, &index))
        .unwrap_or_default();
    // Captures name stable outer operands directly. Distinct names at each
    // depth keep parent locals visible until the nested RHS completes.
    let mut inputs = vec![quote!(#index), quote!(#carry)];
    inputs.extend(body.captures.iter().copied().map(outer));
    let frame = Frame {
        program,
        allocation,
        depth,
        cursor: hints.cursor,
        inputs,
    };
    let locals = frame.locals();
    let steps = reads.in_repeat(body, |local| frame.steps(&body.steps, local));
    let update = (body.next != Value::Scalar(1)).then(|| {
        let next = frame.operand(body.next);
        quote!(#carry = #next;)
    });
    let mutable = update.is_some().then(|| quote!(mut));
    quote!({
        #check
        #prefetch
        let #mutable #carry: primitive::u32 = #initial;
        #locals
        for #index in 0u32..#count {
            #extend
            #steps
            #update
        }
        #carry
    })
}

struct Frame<'a> {
    program: &'a VerifiedProgram,
    allocation: &'a Allocation,
    depth: usize,
    cursor: Option<&'a Ident>,
    inputs: Vec<TokenStream>,
}

impl Frame<'_> {
    fn slot(&self, slot: usize) -> Ident {
        format_ident!("_slot{}_{}", self.depth, slot)
    }

    fn register(&self, reg: usize) -> Ident {
        self.slot(self.allocation.slot(reg))
    }

    fn operand(&self, value: Value) -> TokenStream {
        match value {
            Value::Scalar(i) => self.inputs[i].clone(),
            Value::Register(r) => {
                let reg = self.register(r);
                quote!(#reg)
            }
            value => literal(value, quote!(primitive)),
        }
    }

    fn locals(&self) -> TokenStream {
        self.allocation
            .types()
            .iter()
            .enumerate()
            .map(|(i, &ty)| {
                let slot = self.slot(i);
                let ty = rust_type(self.program, ty);
                quote!(let mut #slot: #ty;)
            })
            .collect()
    }

    fn rhs(&self, expr: Expression, ty: Type, revisit: bool, save_position: bool) -> TokenStream {
        let operand = |v| self.operand(v);
        match expr {
            // Local slots can only address u32 arrays, never node references.
            Expression::ReadAt(r) => {
                let reg = self.register(r);
                if let Some(cursor) = self.cursor {
                    if save_position {
                        quote!(Attempt::read_revisit_at(_tx, #reg, &mut #cursor, &mut _last_read)?)
                    } else {
                        quote!(Attempt::read_revisit_next(_tx, #reg, &mut #cursor)?)
                    }
                } else {
                    revisit::read(revisit, quote!(#reg))
                }
            }
            // A reused destination can be either operand. Use the primitive
            // operations directly without rewriting or reordering operands.
            Expression::BitAnd(a, b) | Expression::BitOr(a, b) | Expression::BitXor(a, b) => {
                let op = match expr {
                    Expression::BitAnd(..) => quote!(__ops::BitAnd::bitand),
                    Expression::BitOr(..) => quote!(__ops::BitOr::bitor),
                    _ => quote!(__ops::BitXor::bitxor),
                };
                let (a, b) = (operand(a), operand(b));
                quote!(#op(#a, #b))
            }
            _ => expression(
                self.program,
                expr,
                ty,
                &rust_type(self.program, ty),
                operand,
                revisit,
            ),
        }
    }

    fn steps(&self, steps: &[Step], reads: &mut revisit::Reads) -> TokenStream {
        let mut code = TokenStream::new();
        // Only a paired second pass with a later array write needs a position.
        // The next prediction can be far ahead of the actual read on duplicates.
        let last_write = self.cursor.and_then(|_| {
            steps
                .iter()
                .rposition(|step| matches!(step, Step::WriteAt(..)))
        });
        let mut has_position = false;
        for (index, step) in steps.iter().enumerate() {
            // Calls and nested loops charge only inside the callee or loop.
            if !matches!(step, Step::Call { .. } | Step::Repeat { .. }) {
                code.extend(quote!(if METERED {
                    state.charge()?;
                }));
            }
            code.extend(match step {
                Step::Let(dst, expr) => {
                    let slot = self.allocation.slot(*dst);
                    let dest = self.slot(slot);
                    let revisit = reads.record(*dst, *expr);
                    let save_position = matches!(expr, Expression::ReadAt(_))
                        && last_write.is_some_and(|end| index < end);
                    let init = (save_position && !has_position)
                        .then(|| quote!(let mut _last_read = primitive::usize::MAX;));
                    has_position |= save_position;
                    let rhs =
                        self.rhs(*expr, self.allocation.types()[slot], revisit, save_position);
                    quote!(#init #dest = #rhs;)
                }
                Step::Call { dst, helper, args } => {
                    let dest = self.register(*dst);
                    let name = helper_name(*helper);
                    let args = args.iter().map(|&v| self.operand(v));
                    quote!(#dest = #name::<{ METERED }>(state, #(#args,)*)?;)
                }
                Step::Write(i, v) => {
                    let (arg, v) = (argument(*i), self.operand(*v));
                    quote!(Attempt::write(_tx, self.#arg, #v)?;)
                }
                Step::WriteAt(r, v) => {
                    let (slot, v) = (self.register(*r), self.operand(*v));
                    if has_position {
                        quote!(Attempt::write_revisit(_tx, #slot, #v, _last_read)?;)
                    } else {
                        quote!(Attempt::write(_tx, #slot, #v)?;)
                    }
                }
                Step::BreakIf(condition) => {
                    let test = self.operand(*condition);
                    quote!(if #test { break; })
                }
                Step::Repeat { dst, body } => {
                    let dest = self.register(*dst);
                    let nested = loop_expression(
                        self.program,
                        body,
                        self.allocation.nested(*dst),
                        self.depth + 1,
                        reads,
                        Hints::default(),
                        |v| self.operand(v),
                    );
                    quote!(#dest = #nested;)
                }
            });
        }
        code
    }
}
