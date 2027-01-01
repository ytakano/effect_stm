//! Emit typed attempt variables and borrow disjoint worker slices for scratch.
use super::*;
use stm_ir::containers::{Local, LocalLayout, LocalMethod, written_locals};

pub(super) fn value_types(code: &[Step]) -> Vec<Ty> {
    code.iter()
        .filter_map(|step| match step {
            Step::LocalInit { ty, .. } => Some(*ty),
            _ => None,
        })
        .collect()
}

pub(super) fn variable(index: usize) -> Ident {
    format_ident!("__value{index}")
}

pub(super) fn transfer(item: Ty, defs: &Definitions) -> TokenStream {
    match item.words(defs).expect("verified transfer width") - 1 {
        0 => TokenStream::new(),
        ticks => quote!(tx.ticks(#ticks)?;),
    }
}

pub(super) fn target(
    index: usize,
    field: Option<usize>,
    types: &[Ty],
    defs: &Definitions,
) -> (TokenStream, TokenStream) {
    let name = variable(index);
    // Only u32 loop carries may be declared outside the function prefix.
    let item = types.get(index).copied().unwrap_or(Ty::Value(Type::U32));
    let place = if let Some(field) = field {
        let Ty::Value(Type::Struct(id)) = item else {
            unreachable!("verified local projection")
        };
        let field = ident(&defs.structure(id).unwrap().fields[field].0);
        quote!(#name.#field)
    } else {
        quote!(#name)
    };
    let target = item
        .local_target(field, defs)
        .expect("verified local target");
    (place, transfer(target, defs))
}

// A nested choice shadows these bindings in its own block. Reserve both
// possible restorations before entering the left branch.
pub(super) fn snapshot(
    left: &[Step],
    right: &[Step],
    types: &[Ty],
    defs: &Definitions,
) -> (TokenStream, TokenStream) {
    let mut changed = written_locals(left);
    changed.extend(written_locals(right));
    let mut save = TokenStream::new();
    let mut restore = TokenStream::new();
    let mut words = 0;
    for index in changed {
        // A branch's own loop carries do not exist on entry.
        let Some(item) = types.get(index) else {
            continue;
        };
        let name = variable(index);
        let saved = format_ident!("__saved_value{index}");
        words += item.words(defs).expect("verified local width");
        save.extend(quote!(let #saved = #name;));
        restore.extend(quote!(#name = #saved;));
    }
    let ticks = 3 * words;
    let charge = (ticks != 0).then(|| quote!(tx.ticks(#ticks)?;));
    (quote!(#charge #save), restore)
}

// Define the backing array inside the generated module. Only its transaction
// submodules may borrow the words, even when a caller owns the context.
pub(super) fn context(rt: &TokenStream, words: usize) -> TokenStream {
    if words == 0 {
        return quote! {
            pub type Context<B, const R:__p::usize=READ_BOUND, const W:__p::usize=WRITE_BOUND>
                = __c::Context<B,R,W>;
        };
    }
    quote! {
        pub const LOCAL_WORDS: __p::usize = #words;
        pub struct Context<B: #rt::Backend, const R:__p::usize=READ_BOUND, const W:__p::usize=WRITE_BOUND> {
            __cx: __c::Context<B,R,W>,
            __words: [__p::u32; LOCAL_WORDS],
        }
        impl<B: #rt::Backend, const R:__p::usize, const W:__p::usize>
            #rt::__core::default::Default for Context<B,R,W>
        {
            fn default() -> Self { Self::new() }
        }
        impl<B: #rt::Backend, const R:__p::usize, const W:__p::usize> Context<B,R,W> {
            pub fn new() -> Self {
                Self { __cx: __c::Context::new(), __words: [0; LOCAL_WORDS] }
            }
            /// Snapshot specialization counters without observing the local storage.
            pub fn specialization_details(&self)
                -> #rt::__core::option::Option<#rt::spi::SpecializationDetails>
            {
                self.__cx.specialization_details()
            }
            pub fn take_counters(&mut self) -> #rt::__core::option::Option<#rt::Counters> {
                self.__cx.take_counters()
            }
            pub fn last_conflict_slot(&self) -> #rt::__core::option::Option<__p::usize> {
                self.__cx.last_conflict_slot()
            }
            #[doc(hidden)]
            pub fn scratch(&mut self) -> &mut B::Scratch<R,W> {
                self.__cx.scratch()
            }
        }
    }
}

pub(super) fn view(index: usize) -> Ident {
    format_ident!("__local{index}")
}

pub(super) fn declare(locals: &[Local]) -> TokenStream {
    let ticks = LocalLayout::checked(locals)
        .expect("verified local layout")
        .ticks;
    let init = locals.iter().enumerate().map(|(i, &local)| {
        let name = view(i);
        let words = local.words() as usize;
        let new = match local {
            Local::Queue(_) => quote!(__c::LocalQueue::new(__slice)),
            Local::Stack(_) | Local::Vec(_) => quote!(__c::LocalVec::new(__slice)),
            Local::Array(_) => quote!(__c::LocalArray::new(__slice)),
            Local::BitSet(n) => quote!(__c::LocalBitSet::new(__slice, #n)),
        };
        quote! {
            let (__slice, __words) = __words.split_at_mut(#words);
            #[allow(unused_mut, reason="a DSL local may only be queried")]
            let mut #name = #new?;
        }
    });
    quote! {
        tx.ticks(#ticks)?;
        #(#init)*
    }
}

pub(super) fn operation(index: usize, method: LocalMethod, operand: Option<usize>) -> TokenStream {
    let name = view(index);
    let arg = operand.map(reg);
    let method = match method {
        LocalMethod::PushBack => ident("push_back"),
        LocalMethod::PopFront => ident("pop_front"),
        LocalMethod::Push => ident("push"),
        LocalMethod::Pop => ident("pop"),
        LocalMethod::Get => ident("get"),
        LocalMethod::Len => ident("len"),
        LocalMethod::IsEmpty => ident("is_empty"),
        LocalMethod::Clear => ident("clear"),
        LocalMethod::Contains => ident("contains"),
        LocalMethod::Insert => ident("insert"),
        LocalMethod::Remove => ident("remove"),
    };
    quote!(#name.#method(#arg)?)
}

// Check successful early and final returns in a single place, after all
// mutable views have expired and before the attempt can commit.
pub(super) fn invoke(tx: &Transaction) -> TokenStream {
    let Some(Step::LocalDecl(locals)) = tx.code.get(tx.args.len()) else {
        return quote!(self.body(&mut tx));
    };
    let mut offset = 0usize;
    let mut checks = TokenStream::new();
    for local in locals {
        let end = offset + local.words() as usize;
        match local {
            Local::Queue(_) => {
                checks.extend(quote!(__c::LocalQueue::finish(&__words[#offset..#end])?;))
            }
            Local::Stack(_) => {
                checks.extend(quote!(__c::LocalVec::finish(&__words[#offset..#end])?;))
            }
            Local::Vec(_) | Local::Array(_) | Local::BitSet(_) => {}
        }
        offset = end;
    }
    let finish =
        (!checks.is_empty()).then(|| quote!(.and_then(|value| { #checks __r::Ok(value) })));
    quote!(self.body(&mut tx, __words) #finish)
}
