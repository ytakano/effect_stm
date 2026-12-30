//! Bind shape-specific segmented transactions to an external owner.
use super::{Module, argument, body, bounds, distinct, policy_type, rust_type};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use stm_ir::{Argument, Type, VerifiedProgram};

pub(super) fn transaction(
    program: &VerifiedProgram,
    pool: Argument,
    index: usize,
    variants: &[Module],
    runtime: &TokenStream,
) -> TokenStream {
    let owner = quote!(#runtime::PoolOwner);
    let mut checks = TokenStream::new();
    let mut check_pool = TokenStream::new();
    let mut fields = TokenStream::new();
    let mut params = TokenStream::new();
    let mut bindings = TokenStream::new();
    for (i, kind) in program.arguments().iter().enumerate() {
        let arg = argument(i);
        let kind = match kind {
            Argument::SegmentedPool(..) => {
                let worker = format_ident!("_worker{i}");
                params.extend(quote!(#arg:super::SegHandle<'s,O,O::Pool>,));
                fields.extend(quote!(#arg: primitive::usize, #worker: primitive::usize,));
                check_pool.extend(quote! {
                    if !#runtime::__core::ptr::eq(#arg.owner,db) {
                        return Err(Error::ForeignStore);
                    }
                    let lists:primitive::usize=#runtime::__core::convert::TryFrom::try_from(
                        <O::Pool as #runtime::segmented::PoolShape>::LISTS
                    ).map_err(|_|Error::OutOfBounds)?;
                    let #worker=#arg.slot.checked_rem(lists).ok_or(Error::OutOfBounds)?;
                    let #arg=db.header_base();
                    let layout = <O::Pool as selected::Shape>::LAYOUT.ok_or(Error::OutOfBounds)?;
                    #arg.checked_add(layout.minimum_words()).ok_or(Error::OutOfBounds)?;
                });
                bindings.extend(quote!(#arg,#worker,));
                continue;
            }
            Argument::Var(ty) => {
                let ty = rust_type(program, *ty);
                quote!(super::SegVar<#ty>)
            }
            Argument::Array(n, ty) => {
                let ty = rust_type(program, *ty);
                let n = *n as usize;
                quote!(super::SegArray<#n,#ty>)
            }
            Argument::Scalar | Argument::Typed(_) => {
                let ty = rust_type(program, kind.value_type().unwrap());
                fields.extend(quote!(#arg: #ty,));
                params.extend(quote!(#arg: #ty,));
                bindings.extend(quote!(#arg,));
                continue;
            }
            _ => unreachable!("one segmented reservation"),
        };
        params.extend(quote!(#arg:super::SegHandle<'s,O,#kind>,));
        fields.extend(quote!(#arg:primitive::usize,));
        checks.extend(quote! {
            if !#runtime::__core::ptr::eq(#arg.owner,db) {
                return Err(Error::ForeignStore);
            }
            let #arg=#arg.slot;
        });
        bindings.extend(quote!(#arg,));
    }
    let constants = bounds(program);
    let implementations =
        distinct(program, index, variants).map(|p| specialization(p, pool, runtime));
    let args = (0..program.arguments().len()).map(argument);
    let bind_lint =
        (program.arguments().len() >= 7).then(|| quote!(#[allow(clippy::too_many_arguments)]));
    quote! {
        use #runtime::{SegmentedError,SegmentedReport,spi::BeginError,segmented::header};
        use #runtime::__core::option::Option;
        #constants
        pub struct Bounds<M>(#runtime::__core::marker::PhantomData<M>);
        pub(super) mod selected {
            pub trait Shape: #runtime::segmented::PoolShape {
                const LAYOUT: #runtime::__core::option::Option<#runtime::segmented::Layout>;
            }
        }
        pub struct Call<'s,O:#owner,P=<O as #owner>::Pool,H=#runtime::NoWait> {
            _shape: #runtime::__core::marker::PhantomData<P>,
            db: &'s O,
            watch:H,
            #fields
        }

        #bind_lint
        pub fn bind<'s,O:#owner>(db:&'s super::Segmented<O,impl #runtime::__core::marker::Sized>,#params) -> Result<Call<'s,O>,Error> where O::Pool: selected::Shape {
            bind_owner(&db.owner,#(#args),*)
        }

        #bind_lint
        pub(super) fn bind_owner<'s,O:#owner>(db:&'s O,#params) -> Result<Call<'s,O>,Error> where O::Pool: selected::Shape {
            #checks
            #check_pool
            Ok(Call { db, watch:#runtime::NoWait, _shape:#runtime::__core::marker::PhantomData, #bindings })
        }

        #bind_lint
        pub fn bind_wait<'s,O:#owner,const Q:primitive::usize,T:#runtime::spi::WaitPort<{Q}>>(
            db:&'s super::SegNodes<O,impl #runtime::__core::marker::Sized,#runtime::WaitRegistry<T,{Q}>>, #params
        ) -> Result<Call<'s,O,O::Pool,&'s #runtime::WaitRegistry<T,{Q}>>,Error> where O::Pool:selected::Shape {
            let watch=&db.watch;
            let db=&db.owner;
            #checks
            #check_pool
            Ok(Call { db, watch, _shape:#runtime::__core::marker::PhantomData, #bindings })
        }

        #(#implementations)*
    }
}

fn specialization(program: &VerifiedProgram, pool: Argument, runtime: &TokenStream) -> TokenStream {
    let policy = policy_type(program, runtime);
    let constants = bounds(program);
    let Argument::SegmentedPool(s, l, record) = pool else {
        unreachable!()
    };
    let s = s as usize;
    let ty = rust_type(
        program,
        record.map_or(Type::U32, |id| program.values().node_type(id).unwrap()),
    );
    let shape = quote!(#runtime::SegmentedPool<#s,#l,#policy,#ty>);
    let owner = quote!(#runtime::PoolOwner<Pool=#shape>);
    let k = program.longest_path() as u32;
    let result = rust_type(program, program.result_type());
    let body = body(program);
    let cx = quote!(super::Context<O::Backend, {R}, {W}>);
    let report = quote!(SegmentedReport<#result>);
    let attempt = quote!(O::Tx<'t, { R }, { W }>);

    let poll = super::poll_method(
        runtime,
        cx.clone(),
        report.clone(),
        attempt,
        None,
        quote!(self.watch),
    );
    let cells = pool.pool_layout(program.values()).unwrap().cells as usize;
    let base = argument(
        program
            .arguments()
            .iter()
            .position(|a| a.is_segmented())
            .unwrap(),
    );
    let observer = quote!(#runtime::retry::SegmentWatch::<O,{R},{W}>);
    let commit = if program.effects().write_bound() == 0 {
        quote!(commit_read_only)
    } else {
        quote!(commit)
    };
    let watch = quote!(where H: #runtime::retry::SegmentWatch<O,{R},{W}>);
    let run = quote! {
        if #runtime::retry::Admission::closed(&self.watch) {
            return SegmentedReport{result:Err(SegmentedError::Stm(Error::WouldBlock)),attempts:0,conflicts:0};
        }
        self.request(cx,policy).report
    };
    quote! {
        impl selected::Shape for #shape {
            const LAYOUT: Option<#runtime::segmented::Layout> =
                #runtime::segmented::Layout::new(<#policy as #runtime::SegmentedPolicy>::POLICY,#s,#l,#cells);
        }
        impl Bounds<#policy> { #constants }
        impl<'s,O:#owner+'static,const __Q:primitive::usize,__Port:#runtime::spi::WaitPort<{__Q}>>
            Call<'s,O,#shape,&'s #runtime::WaitRegistry<__Port,{__Q}>> {
            #poll
        }
        impl<O:#owner,H> Call<'_,O,#shape,H> {
            pub fn run<const R:primitive::usize,const W:primitive::usize>(
                self,cx:&mut #cx,policy:Policy,
            ) -> #report #watch {
                #run
            }

            fn request<const R:primitive::usize,const W:primitive::usize>(
                &self,cx:&mut #cx,policy:Policy,
            ) -> #runtime::retry::Request<#report, <H as #runtime::retry::Admission>::Dependency> #watch {
                if policy.instruction_budget() >= #k {
                    self.run_inner::<false,{R},{W}>(cx,policy)
                } else {
                    self.run_inner::<true,{R},{W}>(cx,policy)
                }
            }

            fn run_inner<const METERED:primitive::bool,const R:primitive::usize,const W:primitive::usize>(
                &self,cx:&mut #cx,policy:Policy,
            ) -> #runtime::retry::Request<#report, <H as #runtime::retry::Admission>::Dependency> #watch {
                let _owner = self.db.owner_id();
                let mut state = policy.start();
                loop {
                    let mut terminal = Option::None;
                    let mut retry = Option::None;
                    let outcome = match self.db.begin(&mut cx.scratch) {
                        Err(BeginError::Fault(fault)) => Err(fault),
                        Err(BeginError::Poisoned) => {
                            terminal = Option::Some(SegmentedError::Poisoned);
                            Err(Fault::WouldBlock)
                        }
                        Ok(mut tx) => {
                            let before=#observer::reads(&self.watch,&tx);
                            match self.body::<{METERED}>(&mut tx,&mut state,&mut terminal,_owner) {
                                Ok(value) => #observer::#commit(&self.watch,tx).map(|()| value),
                                Err(exit) => {
                                    if let BodyExit::Retry=exit {
                                        retry=Option::Some(#observer::dependency(&self.watch,&tx,before));
                                    }
                                    Attempt::abort(tx);
                                    Err(exit.into_error(Fault::WouldBlock))
                                }
                            }
                        }
                    };
                    match state.finish_segmented(outcome,terminal) {
                        ControlFlow::Break(report) => return #runtime::retry::Request{report,retry},
                        ControlFlow::Continue(next) => state = next,
                    }
                }
            }

            #[inline]
            fn body<const METERED:primitive::bool>(
                &self, _tx:&mut impl Attempt, state:&mut AttemptState, _terminal:&mut Option<SegmentedError>, _owner:primitive::usize
            ) -> Result<#result,BodyExit<Fault>> {
                let _layout = <#shape as selected::Shape>::LAYOUT.ok_or(Fault::OutOfBounds)?;
                let _prefix = self.#base.checked_add(_layout.header_words()).ok_or(Fault::OutOfBounds)?;
                let mut _initial_free = Option::<primitive::u32>::None;
                #body
            }
        }
        impl<'s,O:#owner + #runtime::segmented::Grow,
            const R:primitive::usize,const W:primitive::usize,
            const MR:primitive::usize,const MW:primitive::usize>
            #runtime::segmented::GrowthCall<#cx,MR,MW> for Call<'s,O,#shape>
        {
            type Manager = O::Manager<MR,MW>;
            type Output = O::Output<'s,SegmentedReport<#result>>;
            fn submit(self,cx:&mut #cx,policy:Policy,manager:&mut Self::Manager,
                growth:#runtime::segmented::GrowthPolicy)->Self::Output{
                self.db.grow::<_,MR,MW>(||self.request(cx,policy).report,manager,growth)
            }
        }
        impl<'s,O:#owner + 'static,const __Q:primitive::usize,__Port:#runtime::spi::WaitPort<{__Q}>,
            const R:primitive::usize,const W:primitive::usize,
            const MR:primitive::usize,const MW:primitive::usize>
            #runtime::segmented::GrowthCall<#cx,MR,MW>
            for Call<'s,O,#shape,&'s #runtime::WaitRegistry<__Port,{__Q}>>
        where O:#runtime::segmented::WaitGrow<#runtime::WaitRegistry<__Port,{__Q}>>,
            for<'t> O::Tx<'t,{R},{W}>:#runtime::AttemptLog
        {
            type Manager = O::Manager<MR,MW>;
            type Output = O::Output<'s,SegmentedReport<#result>>;
            fn submit(self,cx:&mut #cx,policy:Policy,manager:&mut Self::Manager,
                growth:#runtime::segmented::GrowthPolicy)->Self::Output{
                self.db.wait_grow::<_,MR,MW>(self.watch,||{ #run },manager,growth)
            }
        }
    }
}
