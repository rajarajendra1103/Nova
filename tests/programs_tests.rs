use std::fs;
use std::path::{Path, PathBuf};

use nova::cli::execute;
use nova::{check_file, compile_to_nir, run_source_in_dir};

fn run_program_file(rel: &str) -> Result<String, String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    check_file(&path)?;
    let source = fs::read_to_string(&path).unwrap();
    let _nir = compile_to_nir(rel, &source)?;
    let base_dir = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let mut buf = Vec::new();
    run_source_in_dir(rel, &source, base_dir, &mut buf)?;
    Ok(String::from_utf8(buf).unwrap().replace("\r\n", "\n"))
}

#[test]
fn reference_calculator_program() {
    let out = run_program_file("tests/programs/calculator.nv").unwrap();
    assert_eq!(
        out,
        "\
+ 10 5 = 15.0
/ 10 4 = 2.5
// -7 2 = -4
% -7 2 = 1
/ error: DivisionError - division by zero
? error: ValueError - Unsupported operator: ?
+ error: ValueError - cannot convert 'abc' to f
"
    );
}

#[test]
fn reference_student_management_program() {
    let out = run_program_file("tests/programs/student_management.nv").unwrap();
    assert_eq!(
        out,
        "\
Sorted desc: [94, 85, 72]
Top score: 94 Average: 83.66666666666667
Raja: B (Merit)
Arun: A (Distinction) [Gold]
Kiran: C
"
    );
}

#[test]
fn reference_banking_program() {
    let out = run_program_file("tests/programs/banking.nv").unwrap();
    assert_eq!(
        out,
        "\
deposited 750.0
Blocked: Insufficient funds below minimum balance
Audit balance: 750.0
withdrawn 550.0
"
    );
}

#[test]
fn reference_inventory_program() {
    let out = run_program_file("tests/programs/inventory.nv").unwrap();
    assert_eq!(
        out,
        "\
Featured in stock: [\"mango\"]
Total value: 66.0
Max item value: 45.0
High stock items: 2
Restock needed: [\"banana\"]
"
    );
}

#[test]
fn reference_text_analyzer_program() {
    let out = run_program_file("tests/programs/text_analyzer.nv").unwrap();
    let expected_prefix = "\
Word count: 10
Unique words: 7
Nova count: 3
Contains 'safe': true
Sqrt of unique: 2.6457513110645907
nova -> 3
is -> 2
fast -> 1
clean -> 1
and -> 1
runs -> 1
safe -> 1
";
    assert_eq!(out, expected_prefix);
}

#[test]
fn cli_check_and_run_smoke() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/programs/banking.nv")
        .display()
        .to_string();
    assert_eq!(execute(&["check".into(), path.clone()]), 0);
    assert_eq!(execute(&["run".into(), path]), 0);
    assert_eq!(execute(&["run".into(), "nonexistent.nv".into()]), 1);
}
