use super::*;
use crate::containers::compile;

// Interpret the sparse plan for tiny stores. Generated Rust checks exercise
// backend initialization independently in stm-conformance.
fn check(source: TokenStream, expected: &[usize]) {
    let m = compile(source).unwrap();
    assert_eq!(m.store.layout().0 as usize, expected.len());
    let plan = infer(&m);
    let mut heads = (0..expected.len()).collect::<Vec<_>>();
    let exceptions = plan.fixed.iter().copied().collect::<BTreeMap<_, _>>();
    for columns in &plan.repeated {
        for row in 0..columns[0].rows {
            let mut slots = columns
                .iter()
                .map(|c| c.slot(row))
                .filter(|slot| !exceptions.contains_key(slot));
            if let Some(first) = slots.next() {
                for slot in slots {
                    heads[slot] = first;
                }
            }
        }
    }
    for (slot, head) in exceptions {
        heads[slot] = head;
    }
    assert_eq!(heads, expected);
    let identity = heads.iter().copied().eq(0..heads.len());
    assert_ne!(plan.has_pairs(), identity);
    assert_eq!(plan.descriptors(&quote!(::stm)).is_empty(), identity);
}

#[test]
fn all_writers_participate_and_reads_do_not_split() {
    let module = |extra: TokenStream| {
        quote! {
            pub mod m {
                pub shared { a: u32, b: u32, c: u32, d: u32, e: u32 }
                pub transaction put() -> u32 {
                    write(a, 1); write(b, read(a)); write(c, 3); write(a, 4); 0
                }
                pub transaction peek() -> u32 { read(b) + read(d) }
                #extra
            }
        }
    };
    check(module(quote!()), &[0, 0, 0, 3, 4]);
    check(
        module(quote! {
            pub transaction reset() -> u32 { write(a, 0); 0 }
        }),
        &[0, 1, 1, 3, 4],
    );
    check(
        module(quote! {
            pub transaction change(flag: bool) -> u32 {
                if flag { write(b, 0); }
                0
            }
        }),
        &[0, 1, 0, 3, 4],
    );
}

#[test]
fn return_abort_and_nested_scopes_split_regions() {
    check(
        quote! {
            pub mod m {
                pub shared { a: u32, b: u32, c: u32, d: u32, e: u32 }
                fn helper(stop: bool) -> u32 {
                    write(b, 1);
                    if stop { return 0; }
                    write(c, 1); write(d, 1); 1
                }
                pub transaction put(stop: bool) -> u32 {
                    write(a, 1);
                    if stop { return 0; }
                    let v = helper(stop);
                    write(e, 1);
                    v
                }
                pub transaction fail() -> u32 { write(b, 2); abort(3); }
            }
        },
        &[0, 1, 2, 2, 4],
    );
}

#[test]
fn alternatives_and_payload_registers_have_separate_incidence() {
    check(
        quote! {
            pub mod m {
                pub enum Choice { Left { row: u32 }, Right { row: u32 } }
                pub shared { a: [u32; 2], b: [u32; 2], c: [u32; 2], d: [u32; 2] }
                pub transaction put(sel: Choice) -> u32 {
                    match sel {
                        Choice::Left { row: i } => { write(a[i], 1); write(b[i], 1); 0 },
                        Choice::Right { row: j } => { write(c[j], 1); write(d[j], 1); 1 }
                    }
                }
            }
        },
        &[0, 1, 0, 1, 4, 5, 4, 5],
    );
}

#[test]
fn a_rolled_back_branch_cannot_license_a_merge() {
    check(
        quote! {
            pub mod m {
                pub shared { a: u32, b: u32, c: u32, d: u32, e: u32 }
                pub transaction put(flag: bool) -> u32 {
                    write(a, 1);
                    let selected = or_else({
                        write(b, 1); write(c, 1); check(flag); 1
                    }, {
                        write(d, 1); 2
                    });
                    write(e, selected);
                    selected
                }
            }
        },
        &[0, 1, 1, 3, 4],
    );
}

#[test]
fn constants_aliases_and_unrolled_loops_use_actual_word_locations() {
    check(
        quote! {
            pub mod m {
                pub shared { a: [u32; 4], b: u32 }
                fn last() -> u32 { 1 + 2 }
                pub transaction put() -> u32 {
                    for i in 0..3 { write(a[i], i); }
                    write(a[3], 2); write(b, 1); 0
                }
                pub transaction reset() -> u32 {
                    let end = last();
                    write(a[1], 2); write(a[0+1], 3); write(a[end], 4); 0
                }
            }
        },
        &[0, 1, 0, 1, 0],
    );
}

#[test]
fn a_fixed_write_only_splits_the_affected_row_and_column() {
    check(
        quote! {
            pub mod m {
                pub shared { counts: [u32; 3], x: [u32; 3], y: [u32; 3] }
                pub transaction put(i: u32) -> u32 {
                    let j = i;
                    write(counts[i], 1); write(x[j], 2); write(y[i], 3); 0
                }
                pub transaction reset() -> u32 { write(counts[1], 0); 0 }
            }
        },
        &[0, 1, 2, 0, 4, 2, 0, 4, 2],
    );
}

#[test]
fn discarded_families_need_no_singleton_exceptions() {
    let m = compile(quote! {
        pub mod m {
            pub shared { a: [u32; 3], b: u32, c: u32 }
            pub transaction put(i: u32) -> u32 {
                write(a[i], 1); write(b, 2); write(c, 3); 0
            }
            pub transaction reset() -> u32 { write(a[1], 0); 0 }
        }
    })
    .unwrap();
    let plan = infer(&m);
    assert!(plan.repeated.is_empty());
    assert_eq!(plan.fixed, [(3, 3), (4, 3)]);
}

#[test]
fn matching_fixed_writes_must_also_match_the_indexed_family_and_row() {
    check(
        quote! {
            pub mod m {
                pub shared { a: [u32; 2], b: [u32; 2], c: [u32; 2], d: u32 }
                pub transaction put(i: u32, j: u32) -> u32 {
                    write(a[i], 1); write(b[i], 2); write(c[j], 3); 0
                }
                pub transaction reset() -> u32 {
                    write(a[0], 0); write(b[0], 0); write(a[1], 0);
                    write(c[0], 0); write(d, 0); 0
                }
            }
        },
        &[0, 1, 0, 3, 4, 5, 6],
    );
}

#[test]
fn unknown_distinct_indices_may_alias_but_never_require_a_pair() {
    check(
        quote! {
            pub mod m {
                pub shared { a: [u32; 2], b: [u32; 2], c: [u32; 3] }
                pub transaction put(i: u32, j: u32) -> u32 {
                    write(a[i], 1); write(b[j], 2); write(c[i], 3); 0
                }
            }
        },
        &[0, 1, 2, 3, 4, 5, 6],
    );
    check(
        quote! {
            pub mod m {
                pub shared { a: [u32; 2], b: [u32; 2] }
                pub transaction put(i: u32, j: u32) -> u32 {
                    write(a[i], 1); write(b[i], 2); write(a[j], 3); 0
                }
            }
        },
        &[0, 1, 2, 3],
    );
}

#[test]
fn a_checked_single_row_is_static_and_repeated_checked_expressions_match() {
    check(
        quote! {
            pub mod m {
                pub shared { a: [u32; 1], b: u32, c: [u32; 3], d: [u32; 3] }
                pub transaction put(i: u32) -> u32 {
                    write(a[i], 1); write(b, 2);
                    write(c[i+1], 3); write(d[i+1], 4); 0
                }
            }
        },
        &[0, 0, 2, 3, 4, 2, 3, 4],
    );
}

#[test]
fn whole_record_and_named_field_writes_intersect_by_physical_word() {
    check(
        quote! {
            pub mod m {
                pub struct Record { x: u32, y: u64, z: bool }
                pub shared { records: [Record; 2], counts: [u32; 2] }
                pub transaction put(i: u32, item: Record) -> u32 {
                    write(records[i], item); write(counts[i], 1); 0
                }
                pub transaction change(i: u32) -> u32 {
                    write(records[i].y, 1u64); 0
                }
            }
        },
        &[0, 1, 1, 0, 4, 5, 5, 4, 0, 4],
    );
}

#[test]
fn enum_padding_is_written_but_container_storage_is_disjoint() {
    check(
        quote! {
            pub mod m {
                pub enum State { Empty, Full { value: u64 } }
                pub shared { a: State, events: Queue<u32, 2>, b: u32 }
                pub transaction reset() -> u32 {
                    write(a, State::Empty); events.push_back(1); write(b, 0); 0
                }
            }
        },
        &[0, 0, 0, 3, 4, 5, 6, 0],
    );
}

#[test]
fn unclassified_value_methods_disable_grouping() {
    let mut m = compile(quote! {
        pub mod m {
            pub shared { a: u32, b: u32 }
            pub transaction put() -> u32 { write(a, 1); write(b, 2); 0 }
            pub transaction peek() -> u32 { read(a) }
        }
    })
    .unwrap();
    assert!(infer(&m).has_pairs());
    // Simulate a verifier extension introducing an unclassified operation.
    let Step::Call(op, _) = &mut m.transactions[1].code[0] else {
        panic!("expected read(a)");
    };
    op.method = Method::Len;
    assert!(!infer(&m).has_pairs());
}

#[test]
fn read_only_and_growable_layouts_need_no_table() {
    check(
        quote! {
            pub mod m {
                pub shared { a: u32, b: u32 }
                pub transaction peek() -> u32 { read(a) + read(b) }
            }
        },
        &[0, 1],
    );
    let m = compile(quote! {
        pub mod m {
            pub shared { a: u32, b: u32, #[growable] events: List<u32, 5> }
            pub transaction put() -> u32 { write(a, 1); write(b, 2); 0 }
        }
    })
    .unwrap();
    assert!(infer(&m).descriptors(&quote!(::stm)).is_empty());
}

#[test]
fn large_arrays_remain_symbolic() {
    let descriptors = |n: u32| {
        let m = compile(quote! {
            pub mod m {
                pub shared { a: [u32; #n], b: [u32; #n] }
                pub transaction put(i: u32) -> u32 { write(a[i], 1); write(b[i], 2); 0 }
            }
        })
        .unwrap();
        let plan = infer(&m);
        assert!(plan.fixed.is_empty());
        assert_eq!(plan.repeated.len(), 1);
        assert_eq!(plan.repeated[0].len(), 2);
        plan.descriptors(&quote!(::stm)).to_string()
    };
    let small = descriptors(2);
    let large = descriptors(100_000_000);
    assert!(large.contains("VersionFamily"));
    assert!(!large.contains("while"));
    assert_eq!(large.replace("100000000usize", "2usize"), small);
}

#[test]
fn straight_line_helpers_share_a_piece_but_local_definitions_stay_distinct() {
    check(
        quote! {
            pub mod m {
                pub shared { a: [u32; 3], b: [u32; 3], c: [u32; 3], d: [u32; 3] }
                fn next(i: u32) -> u32 { i + 1 }
                fn update(i: u32) -> u32 { write(b[next(i)], 1); next(i) }
                pub transaction put(i: u32) -> u32 {
                    write(a[i + 1], 1);
                    let j = update(i);
                    write(c[j], 1);
                    write(d[i - 1], 1);
                    0
                }
            }
        },
        &[0, 1, 2, 0, 1, 2, 0, 1, 2, 9, 10, 11],
    );
    check(
        quote! {
            pub mod m {
                pub shared { a: [u32; 2], b: [u32; 2], key: u32 }
                fn first() -> u32 {
                    let i = read(key);
                    write(a[i], 1);
                    0
                }
                fn second() -> u32 {
                    let j = read(key);
                    write(b[j], 2);
                    0
                }
                pub transaction put() -> u32 {
                    first(); write(key, 1); second()
                }
            }
        },
        &[0, 1, 2, 3, 4],
    );
}

#[test]
fn distinct_arguments_and_alternative_results_keep_separate_indices() {
    check(
        quote! {
            pub mod m {
                pub shared { a: [u32; 3], b: [u32; 3], c: [u32; 3] }
                fn next(i: u32) -> u32 { i + 1 }
                pub transaction put(i: u32, j: u32, flag: bool) -> u32 {
                    let selected = or_else({ check(flag); i }, { j });
                    write(a[next(i)], 1);
                    write(b[next(j)], 2);
                    write(c[next(selected)], 3);
                    0
                }
            }
        },
        &[0, 1, 2, 3, 4, 5, 6, 7, 8],
    );
}

#[test]
fn an_early_helper_return_cannot_merge_a_skipped_write_with_its_caller() {
    check(
        quote! {
            pub mod m {
                pub shared { a: u32, b: u32, c: u32 }
                fn update(flag: bool) -> u32 {
                    if flag { return 1; }
                    write(a, 2);
                    0
                }
                pub transaction put(flag: bool) -> u32 {
                    let n = update(flag);
                    write(b, n); write(c, n); n
                }
            }
        },
        &[0, 1, 1],
    );
}

#[test]
fn retained_iterations_group_same_index_writes_only_inside_their_region() {
    check(
        quote! {
            pub mod m {
                pub shared { a: [u32; 2], b: [u32; 2], c: [u32; 2], d: u32, e: u32 }
                pub transaction put(n: u32) -> u32 {
                    write(d, 1);
                    for i in 0..bounded(n, 2) {
                        write(a[i], 1);
                        write(b[i], 2);
                        if i == 1 { return i; }
                        write(c[i], 3);
                    }
                    write(e, 4);
                    n
                }
            }
        },
        &[0, 1, 0, 1, 4, 5, 6, 7],
    );
}
