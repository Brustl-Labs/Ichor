use std::path::PathBuf;
use std::process::{Command, ExitCode};

use ichor_driver::{
    audit_package, check_file_with_options, check_package, collect_and_sort, compile_file,
    default_output_path, load_source_file, parse_target_feature, render_diagnostics,
    render_diagnostics_formatted, Backend, CheckOptions, ColorMode, CompileOptions, EmitKind,
    LtoMode, OutputFormat, PgoMode, RenderOptions, DEFAULT_MAX_ERRORS_PER_FILE, MANIFEST_FILENAME,
};

fn parse_codegen_flag(flag: &str, options: &mut CompileOptions) -> Result<(), String> {
    if let Some(cpu) = flag.strip_prefix("target-cpu=") {
        if cpu.is_empty() {
            return Err("`-C target-cpu=` requires a CPU name (e.g. `native`, `x86-64`)".into());
        }
        options.target.target_cpu = Some(cpu.to_string());
        Ok(())
    } else if let Some(feats) = flag.strip_prefix("target-feature=") {
        if feats.is_empty() {
            return Err("`-C target-feature=` requires a comma-separated feature list (e.g. `+avx2,+fma`)".into());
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
    } else {
        Err(format!(
            "unknown `-C` codegen option `{}` (supported: target-cpu=<cpu>, target-feature=<list>, fast-math)",
            flag
        ))
    }
}

fn print_usage() {
    eprintln!(
        "Ichor Compiler v0.1.0 — Fast, memory-safe systems programming language\n\n\
         USAGE:\n\
         \tichor build <file.ichor> [OPTIONS]\n\
         \tichor run   <file.ichor> [OPTIONS]\n\
         \tichor check <file.ichor> [--format=tty|compact|json|sarif] [--max-errors=N] [--color=auto|always|never] [--timings]\n\
         \tichor audit [path/to/ichor.toml] [--write-lock]\n\
         \tichor lsp   (starts LSP 3.17 language server over stdio)\n\n\
         OPTIONS:\n\
         \t-o <path>                                 Output executable path\n\
         \t--format=tty|compact|json|sarif           Diagnostic output format (default: tty)\n\
         \t--max-errors=<N>                          Maximum reported errors per file (default: 50)\n\
         \t--color=auto|always|never                 ANSI terminal color mode (default: auto)\n\
         \t--release                                 Release mode (LLVM IR backend, -O3 -march=native)\n\
         \t--dev                                     Dev mode (Cranelift backend, -O0)\n\
         \t--backend=auto|native|cranelift|llvm|c    Codegen backend (default: auto)\n\
         \t--opt=0|1|2|3                             Optimization level (default: 2)\n\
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

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_usage();
        return ExitCode::SUCCESS;
    }
    if args[0] == "--version" || args[0] == "-V" {
        println!("ichor 0.1.0");
        return ExitCode::SUCCESS;
    }

    let subcmd = args[0].as_str();
    if subcmd == "lsp" {
        if let Err(e) = ichor_lsp::run_stdio() {
            eprintln!("error: ichor lsp failed: {}", e);
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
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
    if !matches!(subcmd, "build" | "run" | "check") {
        eprintln!("error: unknown subcommand `{}`", subcmd);
        print_usage();
        return ExitCode::FAILURE;
    }

    let mut input_path: Option<PathBuf> = None;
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
        } else if arg == "--format" {
            if i + 1 >= args.len() {
                eprintln!("error: `--format` requires a format argument (tty|compact|json|sarif)");
                return ExitCode::FAILURE;
            }
            match OutputFormat::parse(&args[i + 1]) {
                Ok(fmt) => render_options.format = fmt,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return ExitCode::FAILURE;
                }
            }
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--format=") {
            match OutputFormat::parse(val) {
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
                options.backend = Backend::Cranelift;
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

    if subcmd == "check" {
        let check_opts = CheckOptions {
            max_errors_per_file,
        };
        return match check_file_with_options(&input, &check_opts) {
            Ok(timings) => {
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
                let status = Command::new(&bin).status();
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
