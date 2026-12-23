//! Emit direct Rust statements for each verified pool micro-operation.
use super::{argument, register, value};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use stm_ir::{
    Expression, Instruction, Level, PoolLayout, PoolOperation, PoolPolicy, PoolStep::*,
    VerifiedProgram,
};

pub(super) fn emit(
    program: &VerifiedProgram,
    op: Instruction,
    block: &PoolOperation,
) -> TokenStream {
    let PoolLayout {
        len,
        cells,
        management,
    } = program.arguments()[block.argument]
        .pool_layout(program.values())
        .unwrap();
    let dynamic = match program.arguments()[block.argument] {
        stm_ir::Argument::SegmentedPool(_, l, _) => Some(l),
        _ => None,
    };
    let limit = if dynamic.is_some() {
        quote!(_published)
    } else {
        quote!(#len)
    };
    let base = argument(block.argument);
    let bits = len.ilog2() + 1;
    let mask = (1u32 << bits) - 1;
    let max = u32::MAX >> bits;
    // A free node reuses its last word for the next free number.
    let link = cells as usize;
    let stride = 1 + link;
    let head_slot = quote!(self.#base.checked_add(
        <primitive::usize as TryFrom<primitive::u64>>::try_from(#management).map_err(|_|Fault::OutOfBounds)?
    ).ok_or(Fault::OutOfBounds)?);
    // A validated number is in 1..=L and the entire reservation was checked
    // against N at construction. Every offset and its sum with base fit usize.
    // Inline the number at each use. Decode checks the reference without
    // defining a temporary that would survive across instruction boundaries.
    let allocating = matches!(op, Instruction::Let(_, Expression::Alloc(_)));
    let number = if allocating {
        quote!(head)
    } else {
        quote!((encoded & #mask))
    };
    let state_slot = match (dynamic, program.pool_policy()) {
        (None, _) => quote!((self.#base+2+(#number as primitive::usize-1)*#stride)),
        // List segments have no trailing band. Keep the contiguous fast path.
        (Some(_), PoolPolicy::FreeList | PoolPolicy::WorkerFreeList(_)) => {
            quote!((_prefix+(#number as primitive::usize-1)*#stride))
        }
        (Some(_), _) => quote!(_layout.state(_prefix,#number).ok_or(Fault::InvalidRef)?),
    };
    let lists = match program.pool_policy() {
        PoolPolicy::WorkerFreeList(s) => s,
        _ => 1,
    };
    let worker = format_ident!("_worker{}", block.argument);
    // Reduce the full logical worker ID before adding a scan distance.
    // Both residues fit in 31 bits. Do not keep a cursor across steps.
    let ring = |distance: u32| {
        if lists == 1 {
            quote!(0u32)
        } else if dynamic.is_some() {
            // The segmented handle already reduced the full worker ID.
            quote!(((self.#worker as primitive::u32 + #distance) % #lists))
        } else {
            quote!((((self.#worker % (#lists as primitive::usize)) as primitive::u32 + #distance) % #lists))
        }
    };
    let list = |idx: TokenStream| {
        if dynamic.is_some() {
            quote!(_layout.head(self.#base,#idx).ok_or(Fault::OutOfBounds)?)
        } else if lists == 1 {
            head_slot.clone()
        } else {
            quote!((#head_slot+(#idx) as primitive::usize))
        }
    };
    let list_slot = list(if lists == 1 {
        quote!(0u32)
    } else {
        quote!(((#number-1)%#lists))
    });
    let index_slot = if allocating {
        quote!(_free - 1)
    } else {
        quote!(_free)
    };
    let index_slot = quote!(_layout.index(_prefix,#index_slot).ok_or(Fault::InvalidRef)?);
    let check_link = |link: TokenStream| {
        let foreign =
            (lists > 1).then(|| quote!(|| (#link!=0 && (#link-1)%#lists!=(#number-1)%#lists)));
        quote!(if #link>#limit || #link==#number #foreign {return Err(BodyExit::Failure(Fault::InvalidRef));})
    };
    let charge = quote!(if METERED {
        state.charge()?;
    });
    let mut code = TokenStream::new();
    let mut outer = TokenStream::new();
    let hierarchical = program.pool_policy() == PoolPolicy::HierarchicalBitmap;
    let word = |level: Level| format_ident!("_word{}", level.depth);
    // Indices in a descending search come from the checked parent. For
    // updates derive the word and bit directly from the chosen node.
    let index = |level: Level| {
        if allocating {
            if hierarchical {
                if level.words() == 1 {
                    quote!(0u32)
                } else {
                    let parent = format_ident!("_choice{}", level.depth + 1);
                    quote!((#parent-1))
                }
            } else {
                quote!(_scan_index)
            }
        } else {
            let shift = level.depth * 5;
            quote!((((#number-1)>>#shift)>>5))
        }
    };
    let bit = |level: Level| {
        let shift = level.depth * 5;
        quote!((1u32<<(((#number-1)>>#shift)&31)))
    };
    let slot = |level: Level| {
        let offset = level.offset;
        let i = index(level);
        if dynamic.is_some() {
            let depth = level.depth;
            quote!(_layout.word(_prefix,#depth,#i).ok_or(Fault::InvalidRef)?)
        } else {
            quote!((#head_slot+(#offset+#i) as primitive::usize))
        }
    };
    let access = super::node_access(program, op);
    for &step in &block.steps {
        // Scans join at the first nonempty word. Updates leave the block
        // as soon as the child retains its old availability.
        let begin_updates = match step {
            ReadWord(l) => !allocating && l.depth == 0 && l.words() > 1,
            UpdateWord(l) => allocating && l.depth == 0 && l.words() > 1,
            _ => false,
        };
        if matches!(step, ScanRead(0) | ListRead(0)) || (hierarchical && begin_updates) {
            outer = core::mem::take(&mut code);
        }
        // Nullable references short-circuit the two live-state steps.
        if !matches!(step, ReadLiveState | RequireLive) {
            code.extend(charge.clone());
        }
        code.extend(match step {
            ReadValue(_) | WriteValue(_) | CheckBool(_) | CheckSmall(_) | Restore(_) | Encode(_)
            | EncodeHigh(_) | CheckRef(..) => access(step),
            ListRead(i) => {
                let slot = list(ring(i));
                quote!(let _candidate=Attempt::read(_tx,#slot)?;)
            }
            ListCheck(i) => {
                let index = ring(i);
                let foreign = (lists > 1).then(|| quote!(|| (_candidate-1)%#lists!=#index));
                let missing = if dynamic.is_some() {quote!(Fault::InvalidRef)} else {quote!(Fault::WouldBlock)};
                let exhausted = (i + 1 == lists).then(|| quote!(return Err(BodyExit::Failure(#missing));));
                quote!(
                    if _candidate!=0 {
                        if _candidate>#limit #foreign {return Err(BodyExit::Failure(Fault::InvalidRef));}
                        break 'lists _candidate;
                    }
                    #exhausted
                )
            }
            ScanRead(i) if dynamic.is_some() => {
                quote!(let _scan_word=Attempt::read(_tx,_layout.word(_prefix,0,#i).ok_or(Fault::InvalidRef)?)?;)
            }
            ScanCheck(i) if dynamic.is_some() => {
                // F > 0 implies at least one published bit. Stop at the
                // last published word, including a partial final word.
                let invalid = if i+1 == len.div_ceil(32) {
                    quote!(return Err(BodyExit::Failure(Fault::InvalidRef));)
                } else {
                    quote!(if #i==_last {return Err(BodyExit::Failure(Fault::InvalidRef));})
                };
                quote!(
                    let _last=(_published-1)>>5;
                    if #i==_last && _scan_word > primitive::u32::MAX >> (31-((_published-1)&31)) {
                        return Err(BodyExit::Failure(Fault::InvalidRef));
                    }
                    if _scan_word!=0 {break 'scan (#i,_scan_word);}
                    #invalid
                )
            }
            ScanRead(i) => {
                quote!(let _scan_word=Attempt::read(_tx,#head_slot+(#i as primitive::usize))?;)
            }
            ScanCheck(i) => {
                let last = i + 1 == len.div_ceil(32);
                let valid = valid_mask(len);
                if last {
                    quote!(
                        if _scan_word > #valid {return Err(BodyExit::Failure(Fault::InvalidRef));}
                        if _scan_word==0 {return Err(BodyExit::Failure(Fault::WouldBlock));}
                        break 'scan (#i,_scan_word);
                    )
                } else {
                    quote!(if _scan_word!=0 {break 'scan (#i,_scan_word);})
                }
            }
            ReadWord(layer) => {
                let w = word(layer);
                let slot = slot(layer);
                quote!(let #w=Attempt::read(_tx,#slot)?;)
            }
            CheckWord(layer) => {
                let w = word(layer);
                let i = index(layer);
                let last = layer.words() - 1;
                let valid = valid_mask(layer.bits);
                let check = if allocating {
                    let failure = if last == 0 && dynamic.is_none() {
                        quote!(Fault::WouldBlock)
                    } else {
                        quote!(Fault::InvalidRef)
                    };
                    quote!(if #w==0 {return Err(BodyExit::Failure(#failure));})
                } else {
                    let bit = bit(layer);
                    quote!(if #w & #bit!=0 {return Err(BodyExit::Failure(Fault::InvalidRef));})
                };
                let mask = if dynamic.is_some() {
                    let shift = layer.depth*5;
                    quote!(
                        let _end=(_published-1)>>#shift;
                        if #i==(_end>>5) && #w>primitive::u32::MAX >> (31-(_end&31)) {
                            return Err(BodyExit::Failure(Fault::InvalidRef));
                        }
                    )
                } else {
                    quote!(if #i==#last && #w>#valid {return Err(BodyExit::Failure(Fault::InvalidRef));})
                };
                quote!(#mask #check)
            }
            PickBit(layer) => {
                let w = word(layer);
                let i = index(layer);
                let dst = if layer.depth == 0 {
                    format_ident!("head")
                } else {
                    format_ident!("_choice{}", layer.depth)
                };
                quote!(let #dst=#i*32+#w.trailing_zeros()+1;)
            }
            UpdateWord(layer) => {
                let w = word(layer);
                let slot = slot(layer);
                let bit = bit(layer);
                if allocating {
                    quote!(Attempt::write(_tx,#slot,#w & !#bit)?;)
                } else {
                    quote!(Attempt::write(_tx,#slot,#w | #bit)?;)
                }
            }
            Propagate(layer) => {
                let w = word(layer);
                if allocating {
                    quote!(if !#w.is_power_of_two() {break 'updates;})
                } else {
                    quote!(if #w!=0 {break 'updates;})
                }
            }
            ReadPublished => {
                let l = dynamic.unwrap();
                quote!(
                    let _published = Attempt::read(_tx,self.#base+header::PUBLISHED)?
                        .checked_mul(#l).ok_or(Fault::InvalidRef)?;
                    if _published > #len { return Err(BodyExit::Failure(Fault::InvalidRef)); }
                )
            }
            ReadFreeCount => quote!(
                let _free=Attempt::read(_tx,self.#base+header::FREE)?;
                let _f0=*_initial_free.get_or_insert(_free);
            ),
            ReadIndex => quote!(let _entry=Attempt::read(_tx,#index_slot)?;),
            CheckIndex if allocating => quote!(
                let head=_entry;
                if head==0 || head>_published {return Err(BodyExit::Failure(Fault::InvalidRef));}
            ),
            CheckIndex => quote!(if _entry!=0 {return Err(BodyExit::Failure(Fault::InvalidRef));}),
            WriteIndex => {
                let value=if allocating {quote!(0)} else {number.clone()};
                quote!(Attempt::write(_tx,#index_slot,#value)?;)
            }
            CheckFreeCount | CheckCount => {
                let mismatch=matches!(step,CheckFreeCount).then(||quote!(|| (head==0)!=(_free==0)));
                let full = if allocating {
                    quote!(if _free == 0 {
                        let required = _f0.checked_add(1).ok_or(Fault::Arithmetic)?;
                        *_terminal = Option::Some(SegmentedError::PoolExhausted {
                            owner: _owner,
                            required,
                        });
                        return Err(BodyExit::Failure(Fault::WouldBlock));
                    })
                } else {
                    quote!(if _free == _published {
                        return Err(BodyExit::Failure(Fault::InvalidRef));
                    })
                };
                quote!(
                    if _free>_published #mismatch {return Err(BodyExit::Failure(Fault::InvalidRef));}
                    #full
                )
            }
            WriteFreeCount => {
                let new = if allocating {
                    quote!(_free - 1)
                } else {
                    quote!(_free + 1)
                };
                quote!(Attempt::write(_tx,self.#base+header::FREE,#new)?;)
            }
            ReadHead => quote!(let head=Attempt::read(_tx,#list_slot)?;),
            RequireCandidate => quote!(
                if head==0 {return Err(BodyExit::Failure(Fault::WouldBlock));}
                if head>#limit {return Err(BodyExit::Failure(Fault::InvalidRef));}
            ),
            ReadState => quote!(let status=Attempt::read(_tx,#state_slot)?;),
            RequireFree => {
                quote!(if status&1!=0 || (status>>1)>#max {return Err(BodyExit::Failure(Fault::InvalidRef));})
            }
            ReadNext => quote!(let next=Attempt::read(_tx,#state_slot+#link)?;),
            CheckNext => {
                let valid = check_link(quote!(next));
                let count = dynamic.map(|_| {
                    if matches!(program.pool_policy(),PoolPolicy::WorkerFreeList(_)) {
                        return quote!(if _free==1 && next!=0 {return Err(BodyExit::Failure(Fault::InvalidRef));});
                    }
                    quote!(if (next == 0) != (_free == 1) {
                        return Err(BodyExit::Failure(Fault::InvalidRef));
                    })
                });
                quote!(#valid #count)
            }
            PopHead => quote!(Attempt::write(_tx,#list_slot,next)?;),
            AdvanceGeneration => {
                let Instruction::Let(dst, Expression::Alloc(_)) = op else {
                    unreachable!()
                };
                let dst = register(dst);
                quote!(
                    if (status>>1)==#max {return Err(BodyExit::Failure(Fault::GenerationExhausted));}
                    let #dst=(((status>>1)+1)<<#bits)|#number;
                )
            }
            MarkUsed => quote!(Attempt::write(_tx,#state_slot,status+3)?;),
            Clear(index) => {
                let offset = index as usize + 1;
                quote!(Attempt::write(_tx,#state_slot+#offset,0)?;)
            }
            Decode {
                reference,
                nullable,
            } => {
                let r = value(program, reference);
                quote!(
                    let encoded=#r;
                    if encoded==0 {
                        if !#nullable {return Err(BodyExit::Failure(Fault::InvalidRef));}
                    } else if #number==0 || #number>#limit || (encoded>>#bits)==0 {
                        return Err(BodyExit::Failure(Fault::InvalidRef));
                    }
                )
            }
            ReadLiveState => quote!(
                let status=if encoded!=0 {
                    #charge
                    Attempt::read(_tx,#state_slot)?
                } else {0};
            ),
            RequireLive => quote!(
                if encoded!=0 {
                    #charge
                    if status!=(((encoded>>#bits)<<1)|1) {return Err(BodyExit::Failure(Fault::InvalidRef));}
                }
            ),
            MarkFree => quote!(Attempt::write(_tx,#state_slot,status&!1u32)?;),
            CheckHead => {
                let valid=check_link(quote!(head));
                let mismatch=(dynamic.is_some() && matches!(program.pool_policy(),PoolPolicy::WorkerFreeList(_)))
                    .then(||quote!(if _free==0 && head!=0 {return Err(BodyExit::Failure(Fault::InvalidRef));}));
                quote!(#valid #mismatch)
            }
            PushLink => quote!(Attempt::write(_tx,#state_slot+#link,head)?;),
            PushHead => quote!(Attempt::write(_tx,#list_slot,#number)?;),
            ResolveField => {
                let (dst, offset) = match op {
                    Instruction::Let(dst, Expression::Field(i, _, index)) => {
                        (dst, index.map_or(1, |j| 1 + super::node_offset(program, i, Some(j as u8))))
                    }
                    Instruction::Let(dst, Expression::NodeValue(i, _, field)) => {
                        (dst, 1 + super::node_offset(program, i, field))
                    }
                    _ => unreachable!(),
                };
                let dst = register(dst);
                quote!(let #dst=#state_slot+#offset;)
            }
            ReadField => {
                let Instruction::Let(dst, Expression::ReadAt(r)) = op else {
                    unreachable!()
                };
                let (dst, r) = (register(dst), register(r));
                quote!(let #dst=Attempt::read(_tx,#r)?;)
            }
            WriteField => {
                let Instruction::WriteAt(r, v) = op else {
                    unreachable!()
                };
                let (r, v) = (register(r), value(program, v));
                quote!(Attempt::write(_tx,#r,#v)?;)
            }
        });
        match step {
            ListCheck(i) if i + 1 == lists => {
                code = quote!(#outer let head='lists: {#code};);
            }
            ScanCheck(i) if i + 1 == len.div_ceil(32) => {
                code = quote!(#outer let (_scan_index,_word0)='scan: {#code};);
            }
            UpdateWord(layer) if hierarchical && layer.words() == 1 && layer.depth > 0 => {
                code = quote!(#outer 'updates: {#code});
            }
            _ => {}
        }
    }
    code
}

fn valid_mask(bits: u32) -> u32 {
    u32::MAX >> (31 - (bits - 1) % 32)
}
