use super::*;
use crate::containers::compile;

// Interpret the sparse plan for tiny stores. Generated Rust checks exercise
// backend initialization independently in stm-conformance.
fn check(source: TokenStream, expected: &[usize]) {
    let m = compile(source).unwrap();
    check_plan(&m, infer(&m), expected);
}

fn check_plan(m: &Module, plan: Plan, expected: &[usize]) {
    assert_eq!(m.store.layout().0 as usize, expected.len());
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

fn records(extra: TokenStream) -> Module {
    compile(quote! {
        pub mod m {
            pub struct Pixel { x: u32, y: u32 }
            pub shared { tags: [u32; 2], pixels: [Pixel; 6] }
            fn color(i: u32) -> u32 {
                if i == 0 { return 12; }
                if i == 1 { return 34; }
                56
            }
            pub transaction paint(j: u32) -> u32 {
                write(tags[j], 1);
                for i in 0..bounded(1 + 2, 4) {
                    let c = color(i);
                    write(pixels[3 * j + i], Pixel { x: c, y: i });
                }
                0
            }
            pub transaction fill(j: u32, p: Pixel) -> u32 {
                let start = j * 3;
                write(pixels[start], p);
                write(pixels[start + 1], p);
                write(pixels[2 + start], p);
                write(tags[j], 2);
                1
            }
            #extra
        }
    })
    .unwrap()
}

#[test]
fn changing_a_local_index_cannot_group_different_rows() {
    let m = compile(quote! {
        pub mod m {
            pub shared { a: [u32; 2], b: [u32; 2] }
            pub transaction update(i: u32, n: u32) -> u32 {
                local { row: u32 = i }
                write(a[row], 1);
                for k in 0..bounded(n, 2) {
                    if k == 0 { row = 1 - row; }
                }
                write(b[row], 2);
                row
            }
        }
    })
    .unwrap();
    for mode in [Mode::Legacy, Mode::Writers, Mode::Rlar] {
        check_plan(&m, infer_with(&m, mode), &[0, 1, 2, 3]);
    }
}

#[test]
fn fixed_iterations_and_affine_spans_match_even_across_local_returns() {
    let m = records(quote! {
        pub transaction sample(i: u32) -> u32 { read(pixels[i].x) }
    });
    check_plan(&m, infer(&m), &[0, 1, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1]);
    check_plan(
        &m,
        infer_with(&m, Mode::Legacy),
        &[0, 1, 2, 2, 4, 4, 6, 6, 8, 8, 10, 10, 12, 12],
    );
    check_plan(
        &m,
        infer_with(&m, Mode::Rlar),
        &[0, 1, 2, 0, 4, 0, 6, 0, 8, 1, 10, 1, 12, 1],
    );
}

#[test]
fn rlar_combines_access_kinds_without_changing_the_selected_default() {
    let m = compile(quote! {
        pub mod m {
            pub shared { a: u32, b: u32, c: u32, d: u32, e: u32 }
            pub transaction left() -> u32 { write(a, read(b)); 1 }
            pub transaction right() -> u32 { write(b, read(a)); 1 }
            pub transaction get() -> u32 { read(c) + read(d) }
        }
    })
    .unwrap();
    check_plan(&m, infer_with(&m, Mode::Rlar), &[0, 0, 2, 2, 4]);
    let (markers, grouped) = emit(&m, &quote!(::stm));
    assert!(!grouped);
    let source = markers.to_string().replace(' ', "");
    for name in ["__LegacyVersionGroups", "__RlarVersionGroups"] {
        assert_eq!(
            source.contains(&format!("#[doc(hidden)]pubstruct{name};")),
            cfg!(feature = "vg-comparison")
        );
    }
}

#[test]
fn rlar_partitions_a_written_row_by_aligned_read_spans() {
    let module = |extra: TokenStream| {
        compile(quote! {
            pub mod m {
                pub shared { h: [u32; 3], cells: [u32; 12] }
                pub transaction reset(i: u32) -> u32 {
                    write(h[i], 1);
                    for k in 0..bounded(4, 4) { write(cells[i * 4 + k], 0); }
                    0
                }
                pub transaction get(i: u32, j: u32) -> u32 {
                    let base = i * 4 + j * 2;
                    read(h[i]) + read(cells[base]) + read(cells[base+1])
                }
                #extra
            }
        })
        .unwrap()
    };
    let m = module(quote!());
    check_plan(
        &m,
        infer(&m),
        &[0, 1, 2, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2],
    );
    check_plan(
        &m,
        infer_with(&m, Mode::Rlar),
        &[0, 1, 2, 3, 3, 5, 5, 7, 7, 9, 9, 11, 11, 13, 13],
    );
    let m = module(quote! {
        pub transaction sample() -> u32 { read(cells[3]) }
    });
    check_plan(
        &m,
        infer_with(&m, Mode::Rlar),
        &[0, 1, 2, 3, 3, 5, 6, 7, 7, 9, 9, 11, 11, 13, 13],
    );

    for body in [
        quote!(read(cells[i])),
        quote!(let x = read(cells[2*i]); if stop { return x; } x + read(cells[2*i+1])),
        quote!(read(cells[2 * i + 1]) + read(cells[2 * i + 2])),
    ] {
        let m = module(quote! {
            pub transaction partial(i: u32, stop: bool) -> u32 { #body }
        });
        assert!(!infer_with(&m, Mode::Rlar).has_pairs());
    }
}

#[test]
fn rlar_separates_rolled_back_writes_from_retained_observations() {
    let m = compile(quote! {
        pub mod m {
            pub shared { a: u32, b: u32, c: u32, d: u32 }
            fn probe(flag: bool) -> u32 {
                write(b, read(a));
                check(flag);
                1
            }
            pub transaction choose(flag: bool) -> u32 {
                let n = or_else({ probe(flag) }, { 0 });
                write(d, read(c));
                n
            }
        }
    })
    .unwrap();
    check_plan(&m, infer_with(&m, Mode::Rlar), &[0, 1, 2, 2]);
}

#[test]
fn rlar_excludes_nodes_without_a_proof_for_reads() {
    let m = compile(quote! {
        pub mod m {
            pub shared { a: u32, b: u32, #[growable] jobs: List<u64, 4> }
            pub transaction put() -> u32 {
                write(a, read(b));
                jobs.push_back(1u64);
                0
            }
        }
    })
    .unwrap();
    assert!(!infer(&m).node_heads.is_empty());
    let rlar = infer_with(&m, Mode::Rlar);
    assert_eq!(rlar.fixed, [(0, 0), (1, 0)]);
    assert!(rlar.node_heads.is_empty());
}

#[test]
fn all_aliases_and_fixed_exceptions_use_the_same_physical_partition() {
    let m = records(quote! {
        pub transaction patch(i: u32) -> u32 {
            write(pixels[3 * i + 1].x, 9);
            0
        }
        pub transaction reset() -> u32 { write(pixels[5].y, 0); 0 }
    });
    check_plan(&m, infer(&m), &[0, 1, 0, 0, 4, 0, 0, 0, 1, 1, 10, 1, 1, 13]);
    let m = records(quote! {
        pub transaction touch(i: u32) -> u32 { write(pixels[i].x, 0); 0 }
    });
    check_plan(&m, infer(&m), &[0, 1, 2, 0, 4, 0, 6, 0, 8, 1, 10, 1, 12, 1]);
    let m = records(quote! {
        pub transaction touch(i: u32) -> u32 { write(pixels[i].x, 0); 0 }
        pub transaction replace(p: Pixel) -> u32 { write(pixels[1], p); 0 }
        pub transaction patch() -> u32 { write(pixels[5].y, 0); 0 }
    });
    check_plan(
        &m,
        infer(&m),
        &[0, 1, 2, 0, 4, 5, 6, 0, 8, 1, 10, 1, 12, 13],
    );
}

#[test]
fn an_unrelated_field_preserves_the_affine_partition_of_its_siblings() {
    for put in [
        quote!(write(a[2*i].x, 1);),
        quote!(write(a[2*i], S { x: 1, y: 0 });),
    ] {
        check(
            quote! {
                pub mod m {
                    pub struct S { x: u32, y: u32 }
                    pub shared { a: [S; 6], b: [u32; 6] }
                    pub transaction put(i: u32) -> u32 { #put write(b[2*i], 2); 0 }
                    pub transaction patch(j: u32) -> u32 { write(a[j].y, 3); 0 }
                }
            },
            &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 0, 13, 4, 15, 8, 17],
        );
    }
}

#[test]
fn matching_lanes_do_not_prove_equal_rows() {
    for pair in [
        quote!(write(a[2*i], 1); write(a[2*j + 1], 2);),
        quote!(write(a[2*i + 1], 1); write(a[2*i + 2], 2);),
        quote!(write(a[2*i + j], 1); write(a[2*i + j + 1], 2);),
        quote!(write(a[2*i], 1); write(a[2*i + 1], 2); write(a[j], 3);),
        quote!(write(a[2*i], 1); write(a[(i * 2147483649) * 2 + 1], 2);),
        quote!(write(a[2*i], 1); write(a[(i << 1) + 1], 2);),
    ] {
        check(
            quote! {
                pub mod m {
                    pub shared { a: [u32; 6] }
                    pub transaction set(i: u32, j: u32) -> u32 { #pair 0 }
                }
            },
            &[0, 1, 2, 3, 4, 5],
        );
    }
}

#[test]
fn partial_iterations_do_not_license_an_entire_span() {
    for body in [
        quote!(for k in 0..bounded(n, 2) {
            write(a[2 * i + k], 1);
        }),
        quote!(for k in 0..bounded(2, 2) {
            write(a[2 * i + k], 1);
            if k == n {
                break;
            }
        }),
        quote!(for k in 0..bounded(2, 2) {
            if k == n {
                return 1;
            }
            write(a[2 * i + k], 1);
        }),
        quote!(for k in 0..bounded(2, 2) {
            if k == n {
                write(a[2 * i + k], 1);
            }
        }),
        quote!(j = n; for k in 0..bounded(2, 2) {
            write(a[2*i + j], 1); j = j + 1;
        }),
    ] {
        check(
            quote! {
                pub mod m {
                    pub shared { h: [u32; 2], a: [u32; 4] }
                    pub transaction set(i: u32, n: u32) -> u32 {
                        local { j: u32 = n }
                        write(h[i], 1);
                        #body
                        0
                    }
                }
            },
            &[0, 1, 2, 3, 4, 5],
        );
    }
}

#[test]
fn large_spans_keep_sparse_columns_and_bound_host_expansion() {
    for n in [64u32, 65, 32768] {
        let len = n * 10000;
        let m = compile(quote! {
            pub mod m {
                pub shared { h: [u32; 10000], a: [u32; #len] }
                pub transaction set(i: u32) -> u32 {
                    write(h[i], 1);
                    for k in 0..bounded(#n, #n) { write(a[#n*i + k], 1); }
                    0
                }
            }
        })
        .unwrap();
        let plan = infer(&m);
        if n == 64 {
            assert!(plan.fixed.is_empty());
            assert_eq!(plan.repeated.len(), 1);
            assert_eq!(plan.repeated[0].len(), 65);
            assert_eq!(
                plan.repeated[0][1],
                Column {
                    base: 10000,
                    stride: 64,
                    rows: 10000
                }
            );
        } else {
            assert!(!plan.has_pairs());
        }
    }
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
fn read_only_layouts_need_no_table() {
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
            pub shared { #[growable] events: List<u64, 5> }
            pub transaction peek() -> u64 { events.peek_front() }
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

#[test]
fn mutable_indices_are_dynamic_and_break_can_publish_a_prefix() {
    check(
        quote! {
            pub mod m {
                pub shared { a: [u32; 2], b: [u32; 2], c: [u32; 2], d: [u32; 2], e: [u32; 2] }
                pub transaction put(n: u32) -> u32 {
                    local { row: u32 = 0 }
                    for i in 0..bounded(n, 2) {
                        write(a[row], 1);
                        write(b[row], 2);
                        write(c[0], 3);
                        if i == 1 { break; }
                        write(d[row], 4);
                        row = row + 1;
                    }
                    write(e[row], 5);
                    row
                }
            }
        },
        &[0, 1, 0, 1, 4, 5, 6, 7, 8, 9],
    );
}

#[test]
fn growable_layout_preserves_prefix_groups_without_grouping_pool_metadata() {
    let m = compile(quote! {
        pub mod m {
            pub shared {
                fixed: List<u64, 3>, a: u32, b: u32,
                #[growable] events: List<u64, 5>,
                x: [u32; 3], y: [u32; 3],
            }
            pub transaction put(i: u32) -> u32 {
                fixed.push_back(1u64);
                write(a, 1); write(b, 2); write(x[i], 3); write(y[i], 4); events.len()
            }
        }
    })
    .unwrap();
    let plan = infer(&m);
    assert_eq!(plan.fixed, [(3, 3), (4, 3)]);
    assert_eq!(plan.repeated.len(), 1);
    assert_eq!(
        plan.repeated[0].iter().map(|c| c.base).collect::<Vec<_>>(),
        [8, 11]
    );
    assert!(plan.node_heads.is_empty());
    assert!(emit(&m, &quote!(::stm)).1);
}

#[test]
fn prefix_and_dynamic_groups_coexist_and_node_splits_do_not_affect_the_prefix() {
    let module = |extra: TokenStream, push: TokenStream| {
        compile(quote! {
            pub mod m {
                pub shared { a: u64, #[growable] jobs: List<u64, 4>, #extra }
                pub transaction put() -> u32 {
                    write(a, 1u64); jobs.push_back(2u64); #push jobs.len()
                }
            }
        })
        .unwrap()
    };
    let m = module(quote!(), quote!());
    let plan = infer(&m);
    assert_eq!(plan.fixed, [(0, 0), (1, 0)]);
    assert_eq!(plan.node_heads, [0, 1, 2, 3, 3, 5, 6]);
    // A single word in the same position splits the two-word list.
    let split = module(
        quote!(#[growable] tags: List<u32, 4>),
        quote!(tags.push_back(1);),
    );
    let split_plan = infer(&split);
    assert_eq!(split_plan.fixed, plan.fixed);
    assert!(split_plan.node_heads.is_empty());
    assert!(emit(&split, &quote!(::stm)).1);
}

fn node_plan(fields: TokenStream, body: TokenStream) -> Vec<usize> {
    let m = compile(quote! {
        pub mod m {
            pub struct Record { x: u32, y: u64 }
            pub shared { #fields }
            pub transaction put(item: Record) -> u32 { #body 0 }
        }
    })
    .unwrap();
    let heads = infer(&m).node_heads;
    let (marker, grouping) = emit(&m, &quote!(::stm));
    assert_eq!(grouping, !heads.is_empty());
    assert_eq!(marker.to_string().contains("NODE_HEADS"), grouping);
    if grouping {
        assert_eq!(heads.len(), m.store.layout().2 as usize + 3);
        assert!(heads.iter().enumerate().any(|(i, &head)| head < i));
        for (i, &head) in heads.iter().enumerate() {
            assert!(head <= i);
            assert_eq!(heads[head], head);
        }
    }
    heads
}

#[test]
fn moves_into_growable_blocks_and_lists_have_independent_item_groups() {
    for kind in [quote!(Queue), quote!(Deque)] {
        let heads = node_plan(
            quote!(src: Queue<u64, 2>, #[growable] dst: #kind<u64, 3>),
            quote!(src.push_back(1u64); src.move_to(dst);),
        );
        assert_eq!(heads, [0, 1, 2, 3, 4, 5, 5, 7, 7, 9, 9, 11, 12]);
    }
    let lists = |capacity: u32| {
        node_plan(
            quote!(#[growable] src: List<Record, #capacity>, #[growable] dst: List<Record, 3>),
            quote!(src.push_front(item); src.move_to(dst, 0, 1);),
        )
    };
    assert_eq!(lists(1), [0, 1, 2, 3, 3, 3, 6, 7]);
    assert_eq!(lists(1), lists(1_000_000));
}

#[test]
fn tree_leaf_and_internal_updates_split_the_same_physical_entry() {
    let map = node_plan(
        quote!(#[growable] entries: Map<u64, Record, 32>),
        quote!(entries.insert(1u64, item); entries.remove(1u64);),
    );
    for i in 0..4 {
        let k = 3 + i * 5;
        assert_eq!(&map[k..k + 5], [k, k, k + 2, k + 3, k + 3]);
    }
    assert!(
        node_plan(
            quote!(#[growable] entries: Map<u32, u64, 32>),
            quote!(entries.insert(1, 1u64);),
        )
        .is_empty()
    );
    let set = node_plan(
        quote!(#[growable] keys: Set<u64, 32>),
        quote!(keys.insert(1u64);),
    );
    assert_eq!(
        set,
        [0, 1, 2, 3, 3, 5, 6, 6, 8, 9, 9, 11, 12, 12, 14, 15, 16]
    );
}

#[test]
fn recycled_nodes_respect_every_owners_write_boundaries() {
    let heads = node_plan(
        quote! {
            #[growable] entries: Map<u64, Record, 100>,
            #[growable(initial=1)] queue: Queue<Record, 3>,
            #[growable] list: List<Record, 4>,
        },
        quote! {
            list.push_back(item);
            list.pop_front();
            queue.push_back(item);
            entries.insert(1u64, item);
        },
    );
    // The list ends in the middle of the first queue item. The queue's
    // header also aliases the first map key. Both must split these groups.
    assert_eq!(&heads[..8], [0, 1, 2, 3, 4, 5, 6, 6]);
    let write = |range: std::ops::Range<usize>| {
        for (slot, head) in heads.iter().enumerate() {
            assert_eq!(
                range.contains(&slot),
                range.contains(head),
                "{range:?} at {slot}"
            );
        }
    };
    for slot in [0, 1, 2, 3, 4, 23, 24] {
        write(slot..slot + 1);
    }
    write(1..23); // allocation
    write(3..6); // list
    for slot in [5, 8, 11] {
        write(slot..slot + 3);
    }
    for key in [3, 8, 13, 18] {
        write(key..key + 2); // separator
        write(key + 2..key + 3); // child
        write(key + 2..key + 5); // replacement
        write(key..key + 5); // copy
    }
}

#[test]
fn indexed_writes_split_only_independently_writable_deque_parts() {
    let fields = quote!(#[growable] d: Deque<[Record; 2], 1>);
    let heads = |effect: TokenStream| node_plan(fields.clone(), effect);
    assert!(heads(quote!(read(d[0][0].y);)).is_empty());
    let whole = [0, 1, 2, 3, 4, 5, 5, 5, 5, 5, 5, 11, 12];
    assert_eq!(
        heads(quote!(d.push_back([item; 2]); read(d[0][1].x);)),
        whole
    );
    assert_eq!(heads(quote!(write(d[0], [item; 2]);)), whole);
    assert_eq!(
        heads(quote!(write(d[0][1], item);)),
        [0, 1, 2, 3, 4, 5, 5, 5, 8, 8, 8, 11, 12]
    );
    let parts = [0, 1, 2, 3, 4, 5, 6, 6, 8, 9, 9, 11, 12];
    assert_eq!(heads(quote!(write(d[0][1].y, item.y);)), parts);
    assert_eq!(
        heads(quote! {
            d.push_back([item; 2]);
            write(d[0], [item; 2]);
            write(d[0][0], item);
            write(d[0][0].x, 1);
            write(d[0][0].y, 2u64);
        }),
        parts
    );
}

#[test]
fn indexed_cuts_apply_to_every_slot_and_to_other_owners_of_the_same_node() {
    let heads = node_plan(
        quote! {
            #[growable] d: Deque<[Record; 2], 3>,
            #[growable] other: Queue<u32, 2>,
        },
        quote! {
            d.push_back([item; 2]);
            write(d[0][1].x, 1);
            other.push_back(2);
        },
    );
    // The shorter owner's second item ends midway through the first y.
    assert_eq!(&heads[..8], [0, 1, 2, 3, 4, 5, 6, 7]);
    for start in [8, 11, 14, 17, 20] {
        assert_eq!(&heads[start..start + 3], [start, start + 1, start + 1]);
    }
    assert_eq!(&heads[23..], [23, 24]);
    // A single-word projection can also remove the last possible group.
    assert!(
        node_plan(
            quote!(#[growable] d: Deque<[u32; 4], 2>),
            quote!(write(d[0][0], 1);),
        )
        .is_empty()
    );
}

#[test]
fn indexed_fields_in_helpers_and_alternatives_leave_metadata_and_rlar_ungrouped() {
    let m = compile(quote! {
        pub mod m {
            pub struct Row { a: u32, b: u64, c: u32, d: u32 }
            pub shared {
                #[growable] rows: Deque<Row, 2>,
                prefix: u64,
                fixed: Deque<Row, 1>,
            }
            fn update(i: u32) -> u32 { write(rows[i].b, 1u64); i }
            pub transaction run(i: u32) -> u32 {
                write(prefix, 1u64);
                write(fixed[0].c, i);
                or_else({retry();}, {update(i)})
            }
        }
    })
    .unwrap();
    for mode in [Mode::Writers, Mode::Legacy, Mode::Rlar] {
        let plan = infer_with(&m, mode);
        assert_eq!(plan.fixed, [(7, 7), (8, 7)]);
        assert!(plan.repeated.is_empty());
        if mode == Mode::Rlar {
            assert!(plan.node_heads.is_empty());
        } else {
            // Both boundaries of b must be cut. The unprojected c and d
            // fields may still share a version in each slot.
            assert_eq!(
                plan.node_heads,
                [0, 1, 2, 3, 4, 5, 6, 6, 8, 8, 10, 11, 11, 13, 13, 15, 16]
            );
        }
    }
}

#[test]
fn indexed_projections_from_different_owners_intersect_and_unknown_ones_disable_sharing() {
    let mut m = compile(quote! {
        pub mod m {
            pub struct A { first: u32, second: u64, third: u32 }
            pub struct B { first: u64, second: u32, third: u32 }
            pub shared {
                #[growable] a: Deque<A, 1>,
                #[growable] b: Deque<B, 1>,
            }
            pub transaction one(i: u32) -> u32 { write(a[i].first, i); i }
            pub transaction two(i: u32) -> u32 { write(b[i].first, 1u64); i }
        }
    })
    .unwrap();
    // Different widths for the same field ordinal split both prefixes.
    assert_eq!(infer(&m).node_heads, [0, 1, 2, 3, 4, 5, 6, 7, 7, 9, 10]);
    let Step::Call(op, _) = &mut m.transactions[0].code[1] else {
        panic!("expected indexed write");
    };
    op.method = Method::DequeWrite {
        inner: false,
        field: Some(10),
    };
    assert!(infer(&m).node_heads.is_empty());
}
