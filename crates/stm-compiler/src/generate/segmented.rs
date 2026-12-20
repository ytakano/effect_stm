//! Bind shape-specific segmented transactions to an external owner.
use super::{argument, body, bounds, rust_type};
use proc_macro2::TokenStream;
use quote::quote;
use stm_ir::{Argument, Type, VerifiedProgram};

pub(super) fn transaction(
    program: &VerifiedProgram,
    pool: Argument,
    runtime: &TokenStream,
) -> TokenStream {
    let Argument::SegmentedPool(s, l, d, record) = pool else {
        unreachable!()
    };
    let s = s as usize;
    let ty = rust_type(program, record.map_or(Type::U32, Type::Struct));
    let shape = quote!(#runtime::SegmentedPool<#s,#l,#d,#runtime::FreeList,#ty>);
    let owner = quote!(#runtime::PoolOwner<Pool=#shape>);
    let mut fields = TokenStream::new();
    let mut params = TokenStream::new();
    let mut bindings = TokenStream::new();
    for (i, kind) in program.arguments().iter().enumerate() {
        let arg = argument(i);
        let kind = match kind {
            Argument::SegmentedPool(..) => shape.clone(),
            Argument::Cell => quote!(#runtime::segmented::Cell),
            Argument::Array(n) => quote!(#runtime::segmented::Array<#n>),
            Argument::Arena(n, d) => quote!(#runtime::segmented::Arena<#n,#d>),
            Argument::Scalar | Argument::Typed(_) => {
                let ty = rust_type(program, kind.value_type().unwrap());
                fields.extend(quote!(#arg: #ty,));
                params.extend(quote!(#arg: #ty,));
                bindings.extend(quote!(#arg,));
                continue;
            }
            _ => unreachable!("one segmented reservation"),
        };
        params.extend(quote!(#arg:#runtime::segmented::Handle<'s,O,#kind>,));
        fields.extend(quote!(#arg:primitive::usize,));
        bindings.extend(quote!(#arg:#arg.bind(db)?,));
    }
    let constants = bounds(program);
    let k = program.longest_path() as u32;
    let result = rust_type(program, program.result_type());
    let body = body(program);
    let cx = quote!(super::Context<O::Backend, {R}, {W}>);
    let bind_lint =
        (program.arguments().len() >= 7).then(|| quote!(#[allow(clippy::too_many_arguments)]));
    quote! {
        use #runtime::{SegmentedError,SegmentedReport,spi::BeginError,segmented::header};
        use #runtime::__core::option::Option;
        #constants
        pub struct Bounds<M>(#runtime::__core::marker::PhantomData<M>);
        impl Bounds<#runtime::FreeList> { #constants }
        pub struct Call<'s,O:#owner> {
            db: &'s O,
            _owner: primitive::usize,
            #fields
        }

        #bind_lint
        pub fn bind<'s,O:#owner>(db:&'s O,#params) -> Result<Call<'s,O>,Error> {
            Ok(Call { db, _owner:db.owner_id(), #bindings })
        }

        impl<O:#owner> Call<'_,O> {
            pub fn run<const R:primitive::usize,const W:primitive::usize>(
                self,cx:&mut #cx,policy:Policy,
            ) -> SegmentedReport<#result> {
                if policy.instruction_budget() >= #k {
                    self.run_inner::<false,{R},{W}>(cx,policy)
                } else {
                    self.run_inner::<true,{R},{W}>(cx,policy)
                }
            }

            fn run_inner<const METERED:primitive::bool,const R:primitive::usize,const W:primitive::usize>(
                self,cx:&mut #cx,policy:Policy,
            ) -> SegmentedReport<#result> {
                let mut state = policy.start();
                loop {
                    let mut terminal = Option::None;
                    let outcome = match self.db.begin(&mut cx.scratch) {
                        Err(BeginError::Fault(fault)) => Err(fault),
                        Err(BeginError::Poisoned) => {
                            terminal = Option::Some(SegmentedError::Poisoned);
                            Err(Fault::WouldBlock)
                        }
                        Ok(mut tx) => match self.body::<{METERED}>(&mut tx,&mut state,&mut terminal) {
                            Ok(value) => Attempt::commit(tx).map(|()| value),
                            Err(fault) => {
                                Attempt::abort(tx);
                                Err(fault)
                            }
                        }
                    };
                    match state.finish_segmented(outcome,terminal) {
                        ControlFlow::Break(report) => return report,
                        ControlFlow::Continue(next) => state = next,
                    }
                }
            }

            #[inline]
            fn body<const METERED:primitive::bool>(
                &self, _tx:&mut impl Attempt, state:&mut AttemptState, _terminal:&mut Option<SegmentedError>
            ) -> Result<#result,Fault> {
                let mut _initial_free = Option::<primitive::u32>::None;
                #body
            }
        }
    }
}
