#!/usr/bin/env python3
"""Binary metadata inspection, strip normalization, and apples-to-apples comparison guards.

Zero external dependencies (Python standard library only).
Inspects ELF64/ELF32 headers directly, detects Mach-O/PE/script formats, probes shared
libraries via `ldd` (Linux) or `otool -L` (macOS), optionally normalizes symbol stripping
on native binaries, and verifies apples-to-apples comparison conditions across targets.
"""

from __future__ import annotations

import shutil
import struct
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple


@dataclass
class BinaryMetadata:
    format: str
    size_bytes: int
    unstripped_size_bytes: Optional[int]
    normalized_strip: bool
    stripped: Optional[bool]
    has_debug_info: Optional[bool]
    linking: str
    shared_libraries: List[str]
    optimization_level: str
    target_cpu: str
    runtime_config: str
    build_flags: List[str]
    toolchain_version: Optional[str] = None

    def to_dict(self) -> Dict[str, Any]:
        return {
            "format": self.format,
            "size_bytes": self.size_bytes,
            "unstripped_size_bytes": self.unstripped_size_bytes,
            "normalized_strip": self.normalized_strip,
            "stripped": self.stripped,
            "has_debug_info": self.has_debug_info,
            "linking": self.linking,
            "shared_libraries": list(self.shared_libraries),
            "optimization_level": self.optimization_level,
            "target_cpu": self.target_cpu,
            "runtime_config": self.runtime_config,
            "build_flags": list(self.build_flags),
            "toolchain_version": self.toolchain_version,
        }


@dataclass
class ComparisonConditions:
    apples_to_apples: bool
    strip_normalized: bool
    checked_targets: List[str]
    mismatches: List[str] = field(default_factory=list)
    notes: List[str] = field(default_factory=list)

    def to_dict(self) -> Dict[str, Any]:
        return {
            "apples_to_apples": self.apples_to_apples,
            "strip_normalized": self.strip_normalized,
            "checked_targets": list(self.checked_targets),
            "mismatches": list(self.mismatches),
            "notes": list(self.notes),
        }


def detect_binary_format(data: bytes) -> str:
    """Detect executable format from leading magic bytes."""
    if len(data) >= 5 and data[:4] == b"\x7fELF":
        if data[4] == 1:
            return "ELF32"
        if data[4] == 2:
            return "ELF64"
        return "ELF"
    if len(data) >= 4 and data[:4] in (
        b"\xfe\xed\xfa\xce",
        b"\xce\xfa\xed\xfe",
        b"\xfe\xed\xfa\xcf",
        b"\xcf\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
    ):
        return "Mach-O"
    if len(data) >= 2 and data[:2] == b"MZ":
        return "PE"
    if len(data) >= 2 and data[:2] == b"#!":
        return "script"
    return "unknown"


def parse_elf_metadata(data: bytes) -> Tuple[Optional[bool], Optional[bool], str]:
    """Parse ELF64/ELF32 headers returning (stripped, has_debug_info, linking)."""
    if len(data) < 52 or data[:4] != b"\x7fELF":
        return None, None, "unknown"
    ei_class = data[4]
    ei_data = data[5]
    if ei_class not in (1, 2) or ei_data not in (1, 2):
        return None, None, "unknown"
    endian = "<" if ei_data == 1 else ">"
    is64 = ei_class == 2
    if is64 and len(data) < 64:
        return None, None, "unknown"

    if is64:
        e_phoff = struct.unpack_from(endian + "Q", data, 32)[0]
        e_shoff = struct.unpack_from(endian + "Q", data, 40)[0]
        e_phentsize, e_phnum, e_shentsize, e_shnum, e_shstrndx = struct.unpack_from(
            endian + "HHHHH", data, 54
        )
    else:
        e_phoff = struct.unpack_from(endian + "I", data, 28)[0]
        e_shoff = struct.unpack_from(endian + "I", data, 32)[0]
        e_phentsize, e_phnum, e_shentsize, e_shnum, e_shstrndx = struct.unpack_from(
            endian + "HHHHH", data, 42
        )

    has_dynamic_ph = False
    if e_phoff > 0 and e_phentsize >= 4:
        for i in range(e_phnum):
            off = e_phoff + i * e_phentsize
            if off + 4 > len(data):
                break
            p_type = struct.unpack_from(endian + "I", data, off)[0]
            if p_type in (2, 3):  # PT_DYNAMIC, PT_INTERP
                has_dynamic_ph = True
                break

    if e_shoff == 0 or e_shnum == 0 or e_shentsize < 40:
        linking = "dynamic" if has_dynamic_ph else "static"
        return True, False, linking

    shstr_bytes: Optional[bytes] = None
    if e_shstrndx < e_shnum:
        str_hdr = e_shoff + e_shstrndx * e_shentsize
        if is64 and str_hdr + 40 <= len(data):
            str_off, str_size = struct.unpack_from(endian + "QQ", data, str_hdr + 24)
            if str_off + str_size <= len(data):
                shstr_bytes = data[str_off : str_off + str_size]
        elif not is64 and str_hdr + 24 <= len(data):
            str_off, str_size = struct.unpack_from(endian + "II", data, str_hdr + 16)
            if str_off + str_size <= len(data):
                shstr_bytes = data[str_off : str_off + str_size]

    has_symtab = False
    has_debug_info = False
    has_dynamic_sec = False

    for i in range(e_shnum):
        off = e_shoff + i * e_shentsize
        if off + 8 > len(data):
            break
        sh_name, sh_type = struct.unpack_from(endian + "II", data, off)
        if sh_type == 2:  # SHT_SYMTAB
            has_symtab = True
        elif sh_type == 6:  # SHT_DYNAMIC
            has_dynamic_sec = True
        if shstr_bytes is not None and sh_name < len(shstr_bytes):
            end_idx = shstr_bytes.find(b"\x00", sh_name)
            raw_name = shstr_bytes[sh_name : end_idx if end_idx != -1 else len(shstr_bytes)]
            sec_name = raw_name.decode("utf-8", errors="ignore")
            if sec_name == ".symtab":
                has_symtab = True
            elif sec_name.startswith((".debug_", ".zdebug_")):
                has_debug_info = True
            elif sec_name == ".dynamic":
                has_dynamic_sec = True

    linking = "dynamic" if (has_dynamic_ph or has_dynamic_sec) else "static"
    return (not has_symtab), has_debug_info, linking


def probe_shared_libraries(bin_path: Path, fmt: str) -> List[str]:
    """Probe shared libraries via `ldd` (Linux) or `otool -L` (macOS)."""
    if fmt not in ("ELF64", "ELF32", "Mach-O"):
        return []
    libs = set()
    try:
        if sys.platform == "darwin" or fmt == "Mach-O":
            otool = shutil.which("otool")
            if otool:
                proc = subprocess.run(
                    [otool, "-L", str(bin_path)],
                    capture_output=True,
                    text=True,
                    timeout=10,
                )
                if proc.returncode == 0:
                    for line in proc.stdout.splitlines()[1:]:
                        parts = line.strip().split()
                        if parts:
                            libs.add(Path(parts[0]).name)
        else:
            ldd = shutil.which("ldd")
            if ldd:
                proc = subprocess.run(
                    [ldd, str(bin_path)],
                    capture_output=True,
                    text=True,
                    timeout=10,
                )
                if proc.returncode == 0:
                    for line in proc.stdout.splitlines():
                        stripped = line.strip()
                        if (
                            not stripped
                            or "statically linked" in stripped
                            or "not a dynamic executable" in stripped
                        ):
                            continue
                        tok = stripped.split()[0]
                        if tok.startswith(("linux-vdso", "linux-gate")):
                            continue
                        libs.add(Path(tok).name)
    except Exception:
        pass
    return sorted(libs)


def infer_optimization_level(lang: str, flags: Sequence[str]) -> str:
    """Normalize compiler optimization tier from build flags."""
    for idx, flag in enumerate(flags):
        if flag in ("--release", "-O3", "--opt=3", "opt-level=3"):
            return "O3"
        if flag in ("-O2", "--opt=2", "opt-level=2"):
            return "O2"
        if flag in ("-O1", "--opt=1", "opt-level=1"):
            return "O1"
        if flag in ("--dev", "-O0", "--opt=0", "opt-level=0"):
            return "O0"
        if flag == "-C" and idx + 1 < len(flags):
            nxt = flags[idx + 1]
            if nxt.startswith("opt-level="):
                return f"O{nxt.split('=', 1)[1]}"
    return "O3" if lang == "blood" else "unknown"


def infer_target_cpu(lang: str, flags: Sequence[str]) -> str:
    """Normalize target CPU tuning from build flags."""
    for idx, flag in enumerate(flags):
        if "target-cpu=native" in flag or flag == "-march=native":
            return "native"
        if flag.startswith("target-cpu="):
            return flag.split("=", 1)[1]
        if flag == "-C" and idx + 1 < len(flags):
            nxt = flags[idx + 1]
            if nxt.startswith("target-cpu="):
                return nxt.split("=", 1)[1]
        if lang == "ichor" and flag == "--release":
            return "native"
    return "default"


def normalize_binary_strip(bin_path: Path, enabled: bool = True) -> Tuple[Optional[int], bool]:
    """Strip native ELF/Mach-O binaries for apples-to-apples size/symbol comparison.

    Returns `(unstripped_size_bytes, normalized_strip)`.
    """
    if not enabled or not bin_path.is_file():
        return None, False
    try:
        data = bin_path.read_bytes()
    except OSError:
        return None, False
    fmt = detect_binary_format(data)
    if fmt not in ("ELF64", "ELF32", "Mach-O"):
        return None, False
    raw_size = len(data)
    if fmt in ("ELF64", "ELF32"):
        stripped, has_debug, _ = parse_elf_metadata(data)
        if stripped is True and has_debug is False:
            return raw_size, False
    strip_bin = shutil.which("strip")
    if not strip_bin:
        return raw_size, False
    cmd = [strip_bin, "-x", str(bin_path)] if fmt == "Mach-O" else [strip_bin, "--strip-all", str(bin_path)]
    try:
        proc = subprocess.run(cmd, capture_output=True, timeout=15)
        return raw_size, proc.returncode == 0
    except Exception:
        return raw_size, False


def inspect_binary(
    bin_path: Path,
    lang: str,
    build_flags: Sequence[str],
    *,
    toolchain_version: Optional[str] = None,
    unstripped_size_bytes: Optional[int] = None,
    normalized_strip: bool = False,
) -> BinaryMetadata:
    """Inspect a compiled binary and return structured metadata."""
    try:
        data = bin_path.read_bytes()
    except OSError:
        data = b""
    size_bytes = len(data)
    fmt = detect_binary_format(data)

    if fmt in ("ELF64", "ELF32"):
        stripped, has_debug_info, linking = parse_elf_metadata(data)
    else:
        stripped, has_debug_info, linking = None, None, "unknown"

    shared_libs = probe_shared_libraries(bin_path, fmt)
    if linking == "unknown" and fmt in ("ELF64", "ELF32", "Mach-O"):
        linking = "static" if not shared_libs else "dynamic"

    opt_level = infer_optimization_level(lang, build_flags)
    target_cpu = infer_target_cpu(lang, build_flags)
    if fmt == "script":
        runtime_config = "mock-script"
    elif linking == "static" and not shared_libs:
        runtime_config = "static-no-libc"
    elif lang == "blood":
        runtime_config = "blood-runtime-dynamic"
    elif linking == "dynamic":
        runtime_config = "libc-dynamic"
    else:
        runtime_config = f"{lang}-{linking}"

    return BinaryMetadata(
        format=fmt,
        size_bytes=size_bytes,
        unstripped_size_bytes=unstripped_size_bytes,
        normalized_strip=normalized_strip,
        stripped=stripped,
        has_debug_info=has_debug_info,
        linking=linking,
        shared_libraries=shared_libs,
        optimization_level=opt_level,
        target_cpu=target_cpu,
        runtime_config=runtime_config,
        build_flags=list(build_flags),
        toolchain_version=toolchain_version,
    )


def evaluate_comparison_conditions(
    targets: Dict[str, BinaryMetadata],
) -> ComparisonConditions:
    """Check whether all compared targets satisfy apples-to-apples build conditions."""
    checked = sorted(targets.keys())
    strip_normalized = any(m.normalized_strip for m in targets.values())
    mismatches: List[str] = []
    notes: List[str] = []

    if len(targets) < 2:
        return ComparisonConditions(
            apples_to_apples=True,
            strip_normalized=strip_normalized,
            checked_targets=checked,
            mismatches=mismatches,
            notes=notes,
        )

    opt_levels = {
        m.optimization_level for m in targets.values() if m.optimization_level != "unknown"
    }
    if len(opt_levels) > 1:
        detail = ", ".join(f"{k}={targets[k].optimization_level}" for k in checked)
        mismatches.append(f"optimization_level mismatch: {detail}")

    native = {
        k: v
        for k, v in targets.items()
        if v.format in ("ELF64", "ELF32", "Mach-O")
    }
    if len(native) >= 2:
        native_keys = sorted(native.keys())
        strip_vals = {m.stripped for m in native.values() if m.stripped is not None}
        if len(strip_vals) > 1:
            detail = ", ".join(
                f"{k}={'stripped' if native[k].stripped else 'unstripped'}"
                for k in native_keys
            )
            mismatches.append(f"strip_status mismatch: {detail}")

        debug_vals = {m.has_debug_info for m in native.values() if m.has_debug_info is not None}
        if len(debug_vals) > 1:
            detail = ", ".join(
                f"{k}={'debug_info' if native[k].has_debug_info else 'no_debug_info'}"
                for k in native_keys
            )
            mismatches.append(f"debug_info mismatch: {detail}")

        link_vals = {m.linking for m in native.values() if m.linking != "unknown"}
        if len(link_vals) > 1:
            detail = ", ".join(f"{k}={native[k].linking}" for k in native_keys)
            mismatches.append(f"linking_mode mismatch: {detail}")
    elif any(m.format == "script" for m in targets.values()):
        notes.append("mock script binary detected; ELF/Mach-O header parity checks skipped")

    if strip_normalized:
        notes.append("binaries were strip-normalized prior to size/runtime comparison")

    return ComparisonConditions(
        apples_to_apples=len(mismatches) == 0,
        strip_normalized=strip_normalized,
        checked_targets=checked,
        mismatches=mismatches,
        notes=notes,
    )
