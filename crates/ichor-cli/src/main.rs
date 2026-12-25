use std::path::PathBuf;
use std::process::{Command, ExitCode};

use ichor_driver::{
    check_source, compile_source, default_output_path, render_diagnostics, Backend, CompileOptions,
    EmitKind,
};

fn print_usage() {
    eprintln!(
        "Ichor Compiler v0.1.0 — Fast, memory-safe systems programming language\n\n\
         USAGE:\n\
         \tichor build <file.ich> [OPTIONS]\n\
         \tichor run   <file.ich> [OPTIONS]\n\
         \tichor check <file.ich> [--timings]\n\n\
         OPTIONS:\n\
         \t-o <path>                 Output executable path\n\
         \t--backend=auto|native|c   Codegen backend (default: auto)\n\
         \t--opt=0|1|2|3             Optimization level (default: 2; 0 selects native x86_64)\n\
         \t--emit=tokens|ast|mir|c   Emit intermediate representation instead of binary\n\
         \t--cache                   Enable content-addressed incremental binary cache\n\
         \t--timings                 Print per-phase compilation timings\n\
         \t-h, --help                Show this help message"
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
    if !matches!(subcmd, "build" | "run" | "check") {
        eprintln!("error: unknown subcommand `{}`", subcmd);
        print_usage();
        return ExitCode::FAILURE;
    }

    let mut input_path: Option<PathBuf> = None;
    let mut options = CompileOptions::default();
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
        } else if let Some(val) = arg.strip_prefix("--backend=") {
            options.backend = match val {
                "auto" => Backend::Auto,
                "native" => Backend::Native,
                "c" => Backend::C,
                _ => {
                    eprintln!("error: invalid backend `{}` (expected auto|native|c)", val);
                    return ExitCode::FAILURE;
                }
            };
        } else if let Some(val) = arg.strip_prefix("--opt=") {
            match val.parse::<u8>() {
                Ok(lvl) if lvl <= 3 => options.opt_level = lvl,
                _ => {
                    eprintln!("error: invalid opt level `{}` (expected 0..=3)", val);
                    return ExitCode::FAILURE;
                }
            }
        } else if let Some(val) = arg.strip_prefix("--emit=") {
            options.emit = match val {
                "tokens" => EmitKind::Tokens,
                "ast" => EmitKind::Ast,
                "mir" => EmitKind::Mir,
                "c" => EmitKind::C,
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
        eprintln!("error: missing input `.ich` file");
        return ExitCode::FAILURE;
    };

    let source = match std::fs::read_to_string(&input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: failed to read `{}`: {}", input.display(), e);
            return ExitCode::FAILURE;
        }
    };
    let filename = input.display().to_string();

    if subcmd == "check" {
        return match check_source(&source) {
            Ok(timings) => {
                if show_timings {
                    eprintln!("{}", timings.format_summary());
                }
                ExitCode::SUCCESS
            }
            Err(diags) => {
                eprint!("{}", render_diagnostics(&filename, &source, &diags));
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

    match compile_source(&source, &options) {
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
            eprint!("{}", render_diagnostics(&filename, &source, &diags));
            ExitCode::FAILURE
        }
    }
}
