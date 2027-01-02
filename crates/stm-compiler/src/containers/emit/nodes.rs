//! Fixed shared pools occupy disjoint ranges in the prefix. A reference
//! becomes a word only after verification has bound it to one such range.
use super::*;

pub(super) fn record(i: usize, defs: &Definitions, rt: &TokenStream) -> TokenStream {
    let name = ident(defs[i].name());
    let fields = &defs.structure(i).unwrap().fields;
    let members = fields.iter().map(|(name, t)| {
        let field = ident(name);
        let ty = ty(Ty::Value(*t), defs);
        quote!(#field: #ty)
    });
    let width = fields.iter().map(|(_, t)| scalar_words(*t) as usize).sum();
    let methods = codec_methods(i, defs, width);
    quote! {
        #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone)]
        struct #name { #(#members,)* }
        impl __c::Codec for #name {
            const WORDS: __p::usize = #width;
            #methods
        }
    }
}

fn links(store: &Store, index: usize) -> Vec<usize> {
    let Kind::Pool(id, _) = store.fields()[index].kind else {
        unreachable!()
    };
    let mut offset = 0;
    store
        .definitions()
        .structure(id)
        .unwrap()
        .fields
        .iter()
        .filter_map(|(_, t)| {
            let start = offset;
            offset += scalar_words(*t) as usize;
            matches!(t, Type::NodeRef(_)).then_some(start)
        })
        .collect()
}

pub(super) fn pool(store: &Store, index: usize) -> TokenStream {
    let field = store.fields()[index];
    let Kind::Pool(_, capacity) = field.kind else {
        unreachable!()
    };
    let base = field.base as usize;
    let (node, _) = store.node_target(index, None).unwrap();
    let width = node.words(store.definitions()).unwrap() as usize;
    let limit = store.incoming_bound(index).unwrap();
    let refs = links(store, index);
    quote!(__c::NodePool::new(#base, #capacity, #width, #limit, &[#(#refs),*]))
}

pub(super) fn call(store: &Store, op: Operation, args: &[TokenStream]) -> TokenStream {
    use Method::*;
    let field = store.fields()[op.field];
    if let Kind::Root(index) = field.kind {
        let root = field.base as usize;
        let p = pool(store, index);
        return match op.method {
            Read => quote!(#p.read_root(tx, #root)?),
            Write => quote!(#p.write_root(tx, #root, #(#args)*)?),
            _ => unreachable!(),
        };
    }
    let p = pool(store, op.field);
    match op.method {
        Null => quote!(0u32),
        IsNull => quote!(#(#args)* == 0u32),
        SameRef => {
            let [a, b] = args else { unreachable!() };
            quote!(#a == #b)
        }
        Alloc => quote!(#p.alloc(tx)?),
        Free => quote!(#p.free(tx, #(#args)*)?),
        NodeRead(member) | NodeWrite(member) => {
            let id = &args[0];
            let (target, offset) = store.node_target(op.field, member).unwrap();
            let offset = offset as usize;
            let width = target.words(store.definitions()).unwrap() as usize;
            let t = ty(target, store.definitions());
            let refs = match member {
                None => links(store, op.field),
                Some(_) if matches!(target, Ty::Ref(_)) => vec![0],
                Some(_) => vec![],
            };
            if let NodeWrite(_) = op.method {
                let v = &args[1];
                quote!({
                    let mut __words = [0u32; #width];
                    <#t as __c::Codec>::encode(#v, &mut __words);
                    #p.write(tx, #id, #offset, &__words, &[#(#refs),*])?
                })
            } else {
                quote!({
                    let mut __words = [0u32; #width];
                    #p.read(tx, #id, #offset, &mut __words, &[#(#refs),*])?;
                    <#t as __c::Codec>::decode(&__words)?
                })
            }
        }
        _ => unreachable!(),
    }
}
