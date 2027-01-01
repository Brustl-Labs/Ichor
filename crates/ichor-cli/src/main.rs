use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use ichor_driver::{
    audit_package, build_workspace_with_selection, check_file_with_cache, check_package,
    check_package_with_selection, collect_and_sort, compile_file, compile_package_for_run,
    compile_package_for_run_with_selection, default_output_path, discover_manifest, find_guide,
    format_new_project_summary, load_source_file, map_target, parse_target_feature, pkg_add,
    pkg_audit, pkg_fetch, pkg_info, pkg_init, pkg_lock, pkg_login, pkg_publish, pkg_remove,
    pkg_update, pkg_why, render_diagnostics, render_diagnostics_formatted, render_guide_json,
    render_guide_list_json, render_guide_list_text, render_guide_text, render_map_json,
    render_map_text, render_show_json, render_show_text, render_test_report_json,
    render_test_report_pretty, run_tests, scaffold_new_project, show_symbol, test_single_file,
    toolchain_install, toolchain_pin, toolchain_show, toolchain_verify, unknown_guide_error,
    AddOptions, Backend, CheckOptions, ColorMode, CompileOptions, EmitKind, ExecCommandExt,
    LtoMode, NewProjectOptions, OutputFormat, PgoMode, PublishOptions, RenderOptions,
    ResolveOptions, ScaffoldMode, TargetSelection, TestOutputFormat, TestRunError, TestRunOptions,
    TestTarget, DEFAULT_MAX_ERRORS_PER_FILE, MANIFEST_FILENAME,
};

fn run_test_command(args: &[String]) -> ExitCode {
    let mut target_arg: Option<PathBuf> = None;
    let mut manifest_path_opt: Option<PathBuf> = None;
    let mut workspace_mode = false;
    let mut test_opts = TestRunOptions::default();
    let mut explicit_backend = false;
    let mut explicit_opt = false;
    let mut render_options = RenderOptions::default();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-h" || arg == "--help" {
            println!("Usage: ichor test [path.ichor | dir | --manifest-path <ichor.toml> | --workspace] [OPTIONS]");
            println!();
            println!("Options:");
            println!("  --filter <pattern>       Run only tests whose name contains <pattern>");
            println!("  --ignored                Run only #[ignore] tests"); // SAFETY-REVIEW: CLI help text for Ichor test runner, not a skipped Rust test
            println!("  --include-ignored        Run both normal and #[ignore] tests"); // SAFETY-REVIEW: CLI help text for Ichor test runner, not a skipped Rust test
            println!("  --nocapture              Print test stdout/stderr even when tests pass");
            println!("  --jobs <n>, -j <n>       Maximum number of parallel test workers");
            println!("  --format pretty|json     Output format (default: pretty)");
            println!("  --list                   List discovered tests without executing");
            println!("  --workspace              Test all workspace members");
            println!("  -p, --package <name>     Test only the specified workspace package");
            println!("  --manifest-path <path>   Path to ichor.toml");
            println!("  --backend=<name>         Compiler backend (auto|native|cranelift|llvm|c)");
            println!("  --opt=<0..3>             Optimization level");
            println!("  --release / --dev        Release or dev compilation profile");
            return ExitCode::SUCCESS;
        } else if arg == "--filter" {
            if i + 1 >= args.len() {
                eprintln!("error: `--filter` requires a pattern argument");
                return ExitCode::from(2);
            }
            test_opts.filter = Some(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--filter=") {
            test_opts.filter = Some(val.to_string());
        } else if arg == "--ignored" {
            test_opts.ignored_only = true;
        } else if arg == "--include-ignored" {
            test_opts.include_ignored = true;
        } else if arg == "--nocapture" {
            test_opts.nocapture = true;
        } else if arg == "--list" {
            test_opts.list_only = true;
        } else if arg == "--jobs" || arg == "-j" {
            if i + 1 >= args.len() {
                eprintln!("error: `{}` requires a positive integer argument", arg);
                return ExitCode::from(2);
            }
            match args[i + 1].parse::<usize>() {
                Ok(n) if n > 0 => test_opts.jobs = n,
                _ => {
                    eprintln!(
                        "error: invalid `{}` value `{}` (expected positive integer)",
                        arg,
                        args[i + 1]
                    );
                    return ExitCode::from(2);
                }
            }
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--jobs=") {
            match val.parse::<usize>() {
                Ok(n) if n > 0 => test_opts.jobs = n,
                _ => {
                    eprintln!(
                        "error: invalid `--jobs` value `{}` (expected positive integer)",
                        val
                    );
                    return ExitCode::from(2);
                }
            }
        } else if arg == "--format" {
            if i + 1 >= args.len() {
                eprintln!("error: `--format` requires a format argument (`pretty` or `json`)");
                return ExitCode::from(2);
            }
            match TestOutputFormat::parse(&args[i + 1]) {
                Ok(fmt) => test_opts.format = fmt,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return ExitCode::from(2);
                }
            }
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--format=") {
            match TestOutputFormat::parse(val) {
                Ok(fmt) => test_opts.format = fmt,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return ExitCode::from(2);
                }
            }
        } else if arg == "--workspace" {
            workspace_mode = true;
        } else if arg == "-p" || arg == "--package" {
            if i + 1 >= args.len() {
                eprintln!("error: `{}` requires a package name argument", arg);
                return ExitCode::from(2);
            }
            test_opts.package = Some(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--package=") {
            test_opts.package = Some(val.to_string());
        } else if arg == "--locked" {
            test_opts.resolve_options.locked = true;
        } else if arg == "--offline" {
            test_opts.resolve_options.offline = true;
        } else if arg == "--manifest-path" {
            if i + 1 >= args.len() {
                eprintln!("error: `--manifest-path` requires a path argument");
                return ExitCode::from(2);
            }
            manifest_path_opt = Some(PathBuf::from(&args[i + 1]));
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--manifest-path=") {
            manifest_path_opt = Some(PathBuf::from(val));
        } else if arg == "--release" {
            if !explicit_backend {
                test_opts.compile_options.backend = Backend::Llvm;
            }
            if !explicit_opt {
                test_opts.compile_options.opt_level = 3;
            }
        } else if arg == "--dev" {
            if !explicit_backend {
                test_opts.compile_options.backend = Backend::Cranelift;
            }
            if !explicit_opt {
                test_opts.compile_options.opt_level = 0;
            }
        } else if let Some(val) = arg.strip_prefix("--backend=") {
            explicit_backend = true;
            test_opts.compile_options.backend = match val {
                "auto" => Backend::Auto,
                "native" => Backend::Native,
                "cranelift" => Backend::Cranelift,
                "llvm" => Backend::Llvm,
                "c" => Backend::C,
                _ => {
                    eprintln!(
                        "error: invalid backend `{}` (expected auto|native|cranelift|llvm|c)",
                        val
                    );
                    return ExitCode::from(2);
                }
            };
        } else if let Some(val) = arg.strip_prefix("--opt=") {
            explicit_opt = true;
            match val.parse::<u8>() {
                Ok(lvl) if lvl <= 3 => test_opts.compile_options.opt_level = lvl,
                _ => {
                    eprintln!("error: invalid opt level `{}` (expected 0..=3)", val);
                    return ExitCode::from(2);
                }
            }
        } else if arg == "--linker" {
            if i + 1 >= args.len() {
                eprintln!("error: `--linker` requires a linker name or path argument");
                return ExitCode::from(2);
            }
            test_opts.compile_options.linker = Some(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--linker=") {
            test_opts.compile_options.linker = Some(val.to_string());
        } else if arg == "-l" {
            if i + 1 >= args.len() {
                eprintln!("error: `-l` requires a library name argument");
                return ExitCode::from(2);
            }
            test_opts
                .compile_options
                .link_options
                .libs
                .push(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("-l") {
            test_opts
                .compile_options
                .link_options
                .libs
                .push(val.to_string());
        } else if arg == "-L" {
            if i + 1 >= args.len() {
                eprintln!("error: `-L` requires a library search path argument");
                return ExitCode::from(2);
            }
            test_opts
                .compile_options
                .link_options
                .search_paths
                .push(PathBuf::from(&args[i + 1]));
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("-L") {
            test_opts
                .compile_options
                .link_options
                .search_paths
                .push(PathBuf::from(val));
        } else if arg == "--link-arg" {
            if i + 1 >= args.len() {
                eprintln!("error: `--link-arg` requires an argument");
                return ExitCode::from(2);
            }
            test_opts
                .compile_options
                .link_options
                .extra_args
                .push(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--link-arg=") {
            test_opts
                .compile_options
                .link_options
                .extra_args
                .push(val.to_string());
        } else if arg == "--json" {
            test_opts.format = TestOutputFormat::Json;
        } else if arg == "--color" {
            if i + 1 >= args.len() {
                eprintln!("error: `--color` requires a mode argument (auto|always|never)");
                return ExitCode::from(2);
            }
            match ColorMode::parse(&args[i + 1]) {
                Ok(c) => render_options.color = c,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return ExitCode::from(2);
                }
            }
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--color=") {
            match ColorMode::parse(val) {
                Ok(c) => render_options.color = c,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return ExitCode::from(2);
                }
            }
        } else if arg.starts_with('-') {
            eprintln!("error: unknown option `{}` for `ichor test`", arg);
            return ExitCode::from(2);
        } else if target_arg.is_none() {
            let candidate = PathBuf::from(arg);
            // If it's not an existing path and doesn't look like a file path, treat it as a filter pattern
            // when a manifest or `.ichor` files exist in the current directory.
            if !candidate.exists()
                && test_opts.filter.is_none()
                && !arg.ends_with(".ichor")
                && !arg.ends_with(MANIFEST_FILENAME)
                && !arg.contains('/')
                && !arg.contains('\\')
                && Path::new(MANIFEST_FILENAME).is_file()
            {
                test_opts.filter = Some(arg.to_string());
            } else {
                target_arg = Some(candidate);
            }
        } else if test_opts.filter.is_none() {
            test_opts.filter = Some(arg.to_string());
        } else {
            eprintln!("error: unexpected positional argument `{}`", arg);
            return ExitCode::from(2);
        }
        i += 1;
    }

    let target = if let Some(mp) = manifest_path_opt {
        let resolved = resolve_manifest_arg(Some(mp));
        if !resolved.is_file() {
            eprintln!(
                "error: manifest `{}` not found",
                resolved.display()
            );
            return ExitCode::from(2);
        }
        TestTarget::Manifest(resolved)
    } else if workspace_mode {
        let resolved = resolve_manifest_arg(target_arg);
        if !resolved.is_file() {
            eprintln!(
                "error: workspace manifest `{}` not found",
                resolved.display()
            );
            return ExitCode::from(2);
        }
        TestTarget::Manifest(resolved)
    } else if let Some(p) = target_arg {
        if p.is_file() {
            if p.file_name().and_then(|n| n.to_str()) == Some(MANIFEST_FILENAME) {
                TestTarget::Manifest(p)
            } else {
                TestTarget::File(p)
            }
        } else if p.is_dir() {
            let mp = p.join(MANIFEST_FILENAME);
            if mp.is_file() {
                TestTarget::Manifest(mp)
            } else {
                TestTarget::Directory(p)
            }
        } else {
            eprintln!(
                "error: test target `{}` does not exist",
                p.display()
            );
            return ExitCode::from(2);
        }
    } else {
        let cwd_manifest = PathBuf::from(MANIFEST_FILENAME);
        if cwd_manifest.is_file() {
            TestTarget::Manifest(cwd_manifest)
        } else if let Some(mp) = discover_manifest(Path::new(".")) {
            TestTarget::Manifest(mp)
        } else {
            TestTarget::Directory(PathBuf::from("."))
        }
    };

    match run_tests(&target, &test_opts) {
        Ok(report) => {
            if test_opts.list_only {
                match test_opts.format {
                    TestOutputFormat::Json => {
                        print!("{}", render_test_report_json(&report));
                    }
                    TestOutputFormat::Pretty => {
                        for t in &report.tests {
                            println!("{}: test", t.name);
                        }
                        println!("{} test(s)", report.tests.len());
                    }
                }
                return ExitCode::SUCCESS;
            }
            match test_opts.format {
                TestOutputFormat::Json => {
                    print!("{}", render_test_report_json(&report));
                }
                TestOutputFormat::Pretty => {
                    print!("{}", render_test_report_pretty(&report, test_opts.nocapture));
                }
            }
            if report.summary.failed == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(TestRunError::Harness(msg)) => {
            eprintln!("error: {}", msg);
            ExitCode::from(2)
        }
        Err(TestRunError::Compile { file, diagnostics }) => {
            let src = std::fs::read_to_string(&file).unwrap_or_default();
            let sorted = collect_and_sort(diagnostics, DEFAULT_MAX_ERRORS_PER_FILE);
            eprint!(
                "{}",
                render_diagnostics_formatted(
                    &file.display().to_string(),
                    &src,
                    &sorted,
                    &render_options
                )
            );
            ExitCode::from(1)
        }
    }
}

fn parse_codegen_flag(flag: &str, options: &mut CompileOptions) -> Result<(), String> {
    if let Some(cpu) = flag.strip_prefix("target-cpu=") {
        if cpu.is_empty() {
            return Err("`-C target-cpu=` requires a CPU name (e.g. `native`, `x86-64`)".into());
        }
        options.target.target_cpu = Some(cpu.to_string());
        Ok(())
    } else if let Some(feats) = flag.strip_prefix("target-feature=") {
        if feats.is_empty() {
            return Err(
                "`-C target-feature=` requires a comma-separated feature list (e.g. `+avx2,+fma`)"
                    .into(),
            );
        }
        for tok in feats.split(',') {
            let trimmed = tok.trim();
            if trimmed.is_empty() {
                continue;
            }
            parse_target_feature(trimmed)?;
            options.target.target_features.push(trimmed.to_string());
        }
        Ok(())
    } else if flag == "fast-math" || flag == "fast-math=true" {
        options.target.fast_math = true;
        Ok(())
    } else if flag == "fast-math=false" {
        options.target.fast_math = false;
        Ok(())
    } else if flag == "overflow-checks" || flag == "overflow-checks=true" {
        options.overflow_checks = Some(true);
        Ok(())
    } else if flag == "overflow-checks=false" {
        options.overflow_checks = Some(false);
        Ok(())
    } else if let Some(linker) = flag.strip_prefix("linker=") {
        if linker.trim().is_empty() {
            return Err("`-C linker=` requires a linker name or path (e.g. `mold`, `lld`, `/usr/bin/ld.lld`)".into());
        }
        options.linker = Some(linker.to_string());
        Ok(())
    } else {
        Err(format!(
            "unknown `-C` codegen option `{}` (supported: target-cpu=<cpu>, target-feature=<list>, fast-math, linker=<name|path>)",
            flag
        ))
    }
}

fn print_usage() {
    eprintln!(
        "Ichor Compiler v{} — Fast, memory-safe systems programming language\n",
        env!("CARGO_PKG_VERSION")
    );
    eprintln!(
        "USAGE:\n\
         \tichor new   <path> [--bin|--lib|--workspace] [--name <pkg>] [--force] [--no-agents]\n\
         \tichor guide [topic|list] [--json]\n\
         \tichor map   [path|std] [--sig] [--json]\n\
         \tichor show  <symbol> [--docs] [--source] [--path <dir|file>] [--json]\n\
         \tichor build [file.ichor | --workspace | --manifest-path <ichor.toml>] [OPTIONS]\n\
         \tichor run   [file.ichor | --manifest-path <ichor.toml>] [OPTIONS]\n\
         \tichor check [file.ichor | --workspace | --manifest-path <ichor.toml>] [OPTIONS]\n\
         \tichor test  [file.ichor | --workspace | --manifest-path <ichor.toml>] [OPTIONS]\n\
         \tichor bench [file.ichor | dir | --manifest-path <ichor.toml>] [--iterations <N>] [--warmup <W>] [--json]\n\
         \tichor doc   [path|std] [--out <dir>] [--format markdown|json]\n\
         \tichor fmt   [path...] [--check] [--diff] [--stdin] [--config <path>] [--format text|json]\n\
         \tichor lint  [path...] [--fix [--dry-run]] [--format text|json] [--config <path>]\n\
         \tichor pkg   <init|add|remove|update|lock|fetch|why|info|audit|publish|login> [ARGS]\n\
         \tichor toolchain <pin|install|verify|show> [ARGS]\n\
         \tichor audit [path/to/ichor.toml] [--write-lock]\n\
         \tichor lsp   (starts LSP 3.17 language server over stdio)\n\n\
         OPTIONS:\n\
         \t-o <path>                                 Output executable path\n\
         \t--workspace                               Operate on all workspace members\n\
         \t-p, --package <name>                      Select a specific package in a workspace\n\
         \t--bin <name>                              Select a specific binary target\n\
         \t--example <name>                          Select a specific example target\n\
         \t--manifest-path <path>                    Path to ichor.toml manifest\n\
         \t--locked                                  Assert ichor.lock is up-to-date and checksums match\n\
         \t--offline                                 Run without network access (cache only)\n\
         \t--format=tty|compact|json|sarif           Diagnostic output format (default: tty)\n\
         \t--message-format=human|short|json|sarif   Cargo-compatible diagnostic format alias\n\
         \t--json                                    Shorthand for --format=json\n\
         \t--max-errors=<N>                          Maximum reported errors per file (default: 50)\n\
         \t--color=auto|always|never                 ANSI terminal color mode (default: auto)\n\
         \t--release                                 Release mode (LLVM IR backend, -O3 -march=native)\n\
         \t--dev                                     Dev mode (auto backend: Native ELF64 or Cranelift, -O0; default)\n\
         \t--backend=auto|native|cranelift|llvm|c    Codegen backend (default: auto)\n\
         \t--linker=<name|path>                      Override linker (mold|lld|ld.gold|ld.bfd|/path; env: ICHOR_LINKER)\n\
         \t-l <lib>                                  Link external C/POSIX library (repeatable)\n\
         \t-L <dir>                                  Add library search path for external FFI libraries (repeatable)\n\
         \t--link-arg=<arg>                          Pass raw argument directly to the linker driver (repeatable)\n\
         \t--opt=0|1|2|3                             Optimization level (default: 0)\n\
         \t-C target-cpu=<cpu>                       Static target CPU (e.g. native, x86-64)\n\
         \t-C target-feature=<features>              Static ISA features (+sse4_2,+avx,+avx2,+fma,+bmi1,+bmi2)\n\
         \t-C fast-math                              Opt-in to fast-math reordering and FMA contraction\n\
         \t--lto=none|thin                           Link-time optimization for LLVM backend\n\
         \t--pgo-generate[=<dir>]                    Enable PGO profile generation (LLVM backend)\n\
         \t--pgo-use=<path>                          Enable PGO profile use (LLVM backend)\n\
         \t--emit=tokens|ast|mir|layout|c|llvm-ir|ll|clif Emit intermediate representation or type layouts\n\
         \t--cache                                   Enable content-addressed incremental binary cache\n\
         \t--timings                                 Print per-phase compilation timings\n\
         \t-h, --help                                Show this help message"
    );
}

fn resolve_manifest_arg(manifest_opt: Option<PathBuf>) -> PathBuf {
    if let Some(p) = manifest_opt {
        if p.is_dir() {
            return p.join(MANIFEST_FILENAME);
        }
        return p;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    discover_manifest(&cwd).unwrap_or_else(|| cwd.join(MANIFEST_FILENAME))
}

fn parse_message_format(val: &str) -> Result<OutputFormat, String> {
    match val {
        "human" | "tty" => Ok(OutputFormat::Tty),
        "short" | "compact" => Ok(OutputFormat::Compact),
        "json" => Ok(OutputFormat::Json),
        "sarif" => Ok(OutputFormat::Sarif),
        other => Err(format!(
            "invalid diagnostic format `{}` (expected tty|human|compact|short|json|sarif)",
            other
        )),
    }
}

fn print_manifest_diags(manifest_path: &Path, diags: &[ichor_driver::Diagnostic]) {
    print_manifest_diags_formatted(
        manifest_path,
        diags,
        &RenderOptions::default(),
        DEFAULT_MAX_ERRORS_PER_FILE,
    );
}

fn print_manifest_diags_formatted(
    manifest_path: &Path,
    diags: &[ichor_driver::Diagnostic],
    render_options: &RenderOptions,
    max_errors_per_file: usize,
) {
    let manifest_src = std::fs::read_to_string(manifest_path).unwrap_or_default();
    let manifest_name = manifest_path.display().to_string();
    let sorted = collect_and_sort(diags.to_vec(), max_errors_per_file);
    let rendered =
        render_diagnostics_formatted(&manifest_name, &manifest_src, &sorted, render_options);
    if matches!(render_options.format, OutputFormat::Json | OutputFormat::Sarif) {
        print!("{}", rendered);
    } else {
        eprint!("{}", rendered);
    }
}

fn render_doc_markdown(report: &ichor_driver::MapReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# Ichor API Documentation (`{}`)\n\n", report.root));
    out.push_str(&format!("- **Toolchain**: `ichor {}`\n", report.version));
    out.push_str(&format!("- **Modules**: `{}`\n\n", report.modules.len()));
    out.push_str("## Modules\n\n");
    for m in &report.modules {
        out.push_str(&format!("- `{}` (`{}`)\n", m.module, m.path));
    }
    out.push('\n');
    for m in &report.modules {
        out.push_str(&format!("## Module `{}`\n\n", m.module));
        out.push_str(&format!("Source: `{}`\n\n", m.path));
        if !m.imports.is_empty() {
            out.push_str("Imports: ");
            for (idx, imp) in m.imports.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format!("`{}`", imp));
            }
            out.push_str("\n\n");
        }
        if m.items.is_empty() {
            out.push_str("_No public items discovered._\n\n");
            continue;
        }
        for item in &m.items {
            out.push_str(&format!("### `{}` (`{}`)\n\n", item.name, item.kind.as_str()));
            out.push_str(&format!("```ichor\n{}\n```\n\n", item.signature));
            if let Some(ref docs) = item.docs {
                if !docs.trim().is_empty() {
                    out.push_str(docs.trim());
                    out.push_str("\n\n");
                }
            }
        }
    }
    out
}

fn run_doc_command(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "USAGE: ichor doc [path|std] [OPTIONS]\n\n\
             OPTIONS:\n\
             \t--out <dir>              Write Markdown/JSON documentation files to <dir>\n\
             \t--format markdown|json   Output format (default: markdown)\n\
             \t--json                   Shorthand for --format json"
        );
        return ExitCode::SUCCESS;
    }

    let mut target: Option<String> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--json" {
            json = true;
        } else if arg == "--format" {
            if i + 1 >= args.len() {
                eprintln!("error: `--format` requires an argument (`markdown` or `json`)");
                return ExitCode::FAILURE;
            }
            match args[i + 1].as_str() {
                "markdown" | "md" => json = false,
                "json" => json = true,
                other => {
                    eprintln!(
                        "error: invalid doc format `{}` (expected markdown|json)",
                        other
                    );
                    return ExitCode::FAILURE;
                }
            }
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--format=") {
            match val {
                "markdown" | "md" => json = false,
                "json" => json = true,
                other => {
                    eprintln!(
                        "error: invalid doc format `{}` (expected markdown|json)",
                        other
                    );
                    return ExitCode::FAILURE;
                }
            }
        } else if arg == "--out" || arg == "-o" {
            if i + 1 >= args.len() {
                eprintln!("error: `{}` requires a directory path", arg);
                return ExitCode::FAILURE;
            }
            out_dir = Some(PathBuf::from(&args[i + 1]));
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--out=") {
            out_dir = Some(PathBuf::from(val));
        } else if arg.starts_with('-') {
            eprintln!("error: unknown option `{}` for `ichor doc`", arg);
            return ExitCode::FAILURE;
        } else if target.is_none() {
            target = Some(arg.to_string());
        } else {
            eprintln!("error: unexpected argument `{}` for `ichor doc`", arg);
            return ExitCode::FAILURE;
        }
        i += 1;
    }

    let report = match map_target(target.as_deref()) {
        Ok(r) => r,
        Err(msg) => {
            eprintln!("error: {}", msg);
            return ExitCode::FAILURE;
        }
    };

    let content = if json {
        render_map_json(&report)
    } else {
        render_doc_markdown(&report)
    };

    if let Some(dir) = out_dir {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("error: failed to create doc directory `{}`: {}", dir.display(), e);
            return ExitCode::FAILURE;
        }
        let filename = if json { "docs.json" } else { "index.md" };
        let out_file = dir.join(filename);
        if let Err(e) = std::fs::write(&out_file, &content) {
            eprintln!("error: failed to write `{}`: {}", out_file.display(), e);
            return ExitCode::FAILURE;
        }
        println!(
            "Generated documentation for {} module(s) at {}",
            report.modules.len(),
            out_file.display()
        );
    } else {
        print!("{}", content);
    }
    ExitCode::SUCCESS
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = p * ((sorted.len() - 1) as f64);
    let lo = pos.floor() as usize;
    let hi = (lo + 1).min(sorted.len() - 1);
    let frac = pos - (lo as f64);
    sorted[lo] + frac * (sorted[hi] - sorted[lo])
}

fn run_bench_command(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "USAGE: ichor bench [file.ichor | dir | --manifest-path <ichor.toml>] [OPTIONS]\n\n\
             OPTIONS:\n\
             \t--iterations <N>         Measured runtime iterations (default: 5)\n\
             \t--warmup <W>             Warmup iterations before timing (default: 1)\n\
             \t--release / --dev        Compilation profile (default: --release)\n\
             \t--backend=<name>         Compiler backend (auto|native|cranelift|llvm|c)\n\
             \t--opt=<0..3>             Optimization level\n\
             \t-l <lib> / -L <dir>      External C library link flags\n\
             \t--link-arg=<arg>         Extra linker driver argument\n\
             \t--json                   Emit structured JSON benchmark report"
        );
        return ExitCode::SUCCESS;
    }

    let mut target_arg: Option<PathBuf> = None;
    let mut manifest_path_opt: Option<PathBuf> = None;
    let mut iterations: usize = 5;
    let mut warmup: usize = 1;
    let mut json = false;
    let mut explicit_backend = false;
    let mut explicit_opt = false;
    let mut options = CompileOptions {
        backend: Backend::Llvm,
        opt_level: 3,
        ..Default::default()
    };
    let resolve_opts = ResolveOptions::default();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--json" {
            json = true;
        } else if arg == "--iterations" {
            if i + 1 >= args.len() {
                eprintln!("error: `--iterations` requires a positive integer");
                return ExitCode::FAILURE;
            }
            match args[i + 1].parse::<usize>() {
                Ok(n) if n > 0 => iterations = n,
                _ => {
                    eprintln!("error: invalid `--iterations` value `{}`", args[i + 1]);
                    return ExitCode::FAILURE;
                }
            }
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--iterations=") {
            match val.parse::<usize>() {
                Ok(n) if n > 0 => iterations = n,
                _ => {
                    eprintln!("error: invalid `--iterations` value `{}`", val);
                    return ExitCode::FAILURE;
                }
            }
        } else if arg == "--warmup" {
            if i + 1 >= args.len() {
                eprintln!("error: `--warmup` requires a non-negative integer");
                return ExitCode::FAILURE;
            }
            match args[i + 1].parse::<usize>() {
                Ok(n) => warmup = n,
                _ => {
                    eprintln!("error: invalid `--warmup` value `{}`", args[i + 1]);
                    return ExitCode::FAILURE;
                }
            }
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--warmup=") {
            match val.parse::<usize>() {
                Ok(n) => warmup = n,
                _ => {
                    eprintln!("error: invalid `--warmup` value `{}`", val);
                    return ExitCode::FAILURE;
                }
            }
        } else if arg == "--manifest-path" {
            if i + 1 >= args.len() {
                eprintln!("error: `--manifest-path` requires a path");
                return ExitCode::FAILURE;
            }
            manifest_path_opt = Some(PathBuf::from(&args[i + 1]));
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--manifest-path=") {
            manifest_path_opt = Some(PathBuf::from(val));
        } else if arg == "--release" {
            if !explicit_backend {
                options.backend = Backend::Llvm;
            }
            if !explicit_opt {
                options.opt_level = 3;
            }
        } else if arg == "--dev" {
            if !explicit_backend {
                options.backend = Backend::Auto;
            }
            if !explicit_opt {
                options.opt_level = 0;
            }
        } else if let Some(val) = arg.strip_prefix("--backend=") {
            explicit_backend = true;
            options.backend = match val {
                "auto" => Backend::Auto,
                "native" => Backend::Native,
                "cranelift" => Backend::Cranelift,
                "llvm" => Backend::Llvm,
                "c" => Backend::C,
                _ => {
                    eprintln!("error: invalid backend `{}`", val);
                    return ExitCode::FAILURE;
                }
            };
        } else if let Some(val) = arg.strip_prefix("--opt=") {
            explicit_opt = true;
            match val.parse::<u8>() {
                Ok(lvl) if lvl <= 3 => options.opt_level = lvl,
                _ => {
                    eprintln!("error: invalid opt level `{}`", val);
                    return ExitCode::FAILURE;
                }
            }
        } else if arg == "-l" {
            if i + 1 >= args.len() {
                eprintln!("error: `-l` requires a library name");
                return ExitCode::FAILURE;
            }
            options.link_options.libs.push(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("-l") {
            options.link_options.libs.push(val.to_string());
        } else if arg == "-L" {
            if i + 1 >= args.len() {
                eprintln!("error: `-L` requires a directory path");
                return ExitCode::FAILURE;
            }
            options
                .link_options
                .search_paths
                .push(PathBuf::from(&args[i + 1]));
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("-L") {
            options.link_options.search_paths.push(PathBuf::from(val));
        } else if arg == "--link-arg" {
            if i + 1 >= args.len() {
                eprintln!("error: `--link-arg` requires an argument");
                return ExitCode::FAILURE;
            }
            options.link_options.extra_args.push(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--link-arg=") {
            options.link_options.extra_args.push(val.to_string());
        } else if arg.starts_with('-') {
            eprintln!("error: unknown option `{}` for `ichor bench`", arg);
            return ExitCode::FAILURE;
        } else if target_arg.is_none() {
            target_arg = Some(PathBuf::from(arg));
        } else {
            eprintln!("error: unexpected argument `{}` for `ichor bench`", arg);
            return ExitCode::FAILURE;
        }
        i += 1;
    }

    let pid = std::process::id();
    let out_bin = std::env::temp_dir().join(format!("ichor_bench_{}", pid));
    options.output_path = Some(out_bin.clone());

    let is_ichor_file = target_arg
        .as_ref()
        .is_some_and(|p| p.extension().and_then(|e| e.to_str()) == Some("ichor"));

    let compile_start = std::time::Instant::now();
    let (target_label, compile_res) = if is_ichor_file && manifest_path_opt.is_none() {
        let file = target_arg.unwrap();
        let label = file.display().to_string();
        match compile_file(&file, &options) {
            Ok(res) => (label, res),
            Err(diags) => {
                let src = load_source_file(&file).unwrap_or_default();
                eprint!("{}", render_diagnostics(&label, &src, &diags));
                return ExitCode::FAILURE;
            }
        }
    } else {
        let mp = resolve_manifest_arg(manifest_path_opt.or(target_arg));
        if !mp.is_file() {
            eprintln!(
                "error: missing `.ichor` file or `{}` at `{}`",
                MANIFEST_FILENAME,
                mp.display()
            );
            return ExitCode::FAILURE;
        }
        let label = mp.display().to_string();
        match compile_package_for_run(&mp, &options, &resolve_opts) {
            Ok((_entry, res)) => (label, res),
            Err(diags) => {
                print_manifest_diags_formatted(
                    &mp,
                    &diags,
                    &RenderOptions::default(),
                    DEFAULT_MAX_ERRORS_PER_FILE,
                );
                return ExitCode::FAILURE;
            }
        }
    };
    let compile_ms = compile_start.elapsed().as_secs_f64() * 1000.0;
    let bin_path = compile_res.output_binary.unwrap_or(out_bin);
    let binary_bytes = std::fs::metadata(&bin_path).map(|m| m.len()).unwrap_or(0);

    for _ in 0..warmup {
        let status = Command::new(&bin_path).output_retry();
        if !matches!(status, Ok(ref o) if o.status.success()) {
            let _ = std::fs::remove_file(&bin_path);
            eprintln!("error: benchmark warmup run failed for `{}`", target_label);
            return ExitCode::FAILURE;
        }
    }

    let mut samples_ms: Vec<f64> = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let t0 = std::time::Instant::now();
        let out = Command::new(&bin_path).output_retry();
        let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
        match out {
            Ok(o) if o.status.success() => samples_ms.push(dt_ms),
            Ok(o) => {
                let _ = std::fs::remove_file(&bin_path);
                eprintln!(
                    "error: benchmark run exited with status {:?}: {}",
                    o.status.code(),
                    String::from_utf8_lossy(&o.stderr)
                );
                return ExitCode::FAILURE;
            }
            Err(e) => {
                let _ = std::fs::remove_file(&bin_path);
                eprintln!("error: failed to execute benchmark binary: {}", e);
                return ExitCode::FAILURE;
            }
        }
    }
    let _ = std::fs::remove_file(&bin_path);

    samples_ms.sort_by(|a, b| a.total_cmp(b));
    let median_ms = percentile_sorted(&samples_ms, 0.50);
    let q1_ms = percentile_sorted(&samples_ms, 0.25);
    let q3_ms = percentile_sorted(&samples_ms, 0.75);
    let iqr_ms = q3_ms - q1_ms;
    let min_ms = samples_ms.first().copied().unwrap_or(0.0);
    let max_ms = samples_ms.last().copied().unwrap_or(0.0);

    if json {
        let escaped_target = target_label.replace('\\', "\\\\").replace('"', "\\\"");
        println!(
            "{{\"target\":\"{}\",\"backend\":\"{:?}\",\"opt_level\":{},\"iterations\":{},\"warmup\":{},\"compile_ms\":{:.3},\"binary_size_bytes\":{},\"runtime_ms\":{{\"median\":{:.3},\"iqr\":{:.3},\"min\":{:.3},\"max\":{:.3}}}}}",
            escaped_target,
            compile_res.backend_used.unwrap_or(options.backend),
            options.opt_level,
            iterations,
            warmup,
            compile_ms,
            binary_bytes,
            median_ms,
            iqr_ms,
            min_ms,
            max_ms
        );
    } else {
        println!("Benchmark: {}", target_label);
        println!(
            "  compile: {:.2} ms  |  binary: {} bytes  |  backend: {:?} (-O{})",
            compile_ms,
            binary_bytes,
            compile_res.backend_used.unwrap_or(options.backend),
            options.opt_level
        );
        println!(
            "  runtime ({} iters, {} warmup): median {:.3} ms  (IQR {:.3} ms, min {:.3} ms, max {:.3} ms)",
            iterations, warmup, median_ms, iqr_ms, min_ms, max_ms
        );
    }
    ExitCode::SUCCESS
}

fn run_pkg_command(args: &[String]) -> ExitCode {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        eprintln!(
            "USAGE: ichor pkg <SUBCOMMAND> [OPTIONS]\n\n\
             SUBCOMMANDS:\n\
             \tinit [dir] [--workspace] [--name <name>] [--lib|--bin]\n\
             \tadd <spec> [--path <p> | --git <url> [--tag <t>|--branch <b>|--rev <sha>] | --registry <url>] [--dev] [--grant <cap,...>] [--offline] [--locked]\n\
             \tremove <name> [--dev]\n\
             \tupdate [name] [--offline]\n\
             \tlock [--locked] [--offline]\n\
             \tfetch [--locked] [--offline]\n\
             \twhy <pkg>\n\
             \tinfo [pkg]\n\
             \taudit [path/to/ichor.toml] [--write-lock]\n\
             \tpublish [--registry <url>] [--dry-run] [--out <dir>]\n\
             \tlogin [<token>] [--token <token>] [--registry <url>]"
        );
        return ExitCode::SUCCESS;
    }

    let action = args[0].as_str();
    let rest = &args[1..];

    match action {
        "init" => {
            let mut dir = PathBuf::from(".");
            let mut workspace = false;
            let mut name: Option<String> = None;
            let mut is_lib = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--workspace" => workspace = true,
                    "--lib" => is_lib = true,
                    "--bin" => is_lib = false,
                    "--name" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--name` requires a package name (e.g. `ichor pkg init --name my_app`)");
                            return ExitCode::FAILURE;
                        }
                        name = Some(rest[i + 1].clone());
                        i += 1;
                    }
                    a if a.starts_with("--name=") => {
                        name = Some(a.trim_start_matches("--name=").to_string());
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor pkg init`", a);
                        return ExitCode::FAILURE;
                    }
                    pos => dir = PathBuf::from(pos),
                }
                i += 1;
            }
            match pkg_init(&dir, workspace, name.as_deref(), is_lib) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    print_manifest_diags(&dir.join(MANIFEST_FILENAME), &[d]);
                    ExitCode::FAILURE
                }
            }
        }
        "add" => {
            let mut opts = AddOptions::default();
            let mut manifest_opt: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--path` requires a directory path (e.g. `--path deps/mylib`)");
                            return ExitCode::FAILURE;
                        }
                        opts.path = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--path=") => {
                        opts.path = Some(PathBuf::from(a.trim_start_matches("--path=")));
                    }
                    "--git" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--git` requires a repository URL");
                            return ExitCode::FAILURE;
                        }
                        opts.git = Some(rest[i + 1].clone());
                        i += 1;
                    }
                    a if a.starts_with("--git=") => {
                        opts.git = Some(a.trim_start_matches("--git=").to_string());
                    }
                    "--tag" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--tag` requires a Git tag name");
                            return ExitCode::FAILURE;
                        }
                        opts.tag = Some(rest[i + 1].clone());
                        i += 1;
                    }
                    a if a.starts_with("--tag=") => {
                        opts.tag = Some(a.trim_start_matches("--tag=").to_string());
                    }
                    "--branch" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--branch` requires a Git branch name");
                            return ExitCode::FAILURE;
                        }
                        opts.branch = Some(rest[i + 1].clone());
                        i += 1;
                    }
                    a if a.starts_with("--branch=") => {
                        opts.branch = Some(a.trim_start_matches("--branch=").to_string());
                    }
                    "--rev" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--rev` requires a Git commit SHA");
                            return ExitCode::FAILURE;
                        }
                        opts.rev = Some(rest[i + 1].clone());
                        i += 1;
                    }
                    a if a.starts_with("--rev=") => {
                        opts.rev = Some(a.trim_start_matches("--rev=").to_string());
                    }
                    "--registry" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--registry` requires a sparse registry URL or name");
                            return ExitCode::FAILURE;
                        }
                        opts.registry = Some(rest[i + 1].clone());
                        i += 1;
                    }
                    a if a.starts_with("--registry=") => {
                        opts.registry = Some(a.trim_start_matches("--registry=").to_string());
                    }
                    "--grant" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--grant` requires capability names (e.g. `--grant .Net,.Clock`)");
                            return ExitCode::FAILURE;
                        }
                        opts.grants.push(rest[i + 1].clone());
                        i += 1;
                    }
                    a if a.starts_with("--grant=") => {
                        opts.grants
                            .push(a.trim_start_matches("--grant=").to_string());
                    }
                    "--dev" => opts.dev = true,
                    "--offline" => opts.offline = true,
                    "--locked" => opts.locked = true,
                    "--manifest-path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--manifest-path` requires a path to `ichor.toml`");
                            return ExitCode::FAILURE;
                        }
                        manifest_opt = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--manifest-path=") => {
                        manifest_opt =
                            Some(PathBuf::from(a.trim_start_matches("--manifest-path=")));
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor pkg add`", a);
                        return ExitCode::FAILURE;
                    }
                    pos => {
                        if opts.spec.is_empty() {
                            opts.spec = pos.to_string();
                        } else {
                            eprintln!("error: unexpected positional argument `{}` for `ichor pkg add`", pos);
                            return ExitCode::FAILURE;
                        }
                    }
                }
                i += 1;
            }
            if opts.spec.is_empty() {
                eprintln!(
                    "error: missing package specifier for `ichor pkg add`\n  hint: run `ichor pkg add <name[@version]> [--path <p> | --git <url> | --registry <url>]`"
                );
                return ExitCode::FAILURE;
            }
            let manifest_path = resolve_manifest_arg(manifest_opt);
            match pkg_add(&manifest_path, &opts) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    print_manifest_diags(&manifest_path, &[d]);
                    ExitCode::FAILURE
                }
            }
        }
        "remove" => {
            let mut dep_name = String::new();
            let mut dev = false;
            let mut manifest_opt: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--dev" => dev = true,
                    "--manifest-path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--manifest-path` requires a path");
                            return ExitCode::FAILURE;
                        }
                        manifest_opt = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--manifest-path=") => {
                        manifest_opt =
                            Some(PathBuf::from(a.trim_start_matches("--manifest-path=")));
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor pkg remove`", a);
                        return ExitCode::FAILURE;
                    }
                    pos => dep_name = pos.to_string(),
                }
                i += 1;
            }
            if dep_name.is_empty() {
                eprintln!("error: missing dependency name for `ichor pkg remove`\n  hint: run `ichor pkg remove <name>`");
                return ExitCode::FAILURE;
            }
            let manifest_path = resolve_manifest_arg(manifest_opt);
            match pkg_remove(&manifest_path, &dep_name, dev) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    print_manifest_diags(&manifest_path, &[d]);
                    ExitCode::FAILURE
                }
            }
        }
        "update" => {
            let mut target: Option<String> = None;
            let mut offline = false;
            let mut manifest_opt: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--offline" => offline = true,
                    "--manifest-path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--manifest-path` requires a path");
                            return ExitCode::FAILURE;
                        }
                        manifest_opt = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--manifest-path=") => {
                        manifest_opt =
                            Some(PathBuf::from(a.trim_start_matches("--manifest-path=")));
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor pkg update`", a);
                        return ExitCode::FAILURE;
                    }
                    pos => target = Some(pos.to_string()),
                }
                i += 1;
            }
            let manifest_path = resolve_manifest_arg(manifest_opt);
            match pkg_update(&manifest_path, target.as_deref(), offline) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    print_manifest_diags(&manifest_path, &[d]);
                    ExitCode::FAILURE
                }
            }
        }
        "lock" | "fetch" => {
            let mut locked = false;
            let mut offline = false;
            let mut manifest_opt: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--locked" => locked = true,
                    "--offline" => offline = true,
                    "--manifest-path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--manifest-path` requires a path");
                            return ExitCode::FAILURE;
                        }
                        manifest_opt = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--manifest-path=") => {
                        manifest_opt =
                            Some(PathBuf::from(a.trim_start_matches("--manifest-path=")));
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor pkg {}`", a, action);
                        return ExitCode::FAILURE;
                    }
                    pos => manifest_opt = Some(PathBuf::from(pos)),
                }
                i += 1;
            }
            let manifest_path = resolve_manifest_arg(manifest_opt);
            let res = if action == "lock" {
                pkg_lock(&manifest_path, locked, offline)
            } else {
                pkg_fetch(&manifest_path, locked, offline)
            };
            match res {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(diags) => {
                    print_manifest_diags(&manifest_path, &diags);
                    ExitCode::FAILURE
                }
            }
        }
        "why" => {
            let mut target = String::new();
            let mut manifest_opt: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--manifest-path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--manifest-path` requires a path");
                            return ExitCode::FAILURE;
                        }
                        manifest_opt = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--manifest-path=") => {
                        manifest_opt =
                            Some(PathBuf::from(a.trim_start_matches("--manifest-path=")));
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor pkg why`", a);
                        return ExitCode::FAILURE;
                    }
                    pos => target = pos.to_string(),
                }
                i += 1;
            }
            if target.is_empty() {
                eprintln!("error: missing package name for `ichor pkg why`\n  hint: run `ichor pkg why <pkg>`");
                return ExitCode::FAILURE;
            }
            let manifest_path = resolve_manifest_arg(manifest_opt);
            match pkg_why(&manifest_path, &target) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    print_manifest_diags(&manifest_path, &[d]);
                    ExitCode::FAILURE
                }
            }
        }
        "info" => {
            let mut target: Option<String> = None;
            let mut manifest_opt: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--manifest-path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--manifest-path` requires a path");
                            return ExitCode::FAILURE;
                        }
                        manifest_opt = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--manifest-path=") => {
                        manifest_opt =
                            Some(PathBuf::from(a.trim_start_matches("--manifest-path=")));
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor pkg info`", a);
                        return ExitCode::FAILURE;
                    }
                    pos => target = Some(pos.to_string()),
                }
                i += 1;
            }
            let manifest_path = resolve_manifest_arg(manifest_opt);
            match pkg_info(&manifest_path, target.as_deref()) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    print_manifest_diags(&manifest_path, &[d]);
                    ExitCode::FAILURE
                }
            }
        }
        "audit" => {
            let mut manifest_opt: Option<PathBuf> = None;
            let mut write_lock = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--write-lock" => write_lock = true,
                    "--manifest-path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--manifest-path` requires a path");
                            return ExitCode::FAILURE;
                        }
                        manifest_opt = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--manifest-path=") => {
                        manifest_opt =
                            Some(PathBuf::from(a.trim_start_matches("--manifest-path=")));
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor pkg audit`", a);
                        return ExitCode::FAILURE;
                    }
                    pos => manifest_opt = Some(PathBuf::from(pos)),
                }
                i += 1;
            }
            let manifest_path = resolve_manifest_arg(manifest_opt);
            match pkg_audit(&manifest_path, write_lock) {
                Ok((_graph, report, _lock)) => {
                    print!("{}", report);
                    match check_package(&manifest_path) {
                        Ok(_) => ExitCode::SUCCESS,
                        Err(diags) => {
                            print_manifest_diags(&manifest_path, &diags);
                            ExitCode::FAILURE
                        }
                    }
                }
                Err(d) => {
                    print_manifest_diags(&manifest_path, &[d]);
                    ExitCode::FAILURE
                }
            }
        }
        "publish" => {
            let mut opts = PublishOptions::default();
            let mut manifest_opt: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--dry-run" => opts.dry_run = true,
                    "--registry" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--registry` requires a URL");
                            return ExitCode::FAILURE;
                        }
                        opts.registry = Some(rest[i + 1].clone());
                        i += 1;
                    }
                    a if a.starts_with("--registry=") => {
                        opts.registry = Some(a.trim_start_matches("--registry=").to_string());
                    }
                    "--out" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--out` requires a directory path");
                            return ExitCode::FAILURE;
                        }
                        opts.out_dir = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--out=") => {
                        opts.out_dir = Some(PathBuf::from(a.trim_start_matches("--out=")));
                    }
                    "--manifest-path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--manifest-path` requires a path");
                            return ExitCode::FAILURE;
                        }
                        manifest_opt = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--manifest-path=") => {
                        manifest_opt =
                            Some(PathBuf::from(a.trim_start_matches("--manifest-path=")));
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor pkg publish`", a);
                        return ExitCode::FAILURE;
                    }
                    pos => manifest_opt = Some(PathBuf::from(pos)),
                }
                i += 1;
            }
            let manifest_path = resolve_manifest_arg(manifest_opt);
            match pkg_publish(&manifest_path, &opts) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    print_manifest_diags(&manifest_path, &[d]);
                    ExitCode::FAILURE
                }
            }
        }
        "login" => {
            let mut token: Option<String> = None;
            let mut registry: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--token" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--token` requires a Bearer token argument");
                            return ExitCode::FAILURE;
                        }
                        token = Some(rest[i + 1].clone());
                        i += 1;
                    }
                    a if a.starts_with("--token=") => {
                        token = Some(a.trim_start_matches("--token=").to_string());
                    }
                    "--registry" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--registry` requires a registry URL or name");
                            return ExitCode::FAILURE;
                        }
                        registry = Some(rest[i + 1].clone());
                        i += 1;
                    }
                    a if a.starts_with("--registry=") => {
                        registry = Some(a.trim_start_matches("--registry=").to_string());
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor pkg login`", a);
                        return ExitCode::FAILURE;
                    }
                    pos => {
                        if token.is_none() {
                            token = Some(pos.to_string());
                        } else {
                            eprintln!("error: unexpected positional argument for `ichor pkg login`");
                            return ExitCode::FAILURE;
                        }
                    }
                }
                i += 1;
            }
            let resolved_token = match token {
                Some(t) => t,
                None => match std::env::var("ICHOR_REGISTRY_TOKEN") {
                    Ok(t) if !t.trim().is_empty() => t,
                    _ => {
                        let mut line = String::new();
                        if std::io::stdin().read_line(&mut line).is_err()
                            || line.trim().is_empty()
                        {
                            eprintln!(
                                "error: missing registry token for `ichor pkg login`\n  hint: pass `<token>`, `--token <token>`, pipe via stdin, or set `ICHOR_REGISTRY_TOKEN`"
                            );
                            return ExitCode::FAILURE;
                        }
                        line.trim().to_string()
                    }
                },
            };
            match pkg_login(&resolved_token, registry.as_deref()) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    print_manifest_diags(Path::new("credentials.toml"), &[d]);
                    ExitCode::FAILURE
                }
            }
        }
        other => {
            eprintln!(
                "error: unknown `ichor pkg` subcommand `{}`\n  hint: supported subcommands are init, add, remove, update, lock, fetch, why, info, audit, publish, login",
                other
            );
            ExitCode::FAILURE
        }
    }
}

fn run_toolchain_command(args: &[String]) -> ExitCode {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        eprintln!(
            "USAGE: ichor toolchain <SUBCOMMAND> [OPTIONS]\n\n\
             SUBCOMMANDS:\n\
             \tpin <version> [--channel <ch>] [--manifest-path <ichor.toml>]\n\
             \tinstall <version> [--offline]\n\
             \tverify [--manifest-path <ichor.toml>]\n\
             \tshow [--manifest-path <ichor.toml>]"
        );
        return ExitCode::SUCCESS;
    }

    let action = args[0].as_str();
    let rest = &args[1..];

    match action {
        "pin" => {
            let mut version = String::new();
            let mut channel: Option<String> = None;
            let mut manifest_opt: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--channel" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--channel` requires a channel name (e.g. `stable`)");
                            return ExitCode::FAILURE;
                        }
                        channel = Some(rest[i + 1].clone());
                        i += 1;
                    }
                    a if a.starts_with("--channel=") => {
                        channel = Some(a.trim_start_matches("--channel=").to_string());
                    }
                    "--manifest-path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--manifest-path` requires a path");
                            return ExitCode::FAILURE;
                        }
                        manifest_opt = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--manifest-path=") => {
                        manifest_opt =
                            Some(PathBuf::from(a.trim_start_matches("--manifest-path=")));
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor toolchain pin`", a);
                        return ExitCode::FAILURE;
                    }
                    pos => version = pos.to_string(),
                }
                i += 1;
            }
            if version.is_empty() {
                eprintln!("error: missing version for `ichor toolchain pin`\n  hint: run `ichor toolchain pin 0.1.0`");
                return ExitCode::FAILURE;
            }
            let manifest_path = resolve_manifest_arg(manifest_opt);
            match toolchain_pin(&manifest_path, &version, channel.as_deref()) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    print_manifest_diags(&manifest_path, &[d]);
                    ExitCode::FAILURE
                }
            }
        }
        "install" => {
            let mut version = String::new();
            let mut offline = false;
            for arg in rest {
                if arg == "--offline" {
                    offline = true;
                } else if arg.starts_with('-') {
                    eprintln!("error: unknown option `{}` for `ichor toolchain install`", arg);
                    return ExitCode::FAILURE;
                } else {
                    version = arg.clone();
                }
            }
            if version.is_empty() {
                eprintln!("error: missing version for `ichor toolchain install`\n  hint: run `ichor toolchain install 0.1.0`");
                return ExitCode::FAILURE;
            }
            match toolchain_install(&version, offline) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    eprint!("{}", render_diagnostics("toolchain", "", &[d]));
                    ExitCode::FAILURE
                }
            }
        }
        "verify" => {
            let mut manifest_opt: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--manifest-path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--manifest-path` requires a path");
                            return ExitCode::FAILURE;
                        }
                        manifest_opt = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--manifest-path=") => {
                        manifest_opt =
                            Some(PathBuf::from(a.trim_start_matches("--manifest-path=")));
                    }
                    a if a.starts_with('-') => {
                        eprintln!("error: unknown option `{}` for `ichor toolchain verify`", a);
                        return ExitCode::FAILURE;
                    }
                    pos => manifest_opt = Some(PathBuf::from(pos)),
                }
                i += 1;
            }
            let manifest_path = resolve_manifest_arg(manifest_opt);
            match toolchain_verify(&manifest_path) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    print_manifest_diags(&manifest_path, &[d]);
                    ExitCode::FAILURE
                }
            }
        }
        "show" | "current" => {
            let mut manifest_opt: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--manifest-path" => {
                        if i + 1 >= rest.len() {
                            eprintln!("error: `--manifest-path` requires a path");
                            return ExitCode::FAILURE;
                        }
                        manifest_opt = Some(PathBuf::from(&rest[i + 1]));
                        i += 1;
                    }
                    a if a.starts_with("--manifest-path=") => {
                        manifest_opt =
                            Some(PathBuf::from(a.trim_start_matches("--manifest-path=")));
                    }
                    pos if !pos.starts_with('-') => manifest_opt = Some(PathBuf::from(pos)),
                    a => {
                        eprintln!("error: unknown option `{}` for `ichor toolchain show`", a);
                        return ExitCode::FAILURE;
                    }
                }
                i += 1;
            }
            let mp = manifest_opt.or_else(|| {
                let cwd = std::env::current_dir().ok()?;
                discover_manifest(&cwd)
            });
            match toolchain_show(mp.as_deref()) {
                Ok(msg) => {
                    print!("{}", msg);
                    ExitCode::SUCCESS
                }
                Err(d) => {
                    eprint!("{}", render_diagnostics("toolchain", "", &[d]));
                    ExitCode::FAILURE
                }
            }
        }
        other => {
            eprintln!(
                "error: unknown `ichor toolchain` subcommand `{}`\n  hint: supported subcommands are pin, install, verify, show",
                other
            );
            ExitCode::FAILURE
        }
    }
}

fn run_new_command(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "USAGE: ichor new <path> [OPTIONS]\n\n\
             OPTIONS:\n\
             \t--bin           Create a binary project (default)\n\
             \t--lib           Create a library project\n\
             \t--workspace     Create a multi-package workspace layout\n\
             \t--name <pkg>    Set the package name (default: target directory name)\n\
             \t--force         Allow scaffolding into an existing non-empty directory\n\
             \t--no-agents     Skip generating starter AGENTS.md instructions"
        );
        return ExitCode::SUCCESS;
    }

    let mut dir: Option<PathBuf> = None;
    let mut mode: Option<ScaffoldMode> = None;
    let mut name: Option<String> = None;
    let mut force = false;
    let mut include_agents = true;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--bin" => {
                if let Some(prev) = mode {
                    if prev != ScaffoldMode::Bin {
                        eprintln!("error: cannot combine `--bin` with `--lib` or `--workspace`");
                        return ExitCode::FAILURE;
                    }
                }
                mode = Some(ScaffoldMode::Bin);
            }
            "--lib" => {
                if let Some(prev) = mode {
                    if prev != ScaffoldMode::Lib {
                        eprintln!("error: cannot combine `--lib` with `--bin` or `--workspace`");
                        return ExitCode::FAILURE;
                    }
                }
                mode = Some(ScaffoldMode::Lib);
            }
            "--workspace" => {
                if let Some(prev) = mode {
                    if prev != ScaffoldMode::Workspace {
                        eprintln!("error: cannot combine `--workspace` with `--bin` or `--lib`");
                        return ExitCode::FAILURE;
                    }
                }
                mode = Some(ScaffoldMode::Workspace);
            }
            "--name" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--name` requires a package name (e.g. `ichor new hello --name my_app`)");
                    return ExitCode::FAILURE;
                }
                name = Some(args[i + 1].clone());
                i += 1;
            }
            a if a.starts_with("--name=") => {
                name = Some(a.trim_start_matches("--name=").to_string());
            }
            "--force" => force = true,
            "--agents" => include_agents = true,
            "--no-agents" => include_agents = false,
            a if a.starts_with('-') => {
                eprintln!("error: unknown option `{}` for `ichor new`", a);
                return ExitCode::FAILURE;
            }
            pos => {
                if dir.is_none() {
                    dir = Some(PathBuf::from(pos));
                } else {
                    eprintln!("error: unexpected positional argument `{}` for `ichor new`", pos);
                    return ExitCode::FAILURE;
                }
            }
        }
        i += 1;
    }

    let Some(target_dir) = dir else {
        eprintln!(
            "error: missing target directory for `ichor new`\n  hint: run `ichor new <path> [--bin|--lib|--workspace] [--name <pkg>]`"
        );
        return ExitCode::FAILURE;
    };

    let mut opts = NewProjectOptions::new(target_dir);
    opts.mode = mode.unwrap_or(ScaffoldMode::Bin);
    opts.name = name;
    opts.force = force;
    opts.include_agents = include_agents;

    match scaffold_new_project(&opts) {
        Ok(res) => {
            print!("{}", format_new_project_summary(&res));
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("error: {}", msg);
            ExitCode::FAILURE
        }
    }
}

fn run_guide_command(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "USAGE: ichor guide [topic|list] [--json]\n\n\
             OPTIONS:\n\
             \t--json    Emit structured JSON metadata and sections"
        );
        return ExitCode::SUCCESS;
    }

    let mut topic: Option<String> = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            a if a.starts_with('-') => {
                eprintln!("error: unknown option `{}` for `ichor guide`", a);
                return ExitCode::FAILURE;
            }
            pos => {
                if topic.is_none() {
                    topic = Some(pos.to_string());
                } else {
                    eprintln!("error: unexpected argument `{}` for `ichor guide`", pos);
                    return ExitCode::FAILURE;
                }
            }
        }
    }

    match topic.as_deref() {
        None | Some("list") => {
            if json {
                print!("{}", render_guide_list_json());
            } else {
                print!("{}", render_guide_list_text());
            }
            ExitCode::SUCCESS
        }
        Some(t) => match find_guide(t) {
            Some(guide) => {
                if json {
                    print!("{}", render_guide_json(guide));
                } else {
                    print!("{}", render_guide_text(guide));
                }
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("error: {}", unknown_guide_error(t));
                ExitCode::FAILURE
            }
        },
    }
}

fn run_map_command(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "USAGE: ichor map [path|std] [OPTIONS]\n\n\
             OPTIONS:\n\
             \t--sig     Include full compiler-resolved type signatures\n\
             \t--json    Emit structured JSON module and symbol records"
        );
        return ExitCode::SUCCESS;
    }

    let mut target: Option<String> = None;
    let mut show_sig = false;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--sig" => show_sig = true,
            "--json" => json = true,
            a if a.starts_with('-') => {
                eprintln!("error: unknown option `{}` for `ichor map`", a);
                return ExitCode::FAILURE;
            }
            pos => {
                if target.is_none() {
                    target = Some(pos.to_string());
                } else {
                    eprintln!("error: unexpected argument `{}` for `ichor map`", pos);
                    return ExitCode::FAILURE;
                }
            }
        }
    }

    match map_target(target.as_deref()) {
        Ok(report) => {
            if json {
                print!("{}", render_map_json(&report));
            } else {
                print!("{}", render_map_text(&report, show_sig));
            }
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("error: {}", msg);
            ExitCode::FAILURE
        }
    }
}

fn run_show_command(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "USAGE: ichor show <symbol> [OPTIONS]\n\n\
             OPTIONS:\n\
             \t--docs            Display attached doc comments\n\
             \t--source          Include symbol definition source code\n\
             \t--path <dir|file> Search a specific project directory or `.ichor` file\n\
             \t--json            Emit structured JSON symbol records"
        );
        return ExitCode::SUCCESS;
    }

    let mut symbol: Option<String> = None;
    let mut search_path: Option<PathBuf> = None;
    let mut show_docs = false;
    let mut show_source = false;
    let mut json = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--docs" => show_docs = true,
            "--source" => show_source = true,
            "--json" => json = true,
            "--path" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--path` requires a file or directory path");
                    return ExitCode::FAILURE;
                }
                search_path = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            a if a.starts_with("--path=") => {
                search_path = Some(PathBuf::from(a.trim_start_matches("--path=")));
            }
            a if a.starts_with('-') => {
                eprintln!("error: unknown option `{}` for `ichor show`", a);
                return ExitCode::FAILURE;
            }
            pos => {
                if symbol.is_none() {
                    symbol = Some(pos.to_string());
                } else {
                    eprintln!("error: unexpected argument `{}` for `ichor show`", pos);
                    return ExitCode::FAILURE;
                }
            }
        }
        i += 1;
    }

    let Some(query) = symbol else {
        eprintln!(
            "error: missing symbol name for `ichor show`\n  hint: run `ichor show <symbol> [--docs] [--source] [--json]`"
        );
        return ExitCode::FAILURE;
    };

    match show_symbol(&query, search_path.as_deref(), show_source) {
        Ok(report) => {
            if json {
                print!("{}", render_show_json(&report));
            } else {
                print!("{}", render_show_text(&report, show_docs, show_source));
            }
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("error: {}", msg);
            ExitCode::FAILURE
        }
    }
}

fn run_fmt_command(args: &[String]) -> ExitCode {
    use std::io::Read;

    let mut check_only = false;
    let mut show_diff = false;
    let mut use_stdin = false;
    let mut json_format = false;
    let mut config_path: Option<PathBuf> = None;
    let mut paths: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => {
                println!("Usage: ichor fmt [path...] [OPTIONS]");
                println!();
                println!("Options:");
                println!("  --check              Verify files are formatted; exit non-zero if any drift");
                println!("  --diff               Print unified diffs without modifying files");
                println!("  --stdin              Read `.ichor` source from stdin and write formatted output to stdout");
                println!("  --config <path>      Load formatting configuration from a TOML file (default: auto-discover ichorfmt.toml)");
                println!("  --format text|json   Output format for `--check` (default: text)");
                return ExitCode::SUCCESS;
            }
            "--check" => check_only = true,
            "--diff" => show_diff = true,
            "--stdin" => use_stdin = true,
            "--config" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--config` requires a file path (e.g. `--config ichorfmt.toml`)");
                    return ExitCode::from(2);
                }
                config_path = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            a if a.starts_with("--config=") => {
                config_path = Some(PathBuf::from(a.trim_start_matches("--config=")));
            }
            "--format" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--format` requires an argument (`text` or `json`)");
                    return ExitCode::from(2);
                }
                match args[i + 1].as_str() {
                    "text" | "tty" | "pretty" => json_format = false,
                    "json" => json_format = true,
                    other => {
                        eprintln!("error: invalid `--format` value `{}` (expected `text` or `json`)", other);
                        return ExitCode::from(2);
                    }
                }
                i += 1;
            }
            a if a.starts_with("--format=") => {
                let val = a.trim_start_matches("--format=");
                match val {
                    "text" | "tty" | "pretty" => json_format = false,
                    "json" => json_format = true,
                    other => {
                        eprintln!("error: invalid `--format` value `{}` (expected `text` or `json`)", other);
                        return ExitCode::from(2);
                    }
                }
            }
            a if a.starts_with('-') => {
                eprintln!("error: unknown option `{}` for `ichor fmt`", a);
                return ExitCode::from(2);
            }
            p => paths.push(PathBuf::from(p)),
        }
        i += 1;
    }

    let explicit_config = match config_path {
        Some(ref p) => match ichor_fmt::FormatConfig::from_file(p) {
            Ok(cfg) => Some(cfg),
            Err(e) => {
                eprintln!("error: {}", e);
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };

    if use_stdin {
        let cfg = match explicit_config {
            Some(c) => c,
            None => {
                let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                match ichor_fmt::FormatConfig::discover(&cwd) {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("error: {}", e);
                        return ExitCode::FAILURE;
                    }
                }
            }
        };
        let mut src = String::new();
        if let Err(e) = std::io::stdin().read_to_string(&mut src) {
            eprintln!("error: failed to read stdin: {}", e);
            return ExitCode::FAILURE;
        }
        let outcome = match ichor_fmt::check_source_with_config("<stdin>", &src, &cfg) {
            Ok(o) => o,
            Err(diags) => {
                eprint!("{}", render_diagnostics("<stdin>", &src, &diags));
                return ExitCode::FAILURE;
            }
        };
        if check_only {
            if json_format {
                print!("{}", ichor_fmt::render_check_json(std::slice::from_ref(&outcome)));
            } else if outcome.changed {
                if show_diff {
                    print!("{}", outcome.diff);
                } else {
                    println!("<stdin>");
                }
            }
            return if outcome.changed { ExitCode::FAILURE } else { ExitCode::SUCCESS };
        }
        if show_diff {
            print!("{}", outcome.diff);
            return ExitCode::SUCCESS;
        }
        print!("{}", outcome.formatted);
        return ExitCode::SUCCESS;
    }

    if paths.is_empty() {
        paths.push(PathBuf::from("."));
    }

    let files = match ichor_fmt::discover_ichor_files(&paths) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("error: {}", e);
            return ExitCode::FAILURE;
        }
    };

    let mut outcomes = Vec::with_capacity(files.len());
    let mut any_error = false;
    for file in &files {
        let cfg = match explicit_config {
            Some(ref c) => c.clone(),
            None => match ichor_fmt::FormatConfig::discover(file) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("error: {}", e);
                    any_error = true;
                    continue;
                }
            },
        };
        let src = match std::fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: failed to read `{}`: {}", file.display(), e);
                any_error = true;
                continue;
            }
        };
        let display = file.display().to_string();
        match ichor_fmt::check_source_with_config(&display, &src, &cfg) {
            Ok(outcome) => {
                if !check_only && !show_diff && outcome.changed {
                    if let Err(e) = std::fs::write(file, &outcome.formatted) {
                        eprintln!("error: failed to write `{}`: {}", display, e);
                        any_error = true;
                        continue;
                    }
                }
                outcomes.push(outcome);
            }
            Err(diags) => {
                eprint!("{}", render_diagnostics(&display, &src, &diags));
                any_error = true;
            }
        }
    }

    if any_error {
        return ExitCode::FAILURE;
    }

    if check_only {
        if json_format {
            print!("{}", ichor_fmt::render_check_json(&outcomes));
        } else {
            for o in &outcomes {
                if o.changed {
                    if show_diff {
                        print!("{}", o.diff);
                    } else {
                        println!("{}", o.path);
                    }
                }
            }
        }
        let any_unformatted = outcomes.iter().any(|o| o.changed);
        return if any_unformatted { ExitCode::FAILURE } else { ExitCode::SUCCESS };
    }

    if show_diff {
        for o in &outcomes {
            if o.changed {
                print!("{}", o.diff);
            }
        }
    }

    ExitCode::SUCCESS
}

fn run_lint_command(args: &[String]) -> ExitCode {
    use std::collections::HashMap;

    let mut fix = false;
    let mut dry_run = false;
    let mut json_format = false;
    let mut use_cache = true;
    let mut config_path: Option<PathBuf> = None;
    let mut cache_dir_opt: Option<PathBuf> = None;
    let mut deny_warnings = false;
    let mut verbose = false;
    let mut paths: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => {
                println!("Usage: ichor lint [path...] [OPTIONS]");
                println!();
                println!("Options:");
                println!("  --fix                Apply validated machine-applicable autofixes in place");
                println!("  --dry-run            Preview proposed autofixes without writing to disk");
                println!("  --format text|json   Diagnostic output format (default: text)");
                println!("  --config <path>      Explicit lint config file (`ichor-lint.json` or `ichor.toml`)");
                println!("  --cache-dir <dir>    Directory for per-definition lint cache (default: .ichor-cache)");
                println!("  --no-cache           Disable per-definition lint caching");
                println!("  --deny-warnings      Exit non-zero if any warnings are emitted");
                println!("  -v, --verbose        Print lint fix and cache statistics summary to stderr");
                return ExitCode::SUCCESS;
            }
            "--fix" => fix = true,
            "--dry-run" => dry_run = true,
            "--no-cache" => use_cache = false,
            "--deny-warnings" => deny_warnings = true,
            "-v" | "--verbose" => verbose = true,
            "--config" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--config` requires a path argument");
                    return ExitCode::from(2);
                }
                config_path = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            a if a.starts_with("--config=") => {
                config_path = Some(PathBuf::from(a.trim_start_matches("--config=")));
            }
            "--cache-dir" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--cache-dir` requires a directory argument");
                    return ExitCode::from(2);
                }
                cache_dir_opt = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            a if a.starts_with("--cache-dir=") => {
                cache_dir_opt = Some(PathBuf::from(a.trim_start_matches("--cache-dir=")));
            }
            "--format" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--format` requires an argument (`text` or `json`)");
                    return ExitCode::from(2);
                }
                match args[i + 1].as_str() {
                    "text" | "tty" | "pretty" => json_format = false,
                    "json" => json_format = true,
                    other => {
                        eprintln!("error: invalid `--format` value `{}` (expected `text` or `json`)", other);
                        return ExitCode::from(2);
                    }
                }
                i += 1;
            }
            a if a.starts_with("--format=") => {
                let val = a.trim_start_matches("--format=");
                match val {
                    "text" | "tty" | "pretty" => json_format = false,
                    "json" => json_format = true,
                    other => {
                        eprintln!("error: invalid `--format` value `{}` (expected `text` or `json`)", other);
                        return ExitCode::from(2);
                    }
                }
            }
            a if a.starts_with('-') => {
                eprintln!("error: unknown option `{}` for `ichor lint`", a);
                return ExitCode::from(2);
            }
            p => paths.push(PathBuf::from(p)),
        }
        i += 1;
    }

    if paths.is_empty() {
        paths.push(PathBuf::from("."));
    }

    let config = if let Some(ref cp) = config_path {
        match ichor_lint::LintConfig::load_file(cp) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("error: {}", e);
                return ExitCode::FAILURE;
            }
        }
    } else {
        match ichor_lint::LintConfig::discover_for_path(&paths[0]) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("error: {}", e);
                return ExitCode::FAILURE;
            }
        }
    };

    let files = match ichor_fmt::discover_ichor_files(&paths) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("error: {}", e);
            return ExitCode::FAILURE;
        }
    };

    let cache_dir = cache_dir_opt.unwrap_or_else(|| {
        config
            .root_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".ichor-cache")
    });
    let mut cache = if use_cache {
        Some(ichor_lint::LintCache::load_from_dir(&cache_dir))
    } else {
        None
    };

    let lint_opts = ichor_lint::LintOptions {
        fix,
        dry_run,
        use_cache,
        cache_dir: Some(cache_dir.clone()),
    };

    let mut all_diags = Vec::new();
    let mut sources: HashMap<String, String> = HashMap::new();
    let mut total_applied = 0usize;
    let mut all_skipped = Vec::new();
    let mut total_cache_stats = ichor_lint::LintCacheStats::default();
    let mut had_io_error = false;

    for file in &files {
        if config.is_excluded(file) {
            continue;
        }
        let res = match ichor_lint::lint_file(file, &config, cache.as_mut(), &lint_opts) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("error: {}", e);
                had_io_error = true;
                continue;
            }
        };
        let current_src = std::fs::read_to_string(file).unwrap_or_default();
        sources.insert(res.file.clone(), current_src);

        total_cache_stats.cache_hits += res.cache_stats.cache_hits;
        total_cache_stats.cache_misses += res.cache_stats.cache_misses;

        if let Some(outcome) = &res.fix_outcome {
            total_applied += outcome.applied_count;
            all_skipped.extend(outcome.skipped.clone());
            if !json_format {
                if dry_run && outcome.changed {
                    print!("{}", outcome.diff);
                }
                for sk in &outcome.skipped {
                    eprintln!(
                        "warning: skipped autofix [{}] on `{}` ({}): {}",
                        sk.code, res.file, sk.message, sk.reason
                    );
                }
            }
        }
        all_diags.extend(res.diagnostics);
    }

    if let Some(ref c) = cache {
        let _ = c.save_to_dir(&cache_dir);
    }

    if json_format {
        print!("{}", ichor_lint::render_lint_json(&sources, &all_diags));
        if verbose {
            eprintln!(
                "{}",
                ichor_lint::render_lint_stats_summary(
                    total_applied,
                    &all_skipped,
                    total_cache_stats,
                )
            );
        }
    } else {
        for d in &all_diags {
            let f = d.file.as_deref().unwrap_or("<input>");
            let src = sources.get(f).map(|s| s.as_str()).unwrap_or("");
            eprint!("{}", d.render(f, src));
        }
        if fix && !dry_run && total_applied > 0 {
            eprintln!("applied {} validated autofix(es)", total_applied);
        } else if fix && dry_run && total_applied > 0 {
            eprintln!("dry-run: {} validated autofix(es) would be applied", total_applied);
        }
        if verbose {
            eprintln!(
                "{}",
                ichor_lint::render_lint_stats_summary(
                    total_applied,
                    &all_skipped,
                    total_cache_stats,
                )
            );
        }
    }

    let has_errors = all_diags
        .iter()
        .any(|d| d.severity == ichor_span::Severity::Error);
    if had_io_error || has_errors || (deny_warnings && !all_diags.is_empty()) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_usage();
        return ExitCode::SUCCESS;
    }
    if args[0] == "--version" || args[0] == "-V" {
        println!("ichor {}", ichor_driver::active_toolchain_version());
        return ExitCode::SUCCESS;
    }

    let subcmd = args[0].as_str();
    if subcmd == "new" {
        return run_new_command(&args[1..]);
    }
    if subcmd == "guide" {
        return run_guide_command(&args[1..]);
    }
    if subcmd == "map" {
        return run_map_command(&args[1..]);
    }
    if subcmd == "show" {
        return run_show_command(&args[1..]);
    }
    if subcmd == "lsp" {
        if let Err(e) = ichor_lsp::run_stdio() {
            eprintln!("error: ichor lsp failed: {}", e);
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    if subcmd == "pkg" {
        return run_pkg_command(&args[1..]);
    }
    if subcmd == "toolchain" {
        return run_toolchain_command(&args[1..]);
    }
    if subcmd == "test" {
        return run_test_command(&args[1..]);
    }
    if subcmd == "bench" {
        return run_bench_command(&args[1..]);
    }
    if subcmd == "doc" {
        return run_doc_command(&args[1..]);
    }
    if subcmd == "fmt" {
        return run_fmt_command(&args[1..]);
    }
    if subcmd == "lint" {
        return run_lint_command(&args[1..]);
    }
    if subcmd == "audit" {
        let mut target: Option<PathBuf> = None;
        let mut write_lock = false;
        for arg in args.iter().skip(1) {
            if arg == "--write-lock" {
                write_lock = true;
            } else if arg.starts_with('-') {
                eprintln!("error: unknown option `{}` for `ichor audit`", arg);
                return ExitCode::FAILURE;
            } else if target.is_none() {
                target = Some(PathBuf::from(arg));
            } else {
                eprintln!("error: unexpected argument `{}` for `ichor audit`", arg);
                return ExitCode::FAILURE;
            }
        }
        let manifest_path = match target {
            Some(p) if p.is_dir() => p.join(MANIFEST_FILENAME),
            Some(p) => p,
            None => PathBuf::from(MANIFEST_FILENAME),
        };
        let manifest_src = std::fs::read_to_string(&manifest_path).unwrap_or_default();
        let manifest_name = manifest_path.display().to_string();
        match audit_package(&manifest_path, write_lock) {
            Ok((_graph, report, _lock)) => {
                print!("{}", report);
                match check_package(&manifest_path) {
                    Ok(_) => return ExitCode::SUCCESS,
                    Err(diags) => {
                        eprint!("{}", render_diagnostics(&manifest_name, &manifest_src, &diags));
                        return ExitCode::FAILURE;
                    }
                }
            }
            Err(diags) => {
                eprint!("{}", render_diagnostics(&manifest_name, &manifest_src, &diags));
                return ExitCode::FAILURE;
            }
        }
    }
    if !matches!(subcmd, "build" | "run" | "check" | "test") {
        eprintln!("error: unknown subcommand `{}`", subcmd);
        print_usage();
        return ExitCode::FAILURE;
    }

    let mut input_path: Option<PathBuf> = None;
    let mut manifest_path_opt: Option<PathBuf> = None;
    let mut workspace_mode = false;
    let mut target_selection = TargetSelection::default();
    let mut resolve_opts = ResolveOptions::default();
    let mut options = CompileOptions::default();
    let mut render_options = RenderOptions::default();
    let mut max_errors_per_file = DEFAULT_MAX_ERRORS_PER_FILE;
    let mut explicit_backend = false;
    let mut explicit_opt = false;
    let mut show_timings = false;
    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-o" {
            if i + 1 >= args.len() {
                eprintln!("error: `-o` requires a path argument");
                return ExitCode::FAILURE;
            }
            options.output_path = Some(PathBuf::from(&args[i + 1]));
            i += 2;
            continue;
        } else if arg == "--workspace" {
            workspace_mode = true;
        } else if arg == "-p" || arg == "--package" {
            if i + 1 >= args.len() {
                eprintln!("error: `{}` requires a package name argument", arg);
                return ExitCode::FAILURE;
            }
            target_selection.package = Some(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--package=") {
            target_selection.package = Some(val.to_string());
        } else if arg == "--bin" {
            if i + 1 >= args.len() {
                eprintln!("error: `--bin` requires a binary target name argument");
                return ExitCode::FAILURE;
            }
            target_selection.bin = Some(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--bin=") {
            target_selection.bin = Some(val.to_string());
        } else if arg == "--example" {
            if i + 1 >= args.len() {
                eprintln!("error: `--example` requires an example target name argument");
                return ExitCode::FAILURE;
            }
            target_selection.example = Some(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--example=") {
            target_selection.example = Some(val.to_string());
        } else if arg == "--locked" {
            resolve_opts.locked = true;
        } else if arg == "--offline" {
            resolve_opts.offline = true;
        } else if arg == "--manifest-path" {
            if i + 1 >= args.len() {
                eprintln!("error: `--manifest-path` requires a path to `ichor.toml`");
                return ExitCode::FAILURE;
            }
            manifest_path_opt = Some(PathBuf::from(&args[i + 1]));
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--manifest-path=") {
            manifest_path_opt = Some(PathBuf::from(val));
        } else if arg == "--json" {
            render_options.format = OutputFormat::Json;
        } else if arg == "--format" || arg == "--message-format" {
            if i + 1 >= args.len() {
                eprintln!(
                    "error: `{}` requires a format argument (tty|human|compact|short|json|sarif)",
                    arg
                );
                return ExitCode::FAILURE;
            }
            match parse_message_format(&args[i + 1]) {
                Ok(fmt) => render_options.format = fmt,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return ExitCode::FAILURE;
                }
            }
            i += 2;
            continue;
        } else if let Some(val) = arg
            .strip_prefix("--format=")
            .or_else(|| arg.strip_prefix("--message-format="))
        {
            match parse_message_format(val) {
                Ok(fmt) => render_options.format = fmt,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return ExitCode::FAILURE;
                }
            }
        } else if arg == "--max-errors" {
            if i + 1 >= args.len() {
                eprintln!("error: `--max-errors` requires a positive integer argument");
                return ExitCode::FAILURE;
            }
            match args[i + 1].parse::<usize>() {
                Ok(n) if n > 0 => max_errors_per_file = n,
                _ => {
                    eprintln!(
                        "error: invalid `--max-errors` value `{}` (expected positive integer)",
                        args[i + 1]
                    );
                    return ExitCode::FAILURE;
                }
            }
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--max-errors=") {
            match val.parse::<usize>() {
                Ok(n) if n > 0 => max_errors_per_file = n,
                _ => {
                    eprintln!(
                        "error: invalid `--max-errors` value `{}` (expected positive integer)",
                        val
                    );
                    return ExitCode::FAILURE;
                }
            }
        } else if arg == "--color" {
            if i + 1 >= args.len() {
                eprintln!("error: `--color` requires a mode argument (auto|always|never)");
                return ExitCode::FAILURE;
            }
            match ColorMode::parse(&args[i + 1]) {
                Ok(c) => render_options.color = c,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return ExitCode::FAILURE;
                }
            }
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--color=") {
            match ColorMode::parse(val) {
                Ok(c) => render_options.color = c,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return ExitCode::FAILURE;
                }
            }
        } else if arg == "-C" {
            if i + 1 >= args.len() {
                eprintln!("error: `-C` requires a codegen option argument");
                return ExitCode::FAILURE;
            }
            if let Err(e) = parse_codegen_flag(&args[i + 1], &mut options) {
                eprintln!("error: {}", e);
                return ExitCode::FAILURE;
            }
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("-C") {
            if let Err(e) = parse_codegen_flag(val, &mut options) {
                eprintln!("error: {}", e);
                return ExitCode::FAILURE;
            }
        } else if arg == "--release" {
            if !explicit_backend {
                options.backend = Backend::Llvm;
            }
            if !explicit_opt {
                options.opt_level = 3;
            }
        } else if arg == "--dev" {
            if !explicit_backend {
                options.backend = Backend::Auto;
            }
            if !explicit_opt {
                options.opt_level = 0;
            }
        } else if let Some(val) = arg.strip_prefix("--backend=") {
            explicit_backend = true;
            options.backend = match val {
                "auto" => Backend::Auto,
                "native" => Backend::Native,
                "cranelift" => Backend::Cranelift,
                "llvm" => Backend::Llvm,
                "c" => Backend::C,
                _ => {
                    eprintln!(
                        "error: invalid backend `{}` (expected auto|native|cranelift|llvm|c)",
                        val
                    );
                    return ExitCode::FAILURE;
                }
            };
        } else if arg == "--linker" {
            if i + 1 >= args.len() {
                eprintln!("error: `--linker` requires a linker name or path argument");
                return ExitCode::FAILURE;
            }
            options.linker = Some(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--linker=") {
            options.linker = Some(val.to_string());
        } else if arg == "-l" {
            if i + 1 >= args.len() {
                eprintln!("error: `-l` requires a library name argument");
                return ExitCode::FAILURE;
            }
            options.link_options.libs.push(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("-l") {
            options.link_options.libs.push(val.to_string());
        } else if arg == "-L" {
            if i + 1 >= args.len() {
                eprintln!("error: `-L` requires a library search path argument");
                return ExitCode::FAILURE;
            }
            options
                .link_options
                .search_paths
                .push(PathBuf::from(&args[i + 1]));
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("-L") {
            options.link_options.search_paths.push(PathBuf::from(val));
        } else if arg == "--link-arg" {
            if i + 1 >= args.len() {
                eprintln!("error: `--link-arg` requires an argument");
                return ExitCode::FAILURE;
            }
            options.link_options.extra_args.push(args[i + 1].clone());
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--link-arg=") {
            options.link_options.extra_args.push(val.to_string());
        } else if let Some(val) = arg.strip_prefix("--opt=") {
            explicit_opt = true;
            match val.parse::<u8>() {
                Ok(lvl) if lvl <= 3 => options.opt_level = lvl,
                _ => {
                    eprintln!("error: invalid opt level `{}` (expected 0..=3)", val);
                    return ExitCode::FAILURE;
                }
            }
        } else if let Some(val) = arg.strip_prefix("--lto=") {
            options.lto = match val {
                "none" | "off" => LtoMode::None,
                "thin" => LtoMode::Thin,
                _ => {
                    eprintln!("error: invalid lto mode `{}` (expected none|thin)", val);
                    return ExitCode::FAILURE;
                }
            };
        } else if arg == "--pgo-generate" {
            options.pgo = PgoMode::Generate(PathBuf::from("."));
        } else if let Some(val) = arg.strip_prefix("--pgo-generate=") {
            options.pgo = PgoMode::Generate(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--pgo-use=") {
            options.pgo = PgoMode::Use(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--emit=") {
            options.emit = match val {
                "tokens" => EmitKind::Tokens,
                "ast" => EmitKind::Ast,
                "mir" => EmitKind::Mir,
                "layout" | "layouts" => EmitKind::Layout,
                "c" => EmitKind::C,
                "llvm-ir" | "ll" => EmitKind::LlvmIr,
                "clif" => EmitKind::Clif,
                _ => {
                    eprintln!("error: invalid emit kind `{}`", val);
                    return ExitCode::FAILURE;
                }
            };
        } else if arg == "--timings" {
            show_timings = true;
        } else if arg == "--cache" {
            options.cache_dir = Some(PathBuf::from(".ichor-cache"));
        } else if let Some(val) = arg.strip_prefix("--cache-dir=") {
            options.cache_dir = Some(PathBuf::from(val));
        } else if arg == "--cache-dir" {
            if i + 1 >= args.len() {
                eprintln!("error: `--cache-dir` requires a directory path");
                return ExitCode::FAILURE;
            }
            options.cache_dir = Some(PathBuf::from(&args[i + 1]));
            i += 2;
            continue;
        } else if arg.starts_with('-') {
            eprintln!("error: unknown option `{}`", arg);
            return ExitCode::FAILURE;
        } else if input_path.is_none() {
            input_path = Some(PathBuf::from(arg));
        } else {
            eprintln!("error: unexpected positional argument `{}`", arg);
            return ExitCode::FAILURE;
        }
        i += 1;
    }

    // Handle `ichor test` or workspace/manifest-based `ichor build` / `ichor check`
    let is_manifest_input = input_path.as_ref().is_some_and(|p| {
        p.is_dir()
            || p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n == MANIFEST_FILENAME)
                .unwrap_or(false)
    });

    let is_ichor_file_input = input_path
        .as_ref()
        .map(|p| p.extension().and_then(|e| e.to_str()) == Some("ichor"))
        .unwrap_or(false);

    if target_selection.bin.is_some() && target_selection.example.is_some() {
        eprintln!("error: cannot specify both `--bin` and `--example`");
        return ExitCode::FAILURE;
    }

    if (subcmd == "test" && !is_ichor_file_input)
        || workspace_mode
        || manifest_path_opt.is_some()
        || !target_selection.is_empty()
        || is_manifest_input
        || (input_path.is_none() && matches!(subcmd, "build" | "check" | "run"))
    {
        let mp = resolve_manifest_arg(manifest_path_opt.or(input_path));
        if !mp.is_file() {
            eprintln!(
                "error: missing input `.ichor` file or `{}` at `{}`\n  hint: pass a `.ichor` file or run `ichor new <name>` to create a project",
                MANIFEST_FILENAME,
                mp.display()
            );
            return ExitCode::FAILURE;
        }
        return match subcmd {
            "check" => match check_package_with_selection(&mp, &resolve_opts, &target_selection) {
                Ok(timings) => {
                    if matches!(render_options.format, OutputFormat::Json | OutputFormat::Sarif) {
                        let manifest_src = std::fs::read_to_string(&mp).unwrap_or_default();
                        let manifest_name = mp.display().to_string();
                        print!(
                            "{}",
                            render_diagnostics_formatted(
                                &manifest_name,
                                &manifest_src,
                                &[],
                                &render_options
                            )
                        );
                    }
                    if show_timings {
                        eprintln!("{}", timings.format_summary());
                    }
                    ExitCode::SUCCESS
                }
                Err(diags) => {
                    print_manifest_diags_formatted(&mp, &diags, &render_options, max_errors_per_file);
                    ExitCode::FAILURE
                }
            },
            "build" => match build_workspace_with_selection(
                &mp,
                &options,
                &resolve_opts,
                &target_selection,
            ) {
                Ok(report) => {
                    println!(
                        "Built {} package(s): [{}] (lockfile: {})",
                        report.members_processed.len(),
                        report.members_processed.join(", "),
                        report.lockfile_path.display()
                    );
                    ExitCode::SUCCESS
                }
                Err(diags) => {
                    print_manifest_diags_formatted(&mp, &diags, &render_options, max_errors_per_file);
                    ExitCode::FAILURE
                }
            },
            "run" => {
                if options.output_path.is_none() {
                    let pid = std::process::id();
                    options.output_path =
                        Some(std::env::temp_dir().join(format!("ichor_run_{}", pid)));
                }
                match compile_package_for_run_with_selection(
                    &mp,
                    &options,
                    &resolve_opts,
                    &target_selection,
                ) {
                    Ok((_entry, res)) => {
                        if show_timings {
                            eprintln!("{}", res.timings.format_summary());
                        }
                        if let Some(text) = res.emitted_text {
                            println!("{}", text);
                            return ExitCode::SUCCESS;
                        }
                        let bin = res.output_binary.expect("binary output");
                        let status = Command::new(&bin).status_retry();
                        let _ = std::fs::remove_file(&bin);
                        match status {
                            Ok(st) => {
                                if let Some(code) = st.code() {
                                    return ExitCode::from(code as u8);
                                }
                                ExitCode::FAILURE
                            }
                            Err(e) => {
                                eprintln!("error: failed to execute `{}`: {}", bin.display(), e);
                                ExitCode::FAILURE
                            }
                        }
                    }
                    Err(diags) => {
                        print_manifest_diags_formatted(
                            &mp,
                            &diags,
                            &render_options,
                            max_errors_per_file,
                        );
                        ExitCode::FAILURE
                    }
                }
            }
            _ => unreachable!(),
        };
    }

    let Some(input) = input_path else {
        eprintln!("error: missing input `.ichor` file");
        return ExitCode::FAILURE;
    };

    let source = match load_source_file(&input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {}", e);
            return ExitCode::FAILURE;
        }
    };
    let filename = input.display().to_string();

    let is_machine_format = matches!(
        render_options.format,
        OutputFormat::Json | OutputFormat::Sarif
    );

    if subcmd == "test" {
        return match test_single_file(&input, &options) {
            Ok(tests) => {
                println!(
                    "Passed {} test(s) in {}",
                    tests.len(),
                    input.display()
                );
                ExitCode::SUCCESS
            }
            Err(diags) => {
                let sorted = collect_and_sort(diags, max_errors_per_file);
                let rendered =
                    render_diagnostics_formatted(&filename, &source, &sorted, &render_options);
                if is_machine_format {
                    print!("{}", rendered);
                } else {
                    eprint!("{}", rendered);
                }
                ExitCode::FAILURE
            }
        };
    }

    if subcmd == "check" {
        let check_opts = CheckOptions {
            max_errors_per_file,
        };
        return match check_file_with_cache(&input, options.cache_dir.as_deref(), &check_opts) {
            Ok((timings, _stats)) => {
                if is_machine_format {
                    print!(
                        "{}",
                        render_diagnostics_formatted(&filename, &source, &[], &render_options)
                    );
                }
                if show_timings {
                    eprintln!("{}", timings.format_summary());
                }
                ExitCode::SUCCESS
            }
            Err(diags) => {
                let rendered =
                    render_diagnostics_formatted(&filename, &source, &diags, &render_options);
                if is_machine_format {
                    print!("{}", rendered);
                } else {
                    eprint!("{}", rendered);
                }
                ExitCode::FAILURE
            }
        };
    }

    let is_run = subcmd == "run";
    if is_run && options.output_path.is_none() {
        let pid = std::process::id();
        options.output_path = Some(std::env::temp_dir().join(format!("ichor_run_{}", pid)));
    } else if !is_run && options.output_path.is_none() && options.emit == EmitKind::Binary {
        options.output_path = Some(default_output_path(&input));
    }

    match compile_file(&input, &options) {
        Ok(res) => {
            if show_timings {
                eprintln!("{}", res.timings.format_summary());
            }
            if let Some(text) = res.emitted_text {
                println!("{}", text);
                return ExitCode::SUCCESS;
            }
            if is_run {
                let bin = res.output_binary.expect("binary output");
                let status = Command::new(&bin).status_retry();
                let _ = std::fs::remove_file(&bin);
                match status {
                    Ok(st) => {
                        if let Some(code) = st.code() {
                            return ExitCode::from(code as u8);
                        }
                        ExitCode::FAILURE
                    }
                    Err(e) => {
                        eprintln!("error: failed to execute `{}`: {}", bin.display(), e);
                        ExitCode::FAILURE
                    }
                }
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(diags) => {
            let sorted = collect_and_sort(diags, max_errors_per_file);
            let rendered =
                render_diagnostics_formatted(&filename, &source, &sorted, &render_options);
            if is_machine_format {
                print!("{}", rendered);
            } else {
                eprint!("{}", rendered);
            }
            ExitCode::FAILURE
        }
    }
}
