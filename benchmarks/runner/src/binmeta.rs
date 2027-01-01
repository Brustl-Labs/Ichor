use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::json::JsonValue;

/// Inspected binary metadata used to enforce apples-to-apples benchmark comparisons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryMetadata {
    pub format: String, // "ELF64" | "ELF32" | "Mach-O" | "PE" | "script" | "unknown"
    pub size_bytes: u64,
    pub unstripped_size_bytes: Option<u64>,
    pub normalized_strip: bool,
    pub stripped: Option<bool>,
    pub has_debug_info: Option<bool>,
    pub linking: String, // "dynamic" | "static" | "unknown"
    pub shared_libraries: Vec<String>,
    pub optimization_level: String,
    pub target_cpu: String,
    pub runtime_config: String,
    pub build_flags: Vec<String>,
    pub toolchain_version: Option<String>,
}

impl BinaryMetadata {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::obj(vec![
            ("format", JsonValue::str_val(&self.format)),
            ("size_bytes", JsonValue::num(self.size_bytes as f64)),
            (
                "unstripped_size_bytes",
                JsonValue::opt_num(self.unstripped_size_bytes.map(|v| v as f64)),
            ),
            ("normalized_strip", JsonValue::Bool(self.normalized_strip)),
            (
                "stripped",
                match self.stripped {
                    Some(b) => JsonValue::Bool(b),
                    None => JsonValue::Null,
                },
            ),
            (
                "has_debug_info",
                match self.has_debug_info {
                    Some(b) => JsonValue::Bool(b),
                    None => JsonValue::Null,
                },
            ),
            ("linking", JsonValue::str_val(&self.linking)),
            (
                "shared_libraries",
                JsonValue::Array(
                    self.shared_libraries
                        .iter()
                        .map(JsonValue::str_val)
                        .collect(),
                ),
            ),
            (
                "optimization_level",
                JsonValue::str_val(&self.optimization_level),
            ),
            ("target_cpu", JsonValue::str_val(&self.target_cpu)),
            ("runtime_config", JsonValue::str_val(&self.runtime_config)),
            (
                "build_flags",
                JsonValue::Array(self.build_flags.iter().map(JsonValue::str_val).collect()),
            ),
            (
                "toolchain_version",
                JsonValue::opt_str(self.toolchain_version.as_deref()),
            ),
        ])
    }
}

/// Summary of apples-to-apples binary comparison condition checks across active targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonConditions {
    pub apples_to_apples: bool,
    pub strip_normalized: bool,
    pub checked_targets: Vec<String>,
    pub mismatches: Vec<String>,
    pub notes: Vec<String>,
}

impl ComparisonConditions {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::obj(vec![
            ("apples_to_apples", JsonValue::Bool(self.apples_to_apples)),
            ("strip_normalized", JsonValue::Bool(self.strip_normalized)),
            (
                "checked_targets",
                JsonValue::Array(
                    self.checked_targets
                        .iter()
                        .map(JsonValue::str_val)
                        .collect(),
                ),
            ),
            (
                "mismatches",
                JsonValue::Array(self.mismatches.iter().map(JsonValue::str_val).collect()),
            ),
            (
                "notes",
                JsonValue::Array(self.notes.iter().map(JsonValue::str_val).collect()),
            ),
        ])
    }
}

/// Classify optimization level from compiler target and flags.
pub fn infer_optimization_level(lang: &str, flags: &[String]) -> String {
    for (idx, flag) in flags.iter().enumerate() {
        if flag == "--release" || flag == "-O3" || flag == "--opt=3" || flag == "opt-level=3" {
            return "O3".to_string();
        }
        if flag == "-O2" || flag == "--opt=2" || flag == "opt-level=2" {
            return "O2".to_string();
        }
        if flag == "-O1" || flag == "--opt=1" || flag == "opt-level=1" {
            return "O1".to_string();
        }
        if flag == "--dev" || flag == "-O0" || flag == "--opt=0" || flag == "opt-level=0" {
            return "O0".to_string();
        }
        if flag == "-C" {
            if let Some(next) = flags.get(idx + 1) {
                if let Some(lvl) = next.strip_prefix("opt-level=") {
                    return format!("O{}", lvl);
                }
            }
        }
    }
    match lang {
        "blood" => "O3".to_string(),
        _ => "unknown".to_string(),
    }
}

/// Classify target CPU tuning from compiler target and flags.
pub fn infer_target_cpu(lang: &str, flags: &[String]) -> String {
    for (idx, flag) in flags.iter().enumerate() {
        if flag.contains("target-cpu=native") || flag == "-march=native" {
            return "native".to_string();
        }
        if let Some(cpu) = flag.strip_prefix("target-cpu=") {
            return cpu.to_string();
        }
        if flag == "-C" {
            if let Some(next) = flags.get(idx + 1) {
                if let Some(cpu) = next.strip_prefix("target-cpu=") {
                    return cpu.to_string();
                }
            }
        }
        if lang == "ichor" && flag == "--release" {
            return "native".to_string();
        }
    }
    "default".to_string()
}

/// Detect binary format from leading magic bytes.
pub fn detect_binary_format(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 5 && &bytes[0..4] == b"\x7fELF" {
        return match bytes[4] {
            1 => "ELF32",
            2 => "ELF64",
            _ => "ELF",
        };
    }
    if bytes.len() >= 4 {
        let m = [bytes[0], bytes[1], bytes[2], bytes[3]];
        if m == [0xfe, 0xed, 0xfa, 0xce]
            || m == [0xce, 0xfa, 0xed, 0xfe]
            || m == [0xfe, 0xed, 0xfa, 0xcf]
            || m == [0xcf, 0xfa, 0xed, 0xfe]
            || m == [0xca, 0xfe, 0xba, 0xbe]
        {
            return "Mach-O";
        }
    }
    if bytes.len() >= 2 && &bytes[0..2] == b"MZ" {
        return "PE";
    }
    if bytes.len() >= 2 && &bytes[0..2] == b"#!" {
        return "script";
    }
    "unknown"
}

fn read_u16(bytes: &[u8], off: usize, le: bool) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(off..off + 2)?.try_into().ok()?;
    Some(if le {
        u16::from_le_bytes(slice)
    } else {
        u16::from_be_bytes(slice)
    })
}

fn read_u32(bytes: &[u8], off: usize, le: bool) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(if le {
        u32::from_le_bytes(slice)
    } else {
        u32::from_be_bytes(slice)
    })
}

fn read_u64(bytes: &[u8], off: usize, le: bool) -> Option<u64> {
    let slice: [u8; 8] = bytes.get(off..off + 8)?.try_into().ok()?;
    Some(if le {
        u64::from_le_bytes(slice)
    } else {
        u64::from_be_bytes(slice)
    })
}

/// Zero-dependency ELF64/ELF32 header parser returning `(stripped, has_debug_info, linking)`.
pub fn parse_elf_metadata(bytes: &[u8]) -> (Option<bool>, Option<bool>, String) {
    if bytes.len() < 52 || &bytes[0..4] != b"\x7fELF" {
        return (None, None, "unknown".to_string());
    }
    let class = bytes[4]; // 1 = ELF32, 2 = ELF64
    let data = bytes[5]; // 1 = little-endian, 2 = big-endian
    if (class != 1 && class != 2) || (data != 1 && data != 2) {
        return (None, None, "unknown".to_string());
    }
    let le = data == 1;
    let is64 = class == 2;
    if is64 && bytes.len() < 64 {
        return (None, None, "unknown".to_string());
    }

    // Parse program headers to check PT_DYNAMIC (2) / PT_INTERP (3)
    let (e_phoff, e_phentsize, e_phnum) = if is64 {
        (
            read_u64(bytes, 32, le).unwrap_or(0) as usize,
            read_u16(bytes, 54, le).unwrap_or(0) as usize,
            read_u16(bytes, 56, le).unwrap_or(0) as usize,
        )
    } else {
        (
            read_u32(bytes, 28, le).unwrap_or(0) as usize,
            read_u16(bytes, 42, le).unwrap_or(0) as usize,
            read_u16(bytes, 44, le).unwrap_or(0) as usize,
        )
    };

    let mut has_dynamic_ph = false;
    if e_phoff > 0 && e_phentsize >= 4 {
        for i in 0..e_phnum {
            let off = e_phoff.saturating_add(i.saturating_mul(e_phentsize));
            if let Some(p_type) = read_u32(bytes, off, le) {
                if p_type == 2 || p_type == 3 {
                    has_dynamic_ph = true;
                    break;
                }
            }
        }
    }

    // Parse section headers to check .symtab (SHT_SYMTAB = 2), .dynamic (SHT_DYNAMIC = 6), and .debug_* names.
    let (e_shoff, e_shentsize, e_shnum, e_shstrndx) = if is64 {
        (
            read_u64(bytes, 40, le).unwrap_or(0) as usize,
            read_u16(bytes, 58, le).unwrap_or(0) as usize,
            read_u16(bytes, 60, le).unwrap_or(0) as usize,
            read_u16(bytes, 62, le).unwrap_or(0) as usize,
        )
    } else {
        (
            read_u32(bytes, 32, le).unwrap_or(0) as usize,
            read_u16(bytes, 46, le).unwrap_or(0) as usize,
            read_u16(bytes, 48, le).unwrap_or(0) as usize,
            read_u16(bytes, 50, le).unwrap_or(0) as usize,
        )
    };

    if e_shoff == 0 || e_shnum == 0 || e_shentsize < 40 {
        let linking = if has_dynamic_ph { "dynamic" } else { "static" };
        // No section headers => stripped and no debug info.
        return (Some(true), Some(false), linking.to_string());
    }

    // Locate section header string table
    let mut shstr_slice: Option<&[u8]> = None;
    if e_shstrndx < e_shnum {
        let str_hdr = e_shoff.saturating_add(e_shstrndx.saturating_mul(e_shentsize));
        let (str_off, str_size) = if is64 {
            (
                read_u64(bytes, str_hdr + 24, le).unwrap_or(0) as usize,
                read_u64(bytes, str_hdr + 32, le).unwrap_or(0) as usize,
            )
        } else {
            (
                read_u32(bytes, str_hdr + 16, le).unwrap_or(0) as usize,
                read_u32(bytes, str_hdr + 20, le).unwrap_or(0) as usize,
            )
        };
        if let Some(end) = str_off.checked_add(str_size) {
            if end <= bytes.len() {
                shstr_slice = Some(&bytes[str_off..end]);
            }
        }
    }

    let mut has_symtab = false;
    let mut has_debug_info = false;
    let mut has_dynamic_sec = false;

    for i in 0..e_shnum {
        let off = e_shoff.saturating_add(i.saturating_mul(e_shentsize));
        let sh_name = match read_u32(bytes, off, le) {
            Some(v) => v as usize,
            None => break,
        };
        let sh_type = match read_u32(bytes, off + 4, le) {
            Some(v) => v,
            None => break,
        };
        if sh_type == 2 {
            // SHT_SYMTAB
            has_symtab = true;
        } else if sh_type == 6 {
            // SHT_DYNAMIC
            has_dynamic_sec = true;
        }
        if let Some(strtab) = shstr_slice {
            if sh_name < strtab.len() {
                let tail = &strtab[sh_name..];
                let nul = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
                if let Ok(name) = std::str::from_utf8(&tail[..nul]) {
                    if name == ".symtab" {
                        has_symtab = true;
                    } else if name.starts_with(".debug_") || name.starts_with(".zdebug_") {
                        has_debug_info = true;
                    } else if name == ".dynamic" {
                        has_dynamic_sec = true;
                    }
                }
            }
        }
    }

    let linking = if has_dynamic_ph || has_dynamic_sec {
        "dynamic"
    } else {
        "static"
    };
    (Some(!has_symtab), Some(has_debug_info), linking.to_string())
}

/// Probe shared libraries using `ldd` (Linux) or `otool -L` (macOS).
pub fn probe_shared_libraries(bin: &Path, format: &str) -> Vec<String> {
    if format != "ELF64" && format != "ELF32" && format != "Mach-O" {
        return Vec::new();
    }
    let mut libs = BTreeSet::new();
    if cfg!(target_os = "macos") || format == "Mach-O" {
        if let Ok(out) = Command::new("otool").arg("-L").arg(bin).output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines().skip(1) {
                    if let Some(first) = line.split_whitespace().next() {
                        if let Some(fname) = Path::new(first).file_name().and_then(|s| s.to_str()) {
                            libs.insert(fname.to_string());
                        }
                    }
                }
            }
        }
    } else if let Ok(out) = Command::new("ldd").arg(bin).output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty()
                    || trimmed.contains("statically linked")
                    || trimmed.contains("not a dynamic executable")
                {
                    continue;
                }
                if let Some(tok) = trimmed.split_whitespace().next() {
                    if tok.starts_with("linux-vdso") || tok.starts_with("linux-gate") {
                        continue;
                    }
                    let name = Path::new(tok)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(tok);
                    if !name.is_empty() {
                        libs.insert(name.to_string());
                    }
                }
            }
        }
    }
    libs.into_iter().collect()
}

/// Normalize symbol stripping on real ELF/Mach-O binaries using `strip` if available.
/// Returns `(unstripped_size_bytes, normalized_strip)`.
pub fn normalize_binary_strip(bin: &Path, enabled: bool) -> (Option<u64>, bool) {
    if !enabled {
        return (None, false);
    }
    let bytes = match fs::read(bin) {
        Ok(b) => b,
        Err(_) => return (None, false),
    };
    let fmt = detect_binary_format(&bytes);
    if fmt != "ELF64" && fmt != "ELF32" && fmt != "Mach-O" {
        return (None, false);
    }
    let raw_size = bytes.len() as u64;
    if fmt == "ELF64" || fmt == "ELF32" {
        let (stripped, has_debug, _) = parse_elf_metadata(&bytes);
        if stripped == Some(true) && has_debug == Some(false) {
            return (Some(raw_size), false);
        }
    }
    let status = if fmt == "Mach-O" {
        Command::new("strip").arg("-x").arg(bin).status()
    } else {
        Command::new("strip").arg("--strip-all").arg(bin).status()
    };
    match status {
        Ok(s) if s.success() => (Some(raw_size), true),
        _ => (Some(raw_size), false),
    }
}

/// Inspect a compiled benchmark binary and return its structured metadata.
pub fn inspect_binary(
    bin: &Path,
    lang: &str,
    build_flags: &[String],
    toolchain_version: Option<&str>,
    unstripped_size_bytes: Option<u64>,
    normalized_strip: bool,
) -> BinaryMetadata {
    let bytes = fs::read(bin).unwrap_or_default();
    let size_bytes = bytes.len() as u64;
    let format = detect_binary_format(&bytes).to_string();

    let (stripped, has_debug_info, mut linking) = if format == "ELF64" || format == "ELF32" {
        parse_elf_metadata(&bytes)
    } else {
        (None, None, "unknown".to_string())
    };

    let shared_libraries = probe_shared_libraries(bin, &format);
    if linking == "unknown" && (format == "Mach-O" || format == "ELF64" || format == "ELF32") {
        linking = if shared_libraries.is_empty() {
            "static".to_string()
        } else {
            "dynamic".to_string()
        };
    }

    let optimization_level = infer_optimization_level(lang, build_flags);
    let target_cpu = infer_target_cpu(lang, build_flags);
    let runtime_config = if format == "script" {
        "mock-script".to_string()
    } else if linking == "static" && shared_libraries.is_empty() {
        "static-no-libc".to_string()
    } else if lang == "blood" {
        "blood-runtime-dynamic".to_string()
    } else if linking == "dynamic" {
        "libc-dynamic".to_string()
    } else {
        format!("{}-{}", lang, linking)
    };

    BinaryMetadata {
        format,
        size_bytes,
        unstripped_size_bytes,
        normalized_strip,
        stripped,
        has_debug_info,
        linking,
        shared_libraries,
        optimization_level,
        target_cpu,
        runtime_config,
        build_flags: build_flags.to_vec(),
        toolchain_version: toolchain_version.map(|s| s.to_string()),
    }
}

/// Evaluate whether all active targets were built under matching apples-to-apples conditions.
pub fn evaluate_comparison_conditions(
    targets: &[(&str, &BinaryMetadata)],
) -> ComparisonConditions {
    let checked_targets: Vec<String> = targets.iter().map(|(name, _)| (*name).to_string()).collect();
    let strip_normalized = targets.iter().any(|(_, m)| m.normalized_strip);
    let mut mismatches = Vec::new();
    let mut notes = Vec::new();

    if targets.len() < 2 {
        return ComparisonConditions {
            apples_to_apples: true,
            strip_normalized,
            checked_targets,
            mismatches,
            notes,
        };
    }

    // 1. Optimization tier parity
    let opt_levels: BTreeSet<&str> = targets
        .iter()
        .map(|(_, m)| m.optimization_level.as_str())
        .filter(|s| *s != "unknown")
        .collect();
    if opt_levels.len() > 1 {
        let detail = targets
            .iter()
            .map(|(n, m)| format!("{}={}", n, m.optimization_level))
            .collect::<Vec<_>>()
            .join(", ");
        mismatches.push(format!("optimization_level mismatch: {}", detail));
    }

    // Only enforce binary-header parity checks across native compiled binaries (skip mock scripts).
    let native_targets: Vec<(&str, &BinaryMetadata)> = targets
        .iter()
        .copied()
        .filter(|(_, m)| m.format == "ELF64" || m.format == "ELF32" || m.format == "Mach-O")
        .collect();

    if native_targets.len() >= 2 {
        // 2. Strip status parity
        let strip_vals: BTreeSet<bool> = native_targets
            .iter()
            .filter_map(|(_, m)| m.stripped)
            .collect();
        if strip_vals.len() > 1 {
            let detail = native_targets
                .iter()
                .map(|(n, m)| {
                    format!(
                        "{}={}",
                        n,
                        m.stripped
                            .map(|b| if b { "stripped" } else { "unstripped" })
                            .unwrap_or("unknown")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            mismatches.push(format!("strip_status mismatch: {}", detail));
        }

        // 3. Debug info parity
        let debug_vals: BTreeSet<bool> = native_targets
            .iter()
            .filter_map(|(_, m)| m.has_debug_info)
            .collect();
        if debug_vals.len() > 1 {
            let detail = native_targets
                .iter()
                .map(|(n, m)| {
                    format!(
                        "{}={}",
                        n,
                        m.has_debug_info
                            .map(|b| if b { "debug_info" } else { "no_debug_info" })
                            .unwrap_or("unknown")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            mismatches.push(format!("debug_info mismatch: {}", detail));
        }

        // 4. Static vs dynamic linking parity
        let link_vals: BTreeSet<&str> = native_targets
            .iter()
            .map(|(_, m)| m.linking.as_str())
            .filter(|s| *s != "unknown")
            .collect();
        if link_vals.len() > 1 {
            let detail = native_targets
                .iter()
                .map(|(n, m)| format!("{}={}", n, m.linking))
                .collect::<Vec<_>>()
                .join(", ");
            mismatches.push(format!("linking_mode mismatch: {}", detail));
        }
    } else if targets.iter().any(|(_, m)| m.format == "script") {
        notes.push("mock script binary detected; ELF/Mach-O header parity checks skipped".to_string());
    }

    if strip_normalized {
        notes.push("binaries were strip-normalized prior to size/runtime comparison".to_string());
    }

    ComparisonConditions {
        apples_to_apples: mismatches.is_empty(),
        strip_normalized,
        checked_targets,
        mismatches,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_meta(
        opt: &str,
        stripped: bool,
        debug: bool,
        linking: &str,
        size: u64,
    ) -> BinaryMetadata {
        BinaryMetadata {
            format: "ELF64".to_string(),
            size_bytes: size,
            unstripped_size_bytes: Some(size),
            normalized_strip: false,
            stripped: Some(stripped),
            has_debug_info: Some(debug),
            linking: linking.to_string(),
            shared_libraries: if linking == "dynamic" {
                vec!["libc.so.6".to_string()]
            } else {
                Vec::new()
            },
            optimization_level: opt.to_string(),
            target_cpu: "native".to_string(),
            runtime_config: format!("libc-{}", linking),
            build_flags: vec!["--release".to_string()],
            toolchain_version: Some("1.0.0".to_string()),
        }
    }

    #[test]
    fn test_evaluate_comparison_conditions_matching() {
        let a = synthetic_meta("O3", true, false, "dynamic", 8192);
        let b = synthetic_meta("O3", true, false, "dynamic", 12288);
        let cond = evaluate_comparison_conditions(&[("ichor", &a), ("rust", &b)]);
        assert!(cond.apples_to_apples);
        assert!(cond.mismatches.is_empty());
    }

    #[test]
    fn test_evaluate_comparison_conditions_detects_mismatches() {
        let a = synthetic_meta("O3", true, false, "static", 2048);
        let b = synthetic_meta("O0", false, true, "dynamic", 4_000_000);
        let cond = evaluate_comparison_conditions(&[("ichor", &a), ("rust", &b)]);
        assert!(!cond.apples_to_apples);
        assert!(cond.mismatches.iter().any(|m| m.contains("optimization_level")));
        assert!(cond.mismatches.iter().any(|m| m.contains("strip_status")));
        assert!(cond.mismatches.iter().any(|m| m.contains("debug_info")));
        assert!(cond.mismatches.iter().any(|m| m.contains("linking_mode")));
    }

    #[test]
    fn test_detect_binary_format_magic() {
        assert_eq!(detect_binary_format(b"\x7fELF\x02\x01"), "ELF64");
        assert_eq!(detect_binary_format(b"\x7fELF\x01\x01"), "ELF32");
        assert_eq!(detect_binary_format(b"#!/usr/bin/env bash\n"), "script");
        assert_eq!(detect_binary_format(b"\xcf\xfa\xed\xfe\x00"), "Mach-O");
    }

    #[test]
    fn test_infer_optimization_and_cpu() {
        let rust_flags = vec![
            "-C".to_string(),
            "opt-level=3".to_string(),
            "-C".to_string(),
            "target-cpu=native".to_string(),
        ];
        assert_eq!(infer_optimization_level("rust", &rust_flags), "O3");
        assert_eq!(infer_target_cpu("rust", &rust_flags), "native");

        let ichor_flags = vec!["--release".to_string()];
        assert_eq!(infer_optimization_level("ichor", &ichor_flags), "O3");
        assert_eq!(infer_target_cpu("ichor", &ichor_flags), "native");

        let dev_flags = vec!["--backend=cranelift".to_string(), "--opt=0".to_string()];
        assert_eq!(infer_optimization_level("ichor", &dev_flags), "O0");
    }
}
