use nova::{check_source, compile_to_nir, run_source_with_output};

fn run_capture(src: &str) -> Result<String, String> {
    let mut buf = Vec::new();
    run_source_with_output("phase5.nv", src, &mut buf)?;
    Ok(String::from_utf8(buf).unwrap().replace("\r\n", "\n"))
}

#[test]
fn parallel_safety_rejects_unsafe_shared_mutations_and_aliases() {
    let direct_reassign = r#"
total = 0
par for i in range(0 to 10):
    total += i
"#;
    let err = check_source("phase5.nv", direct_reassign).unwrap_err();
    assert!(err[0]
        .message
        .contains("cannot mutate shared outer variable"));

    let collection_mutation = r#"
shared_list = [1, 2]
par for item in [3, 4]:
    shared_list.add(item)
"#;
    let err2 = check_source("phase5.nv", collection_mutation).unwrap_err();
    assert!(err2[0].message.contains("mutating method '.add()'"));

    let aliased_mutation = r#"
shared_list = [1, 2]
par for item in [3, 4]:
    alias = shared_list
    alias.add(item)
"#;
    let err3 = check_source("phase5.nv", aliased_mutation).unwrap_err();
    assert!(err3[0].message.contains("mutating method '.add()'"));

    let fn_mutation = r#"
fn push_item(col, v):
    col.add(v)
shared_list = []
par for item in [1, 2]:
    push_item(shared_list, item)
"#;
    let err4 = check_source("phase5.nv", fn_mutation).unwrap_err();
    assert!(err4[0].message.contains("mutates shared collection"));

    let impure_pred = r#"
nums = [1, 2, 3]
c = parallel.count(nums, (x) => print(x) == null)
"#;
    let err5 = check_source("phase5.nv", impure_pred).unwrap_err();
    assert!(err5[0].message.contains("predicate must be pure"));
}

#[test]
fn parallel_for_and_nested_sequential_policy() {
    let src = r#"
fn process(n):
    local = [n, n * 2]
    return local[1]

par for i in range(0 to 5):
    x = process(i)
    if x > 4:
        print(x)

par for i in range(0 to 2) if i == 1:
    par for j in range(0 to 2):
        print(i, j)
"#;
    let out = run_capture(src).unwrap();
    assert_eq!(out, "6\n8\n1 0\n1 1\n");
}

#[test]
fn deterministic_parallel_reductions_and_edge_cases() {
    let src = r#"
nums = [10, 20, 30, 40]
total = parallel.sum(nums)
lowest = parallel.min(nums)
highest = parallel.max(nums)
big_count = parallel.count(nums, (x) => x > 15)
print(total, lowest, highest, big_count)
print(parallel.sum([]), parallel.count([], (x) => x > 0))
"#;
    assert_eq!(run_capture(src).unwrap(), "100 10 40 3\n0 0\n");

    // Bit-for-bit determinism test over >200 floats (multiple 64-item chunks + binary tree merge)
    let mut float_items = Vec::new();
    for i in 1..=220 {
        float_items.push(format!("{}.{}", i, (i * 7) % 97));
    }
    let float_src = format!(
        "xs = [{}]\nprint(parallel.sum(xs))\n",
        float_items.join(", ")
    );
    let first_run = run_capture(&float_src).unwrap();
    for _ in 0..5 {
        assert_eq!(run_capture(&float_src).unwrap(), first_run);
    }

    let empty_min = run_capture("print(parallel.min([]))").unwrap_err();
    assert!(empty_min.contains("EmptyCollectionError"));

    let empty_max = run_capture("print(parallel.max([]))").unwrap_err();
    assert!(empty_max.contains("EmptyCollectionError"));

    let overflow =
        run_capture("xs = [9223372036854775807, 1]\nprint(parallel.sum(xs))").unwrap_err();
    assert!(overflow.contains("OverflowError"));

    let bad_cmp = run_capture("xs = [1, \"two\"]\nprint(parallel.min(xs))").unwrap_err();
    assert!(bad_cmp.contains("TypeError"));
}

#[test]
fn ssa_nir_lowering_and_verification() {
    let src = r#"
fn:ig clamp(x:ig):
    if x < 0:
        return 0
    else:
        return x

x = 10
x = x + 5
y = clamp(x)
nums = [1, 2, 3, 4]
s = parallel.sum(nums)
par for n in nums:
    z = n * 2
"#;
    let nir = compile_to_nir("nir_test.nv", src).unwrap();
    assert!(nir.functions.len() >= 3); // __main, clamp, __par_body_0
}

#[test]
fn nir_optimizer_folds_constants_prunes_dead_branches_and_verifies() {
    let src = r#"
x = 2 + 3 * 4
if true:
    y = x + 1
else:
    y = 9999
print(y)
"#;
    let unopt = nova::nir::lower_program(&nova::check_source("opt.nv", src).unwrap());
    let mut opt = unopt.clone();
    let stats = nova::nir::optimize_module(&mut opt);
    assert!(stats.folded_consts > 0);
    assert!(stats.simplified_branches > 0);
    assert!(stats.removed_dead_blocks > 0);
    nova::nir::verify_module(&opt).expect("optimized NIR must verify");

    let mut interp_out = Vec::new();
    run_source_with_output("opt.nv", src, &mut interp_out).unwrap();
    let jit_out = nova::run_source_jit("opt_jit.nv", src).unwrap();
    assert_eq!(jit_out, String::from_utf8(interp_out).unwrap());
}
