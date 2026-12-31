use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use ichor_ast::Item;
use ichor_codegen::{CodegenOptions, ExecCommandExt};
use ichor_manifest::{Lockfile, PackageGraph, ResolveOptions, LOCKFILE_FILENAME};
use ichor_mir::{BasicBlock, LocalDecl, MirFunction, MirProgram, MirStmt, Operand, Terminator};
use ichor_span::{Diagnostic, Span};
use ichor_typeck::Type;

use crate::{
    check_file_with_graph_and_options, check_program_capabilities, compile_file_with_graph,
    discover_source_files, load_program_with_imports, CheckOptions, CompileOptions, PhaseTimings,
};

pub const TEST_REPORT_SCHEMA_VERSION: &str = "1.0.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestOutputFormat {
    Pretty,
    Json,
}

impl TestOutputFormat {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "pretty" => Ok(Self::Pretty),
            "json" => Ok(Self::Json),
            other => Err(format!(
                "invalid `--format` value `{}` (expected `pretty` or `json`)",
                other
            )),
        }
    }
}

#[derive(Debug, Clone)]
pub enum TestTarget {
    /// A single `.ichor` source file.
    File(PathBuf),
    /// A directory containing `.ichor` source files (no `ichor.toml` required).
    Directory(PathBuf),
    /// A package or workspace rooted at `ichor.toml`.
    Manifest(PathBuf),
}

#[derive(Debug, Clone)]
pub struct TestRunOptions {
    pub filter: Option<String>,
    pub package: Option<String>,
    pub ignored_only: bool,
    pub include_ignored: bool,
    pub nocapture: bool,
    pub jobs: usize,
    pub format: TestOutputFormat,
    pub list_only: bool,
    pub compile_options: CompileOptions,
    pub resolve_options: ResolveOptions,
}

impl Default for TestRunOptions {
    fn default() -> Self {
        let default_jobs = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self {
            filter: None,
            package: None,
            ignored_only: false,
            include_ignored: false,
            nocapture: false,
            jobs: default_jobs,
            format: TestOutputFormat::Pretty,
            list_only: false,
            compile_options: CompileOptions::default(),
            resolve_options: ResolveOptions::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestCaseStatus {
    Passed,
    Failed,
    Ignored,
}

impl TestCaseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TestCaseStatus::Passed => "passed",
            TestCaseStatus::Failed => "failed",
            TestCaseStatus::Ignored => "ignored",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TestCaseResult {
    pub name: String,
    pub file: String,
    pub status: TestCaseStatus,
    pub should_panic: bool,
    pub ignored: bool,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TestRunSummary {
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    pub filtered_out: usize,
    pub duration_ms: u64,
}

#[derive(Debug, Clone)]
pub struct TestRunReport {
    pub schema_version: String,
    pub status: String,
    pub summary: TestRunSummary,
    pub tests: Vec<TestCaseResult>,
    pub members_processed: Vec<String>,
    pub lockfile_path: Option<PathBuf>,
    pub legacy_binaries_passed: usize,
}

#[derive(Debug)]
pub enum TestRunError {
    /// Harness / environment / invalid target error (CLI exit code 2).
    Harness(String),
    /// Compiler diagnostics when building/checking a test target (CLI exit code 1).
    Compile {
        file: PathBuf,
        diagnostics: Vec<Diagnostic>,
    },
}

#[derive(Debug, Clone)]
struct DiscoveredUnitTest {
    display_name: String,
    fn_name: String,
    file_path: PathBuf,
    should_panic: bool,
    should_panic_expected: Option<String>,
    ignored: bool,
    return_type_is_i64: bool,
}

#[derive(Debug, Clone)]
struct DiscoveredLegacyBinary {
    display_name: String,
    file_path: PathBuf,
}

enum ExecutionTask {
    Unit {
        test: DiscoveredUnitTest,
        base_mir: MirProgram,
        compile_options: CompileOptions,
    },
    LegacyBinary {
        test: DiscoveredLegacyBinary,
        compile_options: CompileOptions,
        manifest_path: Option<PathBuf>,
        resolve_options: ResolveOptions,
    },
}

static TEMP_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

fn make_isolated_test_dir(tag: &str) -> Result<PathBuf, String> {
    let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let sanitized: String = tag
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .take(40)
        .collect();
    let dir = std::env::temp_dir().join(format!("ichor_test_{}_{}_{}", pid, seq, sanitized));
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("failed to create isolated test dir `{}`: {}", dir.display(), e))?;
    Ok(dir)
}

fn discover_ichor_files_in_dir(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    fn walk(d: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
        let entries = std::fs::read_dir(d)
            .map_err(|e| format!("failed to read directory `{}`: {}", d.display(), e))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("failed to read directory entry: {}", e))?;
            let path = entry.path();
            if path.is_dir() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if matches!(name, "target" | ".git" | ".ichor-cache" | "node_modules") {
                    continue;
                }
                walk(&path, out)?;
            } else if crate::is_ichor_source_path(&path) {
                out.push(path);
            }
        }
        Ok(())
    }
    walk(dir, &mut files)?;
    files.sort();
    Ok(files)
}

/// Discovers `#[test]` functions declared directly in `file_path` (excluding imported modules).
fn discover_unit_tests_in_file(
    file_path: &Path,
    prefix: &str,
) -> Result<(Vec<DiscoveredUnitTest>, bool), TestRunError> {
    let source = crate::load_source_file(file_path).map_err(TestRunError::Harness)?;
    let file_str = file_path.display().to_string();
    let tokens = ichor_lexer::lex(&source).map_err(|diags| TestRunError::Compile {
        file: file_path.to_path_buf(),
        diagnostics: diags.into_iter().map(|d| d.with_file(&file_str)).collect(),
    })?;
    let prog = ichor_parser::parse(&tokens).map_err(|diags| TestRunError::Compile {
        file: file_path.to_path_buf(),
        diagnostics: diags.into_iter().map(|d| d.with_file(&file_str)).collect(),
    })?;

    let mut tests = Vec::new();
    let mut has_main = false;
    for item in &prog.items {
        if let Item::Function(f) = item {
            if f.name == "main" {
                has_main = true;
            }
            if f.is_test() {
                let return_type_is_i64 = matches!(
                    &f.return_type,
                    Some(te) if matches!(&te.kind, ichor_ast::TypeExprKind::Named(n) if n == "i64")
                );
                let display_name = if prefix.is_empty() {
                    f.name.clone()
                } else {
                    format!("{}::{}", prefix, f.name)
                };
                tests.push(DiscoveredUnitTest {
                    display_name,
                    fn_name: f.name.clone(),
                    file_path: file_path.to_path_buf(),
                    should_panic: f.is_should_panic(),
                    should_panic_expected: f.should_panic_expected().map(|s| s.to_string()),
                    ignored: f.is_ignored(),
                    return_type_is_i64,
                });
            }
        }
    }
    Ok((tests, has_main))
}

fn compile_base_mir_for_file(
    file_path: &Path,
    graph: Option<&PackageGraph>,
    opt_level: u8,
    overflow_checks: bool,
) -> Result<MirProgram, TestRunError> {
    let mut timings = PhaseTimings::default();
    let (ast, origins, _) =
        load_program_with_imports(file_path, graph, true, &mut timings).map_err(|diags| {
            TestRunError::Compile {
                file: file_path.to_path_buf(),
                diagnostics: diags,
            }
        })?;
    if let Some(g) = graph {
        check_program_capabilities(&ast, &origins, g).map_err(|diags| TestRunError::Compile {
            file: file_path.to_path_buf(),
            diagnostics: diags,
        })?;
    }
    let file_str = file_path.display().to_string();
    let typed = ichor_typeck::check_program(&ast).map_err(|diags| TestRunError::Compile {
        file: file_path.to_path_buf(),
        diagnostics: diags.into_iter().map(|d| d.with_file(&file_str)).collect(),
    })?;
    ichor_borrowck::check_borrows(&ast, &typed).map_err(|diags| TestRunError::Compile {
        file: file_path.to_path_buf(),
        diagnostics: diags.into_iter().map(|d| d.with_file(&file_str)).collect(),
    })?;
    let mut mir = ichor_mir::lower_program(&ast, &typed);
    ichor_mir::optimize_mir_with_config(
        &mut mir,
        ichor_mir::MirOptConfig {
            opt_level,
            overflow_checks,
        },
    );
    // Rename any user `fn main` so we can synthesize a fresh test harness `fn main`.
    for func in &mut mir.functions {
        if func.name == "main" {
            func.name = "__ichor_user_main".to_string();
        }
    }
    Ok(mir)
}

fn synthesize_test_main(base_mir: &MirProgram, test: &DiscoveredUnitTest) -> MirProgram {
    let mut mir = base_mir.clone();
    let (ret_ty, locals, stmts, terminator) = if test.return_type_is_i64 {
        (
            Type::I64,
            vec![LocalDecl {
                id: 0,
                name: "_0".to_string(),
                ty: Type::I64,
                alias: Default::default(),
            }],
            vec![MirStmt::Call {
                dest: Some(0),
                callee: test.fn_name.clone(),
                args: Vec::new(),
            }],
            Terminator::Return(Some(Operand::Copy(ichor_mir::Place::Local(0)))),
        )
    } else {
        (
            Type::Unit,
            vec![LocalDecl {
                id: 0,
                name: "_0".to_string(),
                ty: Type::Unit,
                alias: Default::default(),
            }],
            vec![MirStmt::Call {
                dest: None,
                callee: test.fn_name.clone(),
                args: Vec::new(),
            }],
            Terminator::Return(None),
        )
    };

    mir.functions.push(MirFunction {
        name: "main".to_string(),
        params: Vec::new(),
        return_type: ret_ty,
        multiversion: None,
        fast_math: false,
        locals,
        blocks: vec![BasicBlock {
            id: 0,
            stmts,
            terminator,
            is_loop_header: false,
            loop_latch_target: None,
        }],
    });
    mir
}

fn execute_unit_test(
    test: &DiscoveredUnitTest,
    base_mir: &MirProgram,
    compile_options: &CompileOptions,
) -> TestCaseResult {
    let start = Instant::now();
    let file_str = test.file_path.display().to_string();
    let tmp_dir = match make_isolated_test_dir(&test.display_name) {
        Ok(d) => d,
        Err(e) => {
            return TestCaseResult {
                name: test.display_name.clone(),
                file: file_str,
                status: TestCaseStatus::Failed,
                should_panic: test.should_panic,
                ignored: false,
                duration_ms: start.elapsed().as_millis() as u64,
                stdout: String::new(),
                stderr: String::new(),
                message: Some(e),
            };
        }
    };

    let bin_path = tmp_dir.join("test_bin");
    let mir = synthesize_test_main(base_mir, test);
    let cg_opts = CodegenOptions {
        backend: compile_options.backend,
        opt_level: compile_options.opt_level,
        lto: compile_options.lto,
        pgo: compile_options.pgo.clone(),
        target: compile_options.target.clone(),
        linker: compile_options.linker.clone(),
        sanitizer: compile_options.sanitizer,
        overflow_checks: compile_options.overflow_checks,
        codegen_units: None,
        thinlto_cache_dir: None,
        link_options: compile_options.link_options.clone(),
    };

    if let Err(diag) = ichor_codegen::compile_to_executable(&mir, &bin_path, cg_opts) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return TestCaseResult {
            name: test.display_name.clone(),
            file: file_str,
            status: TestCaseStatus::Failed,
            should_panic: test.should_panic,
            ignored: false,
            duration_ms: start.elapsed().as_millis() as u64,
            stdout: String::new(),
            stderr: String::new(),
            message: Some(format!("codegen failed: {}", diag.message)),
        };
    }

    let output = Command::new(&bin_path).current_dir(&tmp_dir).output_retry();
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let duration_ms = start.elapsed().as_millis() as u64;

    match output {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            let exited_zero = out.status.success();
            let (status, message) = if test.should_panic {
                if exited_zero {
                    (
                        TestCaseStatus::Failed,
                        Some("test did not panic as expected".to_string()),
                    )
                } else if let Some(ref expected) = test.should_panic_expected {
                    if stderr.contains(expected.as_str()) || stdout.contains(expected.as_str()) {
                        (TestCaseStatus::Passed, None)
                    } else {
                        (
                            TestCaseStatus::Failed,
                            Some(format!(
                                "panic output did not contain expected substring `{}`",
                                expected
                            )),
                        )
                    }
                } else {
                    (TestCaseStatus::Passed, None)
                }
            } else if exited_zero {
                (TestCaseStatus::Passed, None)
            } else {
                (
                    TestCaseStatus::Failed,
                    Some(format!(
                        "test exited with non-zero status {:?}",
                        out.status.code()
                    )),
                )
            };
            TestCaseResult {
                name: test.display_name.clone(),
                file: file_str,
                status,
                should_panic: test.should_panic,
                ignored: false,
                duration_ms,
                stdout,
                stderr,
                message,
            }
        }
        Err(e) => TestCaseResult {
            name: test.display_name.clone(),
            file: file_str,
            status: TestCaseStatus::Failed,
            should_panic: test.should_panic,
            ignored: false,
            duration_ms,
            stdout: String::new(),
            stderr: String::new(),
            message: Some(format!("failed to execute test binary: {}", e)),
        },
    }
}

fn execute_legacy_binary(
    test: &DiscoveredLegacyBinary,
    compile_options: &CompileOptions,
    manifest_path: Option<&Path>,
    resolve_options: &ResolveOptions,
) -> TestCaseResult {
    let start = Instant::now();
    let file_str = test.file_path.display().to_string();
    let tmp_dir = match make_isolated_test_dir(&test.display_name) {
        Ok(d) => d,
        Err(e) => {
            return TestCaseResult {
                name: test.display_name.clone(),
                file: file_str,
                status: TestCaseStatus::Failed,
                should_panic: false,
                ignored: false,
                duration_ms: start.elapsed().as_millis() as u64,
                stdout: String::new(),
                stderr: String::new(),
                message: Some(e),
            };
        }
    };

    let graph = manifest_path.and_then(|mp| {
        let mut dev_resolve = resolve_options.clone();
        dev_resolve.include_dev = true;
        PackageGraph::resolve_with_options(mp, &dev_resolve).ok()
    });

    let bin_path = tmp_dir.join("test_bin");
    let mut opts = compile_options.clone();
    opts.output_path = Some(bin_path.clone());
    opts.test_mode = true;

    if let Err(diags) = compile_file_with_graph(&test.file_path, &opts, graph.as_ref()) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let msg = diags
            .iter()
            .map(|d| format!("[{}] {}", d.code, d.message))
            .collect::<Vec<_>>()
            .join("; ");
        return TestCaseResult {
            name: test.display_name.clone(),
            file: file_str,
            status: TestCaseStatus::Failed,
            should_panic: false,
            ignored: false,
            duration_ms: start.elapsed().as_millis() as u64,
            stdout: String::new(),
            stderr: String::new(),
            message: Some(msg),
        };
    }

    let output = Command::new(&bin_path).current_dir(&tmp_dir).output_retry();
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let duration_ms = start.elapsed().as_millis() as u64;

    match output {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            let (status, message) = if out.status.success() {
                (TestCaseStatus::Passed, None)
            } else {
                (
                    TestCaseStatus::Failed,
                    Some(format!(
                        "test `{}` exited with non-zero status {:?}",
                        test.display_name,
                        out.status.code()
                    )),
                )
            };
            TestCaseResult {
                name: test.display_name.clone(),
                file: file_str,
                status,
                should_panic: false,
                ignored: false,
                duration_ms,
                stdout,
                stderr,
                message,
            }
        }
        Err(e) => TestCaseResult {
            name: test.display_name.clone(),
            file: file_str,
            status: TestCaseStatus::Failed,
            should_panic: false,
            ignored: false,
            duration_ms,
            stdout: String::new(),
            stderr: String::new(),
            message: Some(format!("failed to execute test `{}`: {}", test.display_name, e)),
        },
    }
}

fn matches_filter(name: &str, filter: Option<&str>) -> bool {
    match filter {
        None => true,
        Some(pat) => name.contains(pat),
    }
}

/// Discovers and executes `.ichor` unit (`#[test]`) and integration (`tests/*.ichor`) tests
/// in parallel with isolated per-test temporary directories.
pub fn run_tests(
    target: &TestTarget,
    options: &TestRunOptions,
) -> Result<TestRunReport, TestRunError> {
    if options.jobs == 0 {
        return Err(TestRunError::Harness(
            "`--jobs` must be a positive integer".to_string(),
        ));
    }

    let total_start = Instant::now();
    let mut members_processed = Vec::new();
    let mut lockfile_path: Option<PathBuf> = None;

    // Collect (prefix, file_path, is_tests_dir_file) tuples
    let mut file_entries: Vec<(String, PathBuf, bool)> = Vec::new();
    let mut graph_opt: Option<PackageGraph> = None;
    let mut manifest_path_opt: Option<PathBuf> = None;

    match target {
        TestTarget::File(path) => {
            if !path.is_file() {
                return Err(TestRunError::Harness(format!(
                    "test file `{}` does not exist",
                    path.display()
                )));
            }
            if !crate::is_ichor_source_path(path) {
                return Err(TestRunError::Harness(format!(
                    "test file `{}` must have `.ichor` extension",
                    path.display()
                )));
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("test")
                .to_string();
            file_entries.push((stem, path.clone(), false));
        }
        TestTarget::Directory(dir) => {
            if !dir.is_dir() {
                return Err(TestRunError::Harness(format!(
                    "test directory `{}` does not exist",
                    dir.display()
                )));
            }
            let files = discover_ichor_files_in_dir(dir).map_err(TestRunError::Harness)?;
            for f in files {
                let stem = f
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("test")
                    .to_string();
                let is_tests_dir = f
                    .components()
                    .any(|c| c.as_os_str().to_str() == Some("tests"));
                file_entries.push((stem, f, is_tests_dir));
            }
        }
        TestTarget::Manifest(mp) => {
            if !mp.is_file() {
                return Err(TestRunError::Harness(format!(
                    "manifest `{}` does not exist",
                    mp.display()
                )));
            }
            let mut dev_resolve = options.resolve_options.clone();
            dev_resolve.include_dev = true;
            let graph = PackageGraph::resolve_with_options(mp, &dev_resolve).map_err(|d| {
                TestRunError::Compile {
                    file: mp.clone(),
                    diagnostics: vec![d],
                }
            })?;
            let lock_path = graph.root_dir.join(LOCKFILE_FILENAME);
            if options.resolve_options.locked {
                let lock_src = std::fs::read_to_string(&lock_path).map_err(|_| {
                    TestRunError::Compile {
                        file: lock_path.clone(),
                        diagnostics: vec![Diagnostic::error(
                            "E0504",
                            format!("`--locked` requires `{}` to exist", lock_path.display()),
                            Span::dummy(),
                        )
                        .with_file(lock_path.display().to_string())],
                    }
                })?;
                let lock = Lockfile::parse(&lock_src, &lock_path).map_err(|d| {
                    TestRunError::Compile {
                        file: lock_path.clone(),
                        diagnostics: vec![d],
                    }
                })?;
                lock.verify(&graph, &lock_path).map_err(|diags| {
                    TestRunError::Compile {
                        file: lock_path.clone(),
                        diagnostics: diags,
                    }
                })?;
            } else if !lock_path.is_file() {
                let lock = Lockfile::from_graph(&graph);
                let _ = std::fs::write(&lock_path, lock.to_toml_string());
            }
            lockfile_path = Some(lock_path);

            let targets: Vec<String> = if let Some(ref pkg_name) = options.package {
                if graph.is_workspace {
                    let mut matched = Vec::new();
                    let mut available = Vec::new();
                    for member_id in &graph.workspace_members {
                        if let Some(pkg) = graph.get_package(member_id) {
                            available.push(pkg.name.clone());
                            if pkg.name == *pkg_name || pkg.id == *pkg_name {
                                matched.push(member_id.clone());
                            }
                        }
                    }
                    if matched.is_empty() {
                        return Err(TestRunError::Harness(format!(
                            "package `{}` not found in workspace (available members: {})",
                            pkg_name,
                            available.join(", ")
                        )));
                    }
                    matched
                } else if let Some(root) = graph.root_package() {
                    if root.name != *pkg_name && root.id != *pkg_name {
                        return Err(TestRunError::Harness(format!(
                            "package `{}` not found; root package is `{}`",
                            pkg_name, root.name
                        )));
                    }
                    vec![root.id.clone()]
                } else {
                    return Err(TestRunError::Harness(
                        "manifest has neither `[package]` nor `[workspace]` members".to_string(),
                    ));
                }
            } else if graph.is_workspace {
                graph.workspace_members.clone()
            } else {
                graph
                    .root_package()
                    .map(|p| vec![p.id.clone()])
                    .unwrap_or_default()
            };

            for id in &targets {
                let Some(pkg) = graph.get_package(id) else {
                    continue;
                };
                if pkg.entry_file.is_file() {
                    // Static check entry file even if it has no #[test] items
                    if !options.list_only {
                        check_file_with_graph_and_options(
                            &pkg.entry_file,
                            Some(&graph),
                            &CheckOptions::default(),
                        )
                        .map_err(|diags| TestRunError::Compile {
                            file: pkg.entry_file.clone(),
                            diagnostics: diags,
                        })?;
                    }
                    file_entries.push((pkg.name.clone(), pkg.entry_file.clone(), false));
                }
                let src_dir = pkg.root_dir.join("src");
                if src_dir.is_dir() {
                    if let Ok(src_files) = discover_source_files(&src_dir) {
                        for sf in src_files {
                            if sf != pkg.entry_file {
                                let stem = sf
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("mod");
                                file_entries.push((
                                    format!("{}::{}", pkg.name, stem),
                                    sf,
                                    false,
                                ));
                            }
                        }
                    }
                }
                let tests_dir = pkg.root_dir.join("tests");
                if tests_dir.is_dir() {
                    if let Ok(test_files) = discover_source_files(&tests_dir) {
                        for tf in test_files {
                            let stem = tf
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("test");
                            file_entries.push((
                                format!("{}::{}", pkg.name, stem),
                                tf,
                                true,
                            ));
                        }
                    }
                }
                members_processed.push(pkg.name.clone());
            }
            manifest_path_opt = Some(mp.clone());
            graph_opt = Some(graph);
        }
    }

    // Discover tests across all files
    let mut results: Vec<(usize, TestCaseResult)> = Vec::new();
    let mut tasks: Vec<(usize, ExecutionTask)> = Vec::new();
    let mut filtered_out = 0usize;
    let mut next_order = 0usize;
    let mut legacy_task_indices: Vec<usize> = Vec::new();

    for (prefix, file_path, is_tests_dir_file) in &file_entries {
        let (unit_tests, has_main) = discover_unit_tests_in_file(file_path, prefix)?;

        if !unit_tests.is_empty() {
            // Determine which unit tests will actually execute
            let mut to_run = Vec::new();
            for ut in unit_tests {
                if !matches_filter(&ut.display_name, options.filter.as_deref()) {
                    filtered_out += 1;
                    continue;
                }
                if options.ignored_only && !ut.ignored {
                    filtered_out += 1;
                    continue;
                }
                let order = next_order;
                next_order += 1;

                if options.list_only {
                    results.push((
                        order,
                        TestCaseResult {
                            name: ut.display_name,
                            file: ut.file_path.display().to_string(),
                            status: if ut.ignored {
                                TestCaseStatus::Ignored
                            } else {
                                TestCaseStatus::Passed
                            },
                            should_panic: ut.should_panic,
                            ignored: ut.ignored,
                            duration_ms: 0,
                            stdout: String::new(),
                            stderr: String::new(),
                            message: None,
                        },
                    ));
                    continue;
                }

                if ut.ignored && !options.ignored_only && !options.include_ignored {
                    results.push((
                        order,
                        TestCaseResult {
                            name: ut.display_name,
                            file: ut.file_path.display().to_string(),
                            status: TestCaseStatus::Ignored,
                            should_panic: ut.should_panic,
                            ignored: true,
                            duration_ms: 0,
                            stdout: String::new(),
                            stderr: String::new(),
                            message: None,
                        },
                    ));
                } else {
                    to_run.push((order, ut));
                }
            }

            if !to_run.is_empty() {
                let base_mir = compile_base_mir_for_file(
                    file_path,
                    graph_opt.as_ref(),
                    options.compile_options.opt_level,
                    options.compile_options.overflow_checks_enabled(),
                )?;
                for (order, ut) in to_run {
                    tasks.push((
                        order,
                        ExecutionTask::Unit {
                            test: ut,
                            base_mir: base_mir.clone(),
                            compile_options: options.compile_options.clone(),
                        },
                    ));
                }
            }
        } else if *is_tests_dir_file && has_main {
            if !matches_filter(prefix, options.filter.as_deref()) || options.ignored_only {
                filtered_out += 1;
                continue;
            }
            let order = next_order;
            next_order += 1;
            if options.list_only {
                results.push((
                    order,
                    TestCaseResult {
                        name: prefix.clone(),
                        file: file_path.display().to_string(),
                        status: TestCaseStatus::Passed,
                        should_panic: false,
                        ignored: false,
                        duration_ms: 0,
                        stdout: String::new(),
                        stderr: String::new(),
                        message: None,
                    },
                ));
            } else {
                legacy_task_indices.push(order);
                tasks.push((
                    order,
                    ExecutionTask::LegacyBinary {
                        test: DiscoveredLegacyBinary {
                            display_name: prefix.clone(),
                            file_path: file_path.clone(),
                        },
                        compile_options: options.compile_options.clone(),
                        manifest_path: manifest_path_opt.clone(),
                        resolve_options: options.resolve_options.clone(),
                    },
                ));
            }
        }
    }

    // Execute tasks in parallel using a bounded thread pool of `options.jobs` workers.
    if !tasks.is_empty() {
        let worker_count = options.jobs.min(tasks.len()).max(1);
        let queue = Mutex::new(tasks);
        let completed = Mutex::new(Vec::<(usize, TestCaseResult)>::new());

        std::thread::scope(|s| {
            for _ in 0..worker_count {
                s.spawn(|| loop {
                    let next_item = {
                        let mut q = queue.lock().unwrap();
                        if q.is_empty() {
                            None
                        } else {
                            Some(q.remove(0))
                        }
                    };
                    let Some((order, task)) = next_item else {
                        break;
                    };
                    let res = match task {
                        ExecutionTask::Unit {
                            test,
                            base_mir,
                            compile_options,
                        } => execute_unit_test(&test, &base_mir, &compile_options),
                        ExecutionTask::LegacyBinary {
                            test,
                            compile_options,
                            manifest_path,
                            resolve_options,
                        } => execute_legacy_binary(
                            &test,
                            &compile_options,
                            manifest_path.as_deref(),
                            &resolve_options,
                        ),
                    };
                    completed.lock().unwrap().push((order, res));
                });
            }
        });

        results.extend(completed.into_inner().unwrap());
    }

    // Sort deterministically by discovery order so output order never depends on thread scheduling.
    results.sort_by_key(|(order, _)| *order);

    let mut legacy_binaries_passed = 0usize;
    for (order, res) in &results {
        if legacy_task_indices.contains(order) && res.status == TestCaseStatus::Passed {
            legacy_binaries_passed += 1;
        }
    }

    let tests: Vec<TestCaseResult> = results.into_iter().map(|(_, r)| r).collect();
    let passed = tests
        .iter()
        .filter(|t| t.status == TestCaseStatus::Passed)
        .count();
    let failed = tests
        .iter()
        .filter(|t| t.status == TestCaseStatus::Failed)
        .count();
    let ignored = tests
        .iter()
        .filter(|t| t.status == TestCaseStatus::Ignored)
        .count();

    let summary = TestRunSummary {
        total: tests.len(),
        passed,
        failed,
        ignored,
        filtered_out,
        duration_ms: total_start.elapsed().as_millis() as u64,
    };

    Ok(TestRunReport {
        schema_version: TEST_REPORT_SCHEMA_VERSION.to_string(),
        status: if failed == 0 {
            "ok".to_string()
        } else {
            "failed".to_string()
        },
        summary,
        tests,
        members_processed,
        lockfile_path,
        legacy_binaries_passed,
    })
}

pub fn render_test_report_pretty(report: &TestRunReport, nocapture: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "running {} test{}\n",
        report.summary.total,
        if report.summary.total == 1 { "" } else { "s" }
    ));
    for t in &report.tests {
        let status_label = match t.status {
            TestCaseStatus::Passed if t.should_panic => "ok (should panic)",
            TestCaseStatus::Passed => "ok",
            TestCaseStatus::Failed => "FAILED",
            TestCaseStatus::Ignored => "ignored",
        };
        out.push_str(&format!("test {} ... {}\n", t.name, status_label));
        if nocapture && t.status == TestCaseStatus::Passed {
            if !t.stdout.is_empty() {
                out.push_str(&t.stdout);
                if !t.stdout.ends_with('\n') {
                    out.push('\n');
                }
            }
            if !t.stderr.is_empty() {
                out.push_str(&t.stderr);
                if !t.stderr.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
    }

    let failures: Vec<&TestCaseResult> = report
        .tests
        .iter()
        .filter(|t| t.status == TestCaseStatus::Failed)
        .collect();
    if !failures.is_empty() {
        out.push_str("\nfailures:\n");
        for f in &failures {
            out.push_str(&format!("---- {} ----\n", f.name));
            if let Some(ref msg) = f.message {
                out.push_str(msg);
                out.push('\n');
            }
            if !f.stdout.is_empty() {
                out.push_str("stdout:\n");
                out.push_str(&f.stdout);
                if !f.stdout.ends_with('\n') {
                    out.push('\n');
                }
            }
            if !f.stderr.is_empty() {
                out.push_str("stderr:\n");
                out.push_str(&f.stderr);
                if !f.stderr.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
    }

    out.push_str(&format!(
        "\ntest result: {}. {} passed; {} failed; {} ignored; {} filtered out; finished in {:.2}s\n",
        if report.summary.failed == 0 { "ok" } else { "FAILED" },
        report.summary.passed,
        report.summary.failed,
        report.summary.ignored,
        report.summary.filtered_out,
        report.summary.duration_ms as f64 / 1000.0
    ));

    if !report.members_processed.is_empty() && report.summary.failed == 0 {
        let lock_disp = report
            .lockfile_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| LOCKFILE_FILENAME.to_string());
        out.push_str(&format!(
            "Tested {} package(s): [{}], {} test binary(ies) passed (lockfile: {})\n",
            report.members_processed.len(),
            report.members_processed.join(", "),
            report.legacy_binaries_passed,
            lock_disp
        ));
    }
    out
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn render_test_report_json(report: &TestRunReport) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!(
        "  \"schema_version\": {},\n",
        json_escape(&report.schema_version)
    ));
    out.push_str(&format!("  \"status\": {},\n", json_escape(&report.status)));
    out.push_str("  \"summary\": {\n");
    out.push_str(&format!("    \"total\": {},\n", report.summary.total));
    out.push_str(&format!("    \"passed\": {},\n", report.summary.passed));
    out.push_str(&format!("    \"failed\": {},\n", report.summary.failed));
    out.push_str(&format!("    \"ignored\": {},\n", report.summary.ignored));
    out.push_str(&format!(
        "    \"filtered_out\": {},\n",
        report.summary.filtered_out
    ));
    out.push_str(&format!(
        "    \"duration_ms\": {}\n",
        report.summary.duration_ms
    ));
    out.push_str("  },\n");
    out.push_str("  \"tests\": [\n");
    for (idx, t) in report.tests.iter().enumerate() {
        out.push_str("    {\n");
        out.push_str(&format!("      \"name\": {},\n", json_escape(&t.name)));
        out.push_str(&format!("      \"file\": {},\n", json_escape(&t.file)));
        out.push_str(&format!(
            "      \"status\": {},\n",
            json_escape(t.status.as_str())
        ));
        out.push_str(&format!("      \"should_panic\": {},\n", t.should_panic));
        out.push_str(&format!("      \"ignored\": {},\n", t.ignored));
        out.push_str(&format!("      \"duration_ms\": {},\n", t.duration_ms));
        out.push_str(&format!("      \"stdout\": {},\n", json_escape(&t.stdout)));
        out.push_str(&format!("      \"stderr\": {},\n", json_escape(&t.stderr)));
        match &t.message {
            Some(msg) => out.push_str(&format!("      \"message\": {}\n", json_escape(msg))),
            None => out.push_str("      \"message\": null\n"),
        }
        if idx + 1 < report.tests.len() {
            out.push_str("    },\n");
        } else {
            out.push_str("    }\n");
        }
    }
    out.push_str("  ]\n");
    out.push_str("}\n");
    out
}
