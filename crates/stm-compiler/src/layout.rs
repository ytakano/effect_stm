//! Parse named layouts independently of declaration order. Only checked,
//! concrete sizes reach the target's const generic store parameters.
use crate::{integer, name, scalar_type};
use proc_macro2::{Ident, Literal};
use std::collections::HashSet;
use stm_ir::{PoolPolicy, Type, Values};
use syn::{Error, Result, Token, braced, parse::ParseStream};

pub(crate) mod kw {
    syn::custom_keyword!(layout);
}

#[derive(Debug)]
pub struct Layout {
    pub(crate) name: Ident,
    pub(crate) fields: Vec<Field>,
    pub(crate) words: usize,
    pub(crate) definitions: stm_ir::Definitions,
}

#[derive(Debug)]
pub(crate) struct Field {
    pub name: Ident,
    pub len: u32,
    pub element: Ident,
    pub kind: Kind,
    pub offset: usize,
    pub cells: usize,
    pub ty: Type,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Kind {
    Fixed,
    Arena,
    Pool(PoolPolicy),
    Segmented(usize, PoolPolicy),
}

fn length(input: ParseStream) -> Result<u32> {
    let n: Literal = input.parse()?;
    integer(&n.to_string())
        .filter(|&n| n != 0)
        .ok_or_else(|| Error::new(n.span(), "expected a nonzero u32 length"))
}

fn policy(input: ParseStream, segmented: bool) -> Result<PoolPolicy> {
    input.parse::<Token![,]>()?;
    let id = name(input)?;
    match id.to_string().as_str() {
        "FreeList" => Ok(PoolPolicy::FreeList),
        "Bitmap" => Ok(PoolPolicy::Bitmap),
        "HierarchicalBitmap" => Ok(PoolPolicy::HierarchicalBitmap),
        "Indexed" if segmented => Ok(PoolPolicy::Indexed),
        "WorkerFreeList" => {
            // Zero denotes the module's configured list count until validation.
            let n = if input.peek(Token![<]) {
                input.parse::<Token![<]>()?;
                let n = length(input)?;
                input.parse::<Token![>]>()?;
                n
            } else {
                0
            };
            Ok(PoolPolicy::WorkerFreeList(n))
        }
        _ => Err(Error::new(id.span(), "unsupported policy for this pool")),
    }
}

impl Layout {
    pub(crate) fn parse(input: ParseStream) -> Result<Self> {
        input.parse::<Token![pub]>()?;
        input.parse::<kw::layout>()?;
        let id = name(input)?;
        if stm_ir::reserved_type(&id.to_string()) {
            return Err(Error::new(id.span(), "reserved layout name"));
        }
        let body;
        braced!(body in input);
        let mut fields = Vec::new();
        let mut names = HashSet::new();
        while !body.is_empty() {
            let field = name(&body)?;
            if !names.insert(field.clone())
                || matches!(
                    field.to_string().as_str(),
                    "with_layout"
                        | "with_waiters"
                        | "try_with_waiters"
                        | "wait_capacity"
                        | "wait_buckets"
                        | "close_waiters"
                        | "waiters_closed"
                        | "into_values"
                        | "rebase"
                        | "resume_growth"
                        | "management"
                        | "pool_for_worker"
                        | "__byte_budget"
                        | "__initial_segments"
                )
            {
                return Err(Error::new(
                    field.span(),
                    "duplicate or reserved region name",
                ));
            }
            body.parse::<Token![:]>()?;
            let shape = name(&body)?;
            body.parse::<Token![<]>()?;
            let segments = if shape == "SegmentedPool" {
                let s = length(&body)?;
                body.parse::<Token![,]>()?;
                s as usize
            } else {
                0
            };
            let len = length(&body)?;
            if !body.peek(Token![,]) {
                let example = match shape.to_string().as_str() {
                    "Pool" => format!("Pool<{len}, u32, FreeList>"),
                    "SegmentedPool" => format!("SegmentedPool<{segments}, {len}, u32, FreeList>"),
                    _ => format!("{shape}<{len}, u32>"),
                };
                return Err(body.error(format!("missing element type for {shape}, use {example}")));
            }
            body.parse::<Token![,]>()?;
            let element = name(&body)?;
            let kind = match shape.to_string().as_str() {
                "Fixed" => Kind::Fixed,
                "Arena" => Kind::Arena,
                "Pool" => Kind::Pool(policy(&body, false)?),
                "SegmentedPool" => Kind::Segmented(segments, policy(&body, true)?),
                _ => {
                    return Err(Error::new(
                        shape.span(),
                        "expected Fixed, Arena, Pool or SegmentedPool",
                    ));
                }
            };
            body.parse::<Token![>]>()?;
            fields.push(Field {
                name: field,
                len,
                element,
                kind,
                offset: 0,
                cells: 0,
                ty: Type::U32,
            });
            if !body.is_empty() {
                body.parse::<Token![,]>()?;
            }
        }
        if fields.is_empty() {
            return Err(Error::new(id.span(), "expected at least one region"));
        }
        Ok(Self {
            name: id,
            fields,
            words: 0,
            definitions: Default::default(),
        })
    }
}

fn check_policy(p: &mut PoolPolicy, len: u32, lists: Option<u32>, field: &Ident) -> Result<()> {
    if len > 0x7fff_ffff {
        return Err(Error::new(
            field.span(),
            "pool exceeds 31-bit node capacity",
        ));
    }
    if let PoolPolicy::WorkerFreeList(count) = p {
        let selected = lists.unwrap_or(len.min(4));
        if *count != 0 && *count != selected {
            return Err(Error::new(
                field.span(),
                "worker list count must match #[worker_lists(...)] or min(capacity, 4)",
            ));
        }
        *count = selected;
    }
    if !p.valid_for(len) {
        return Err(Error::new(
            field.span(),
            "worker list count exceeds capacity",
        ));
    }
    Ok(())
}

pub(crate) fn validate(layouts: &mut [Layout], values: &Values, lists: Option<u32>) -> Result<()> {
    for layout in layouts {
        let mut reservation = false;
        let mut words = 0u32;
        // The host owner places its header at the very end of the fixed prefix.
        // Visit the segmented reservation last regardless of declaration order.
        for segmented in [false, true] {
            for field in &mut layout.fields {
                if matches!(field.kind, Kind::Segmented(..)) != segmented {
                    continue;
                }
                let element = field.element.to_string();
                let id = values.definitions.type_id(&element);
                field.ty = scalar_type(&element)
                    .or_else(|| values.node_type(id?))
                    .ok_or_else(|| {
                        Error::new(field.element.span(), "unknown layout element type")
                    })?;
                if matches!(field.kind, Kind::Fixed) {
                    field.cells = values.fixed_cells(field.ty).ok_or_else(|| {
                        Error::new(
                            field.element.span(),
                            "Fixed cannot contain references, use Arena or Pool",
                        )
                    })?;
                } else {
                    if reservation {
                        return Err(Error::new(
                            field.name.span(),
                            "only one Arena or Pool per layout",
                        ));
                    }
                    reservation = true;
                    field.cells = match id.or_else(|| field.ty.float_node_id()) {
                        Some(i) => values.node_cells(i).unwrap(),
                        None if field.ty == Type::U32 => 1,
                        _ => {
                            return Err(Error::new(
                                field.element.span(),
                                "expected u32, f32, f64 or a declared node type",
                            ));
                        }
                    };
                }
                let overflow = || Error::new(field.name.span(), "layout size overflows u32");
                let len = field.len;
                let cells = field.cells as u32;
                field.offset = words as usize;
                let size = match &mut field.kind {
                    Kind::Fixed => len.checked_mul(cells),
                    Kind::Arena => len.checked_mul(cells).and_then(|n| n.checked_add(1)),
                    Kind::Pool(p) => {
                        check_policy(p, len, lists, &field.name)?;
                        let meta =
                            u32::try_from(p.management_cells(len)).map_err(|_| overflow())?;
                        len.checked_mul(1 + cells)
                            .and_then(|n| n.checked_add(2))
                            .and_then(|n| n.checked_add(meta))
                    }
                    Kind::Segmented(s, p) => {
                        let capacity = len.checked_mul(*s as u32).ok_or_else(overflow)?;
                        check_policy(p, capacity, lists, &field.name)?;
                        // The common header already contains the first head.
                        Some(
                            stm_ir::SEGMENTED_HEADER_WORDS
                                + match p {
                                    PoolPolicy::WorkerFreeList(j) => *j - 1,
                                    _ => 0,
                                },
                        )
                    }
                }
                .ok_or_else(overflow)?;
                words = words.checked_add(size).ok_or_else(overflow)?;
            }
        }
        layout.words = words as usize;
        layout.definitions = values.definitions.clone();
    }
    Ok(())
}
