#!/usr/bin/env python3
"""Resolve, fetch, verify, and cache the latest anomalyco/blood release.

Zero external dependencies (Python standard library only).

Resolution order for `ensure_blood_binary`:
  1. Explicit binary path (`--blood-bin`)
  2. `BLOOD_BIN` environment variable
  3. Latest release from https://github.com/anomalyco/blood/releases (unless
     disabled via `auto_fetch=False`, `BLOOD_AUTO_FETCH=0`, or `BLOOD_OFFLINE=1`),
     cached under `<install_root>/v<version>/blood` and symlinked to
     `<install_root>/bin/blood` with SHA-256 verification against `SHA256SUMS.txt`
  4. Fallback to an existing local `blood` binary (`PATH` or `~/.blood/bin/blood`)
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import json
import os
import platform
import re
import shutil
import stat
import sys
import tarfile
import tempfile
import urllib.error
import urllib.request
import zipfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Dict, Optional, Sequence, Tuple

BLOOD_GITHUB_REPO = "anomalyco/blood"
BLOOD_RELEASES_URL = f"https://github.com/{BLOOD_GITHUB_REPO}/releases"
BLOOD_LATEST_API_URL = f"https://api.github.com/repos/{BLOOD_GITHUB_REPO}/releases/latest"
BLOOD_LATEST_REDIRECT_URL = f"{BLOOD_RELEASES_URL}/latest"
DEFAULT_FALLBACK_VERSION = "0.0.30"
DEFAULT_TOOLCHAINS_PATH = Path(__file__).resolve().parent / "toolchains.json"

_TAG_VERSION_RE = re.compile(r"v?([0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?)")
_REDIRECT_TAG_RE = re.compile(r"/releases/tag/v?([^/?#]+)")


@dataclass(frozen=True)
class BloodReleaseResolution:
    version: str
    tag: str
    source: str
    release_url: str
    warning: Optional[str] = None

    def to_dict(self) -> Dict[str, Any]:
        return dataclasses.asdict(self)


@dataclass(frozen=True)
class BloodBinaryResult:
    binary: Optional[Path]
    version: Optional[str]
    source: str
    warning: Optional[str] = None

    def to_dict(self) -> Dict[str, Any]:
        return {
            "binary": str(self.binary) if self.binary is not None else None,
            "version": self.version,
            "source": self.source,
            "warning": self.warning,
        }


def normalize_version(raw: str) -> str:
    """Strip a leading 'v' and validate a Blood release version string."""
    cleaned = raw.strip()
    m = _TAG_VERSION_RE.fullmatch(cleaned)
    if not m:
        raise ValueError(f"Invalid Blood release version: {raw!r}")
    return m.group(1)


def load_fallback_blood_version(
    toolchains_path: Optional[Path] = None,
) -> str:
    """Read the fallback/locked Blood version from bench/toolchains.json."""
    tc_path = toolchains_path if toolchains_path is not None else DEFAULT_TOOLCHAINS_PATH
    try:
        if tc_path.is_file():
            data = json.loads(tc_path.read_text(encoding="utf-8"))
            blood_cfg = (data.get("toolchains") or {}).get("blood") or {}
            locked = blood_cfg.get("locked_version")
            if isinstance(locked, str) and locked.strip():
                return normalize_version(locked)
    except Exception:
        pass
    return DEFAULT_FALLBACK_VERSION


def platform_asset_name(
    version: str,
    system: Optional[str] = None,
    machine: Optional[str] = None,
) -> str:
    """Return the official anomalyco/blood release archive filename for host OS/arch."""
    ver = normalize_version(version)
    sys_name = (system if system is not None else platform.system()).lower()
    mach = (machine if machine is not None else platform.machine()).lower()

    if mach in ("x86_64", "amd64"):
        arch = "x86_64"
    elif mach in ("aarch64", "arm64"):
        arch = "arm64"
    else:
        raise RuntimeError(f"Unsupported CPU architecture for Blood release: {mach!r}")

    if sys_name.startswith("linux"):
        return f"blood-{ver}-linux-{arch}.tar.gz"
    if sys_name == "darwin":
        if arch != "arm64":
            raise RuntimeError(f"Unsupported macOS architecture for Blood release: {arch!r}")
        return f"blood-{ver}-macos-arm64.tar.gz"
    if sys_name.startswith(("win", "msys", "cygwin")):
        if arch != "x86_64":
            raise RuntimeError(f"Unsupported Windows architecture for Blood release: {arch!r}")
        return f"blood-{ver}-windows-x86_64.zip"

    raise RuntimeError(f"Unsupported OS for Blood release: {sys_name!r}")


def _github_headers() -> Dict[str, str]:
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "ichor-benchmark-harness",
    }
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    return headers


def _default_urlopen(req: urllib.request.Request, timeout: float = 15.0) -> Any:
    return urllib.request.urlopen(req, timeout=timeout)


def resolve_latest_blood_release(
    requested_version: Optional[str] = None,
    *,
    offline: Optional[bool] = None,
    toolchains_path: Optional[Path] = None,
    timeout: float = 15.0,
    opener: Optional[Callable[..., Any]] = None,
) -> BloodReleaseResolution:
    """Resolve the target anomalyco/blood release version.

    - If `requested_version` (or `BLOOD_VERSION` env var) is a specific version
      (e.g. `0.0.30` or `v0.0.30`), returns that exact version without network access.
    - Otherwise resolves the latest release from GitHub Releases API, falling back
      to the `/releases/latest` HTTP redirect (never API rate-limited), and finally
      to the fallback version in `bench/toolchains.json`.
    """
    req_ver = requested_version
    if req_ver is None:
        req_ver = os.environ.get("BLOOD_VERSION")

    if req_ver and req_ver.strip().lower() != "latest":
        ver = normalize_version(req_ver)
        tag = f"v{ver}"
        return BloodReleaseResolution(
            version=ver,
            tag=tag,
            source="explicit",
            release_url=f"{BLOOD_RELEASES_URL}/tag/{tag}",
        )

    fallback_ver = load_fallback_blood_version(toolchains_path)
    is_offline = (
        offline
        if offline is not None
        else os.environ.get("BLOOD_OFFLINE", "").strip().lower() in ("1", "true", "yes")
    )
    if is_offline:
        tag = f"v{fallback_ver}"
        return BloodReleaseResolution(
            version=fallback_ver,
            tag=tag,
            source="fallback_offline",
            release_url=f"{BLOOD_RELEASES_URL}/tag/{tag}",
            warning="Offline mode enabled; using fallback Blood version from bench/toolchains.json.",
        )

    open_fn = opener if opener is not None else _default_urlopen
    api_err: Optional[str] = None

    # 1. Primary: GitHub Releases API
    try:
        req = urllib.request.Request(BLOOD_LATEST_API_URL, headers=_github_headers())
        with open_fn(req, timeout=timeout) as resp:
            payload = json.loads(resp.read().decode("utf-8"))
        tag_name = payload.get("tag_name")
        if isinstance(tag_name, str) and tag_name.strip():
            ver = normalize_version(tag_name)
            tag = f"v{ver}"
            return BloodReleaseResolution(
                version=ver,
                tag=tag,
                source="github_api",
                release_url=f"{BLOOD_RELEASES_URL}/tag/{tag}",
            )
        api_err = "GitHub API response missing tag_name"
    except Exception as exc:
        api_err = str(exc)

    # 2. Secondary: GitHub /releases/latest redirect (avoids GitHub API rate limits)
    redirect_err: Optional[str] = None
    try:
        req = urllib.request.Request(
            BLOOD_LATEST_REDIRECT_URL,
            headers={"User-Agent": "ichor-benchmark-harness"},
            method="HEAD",
        )
        with open_fn(req, timeout=timeout) as resp:
            final_url = resp.geturl()
        m = _REDIRECT_TAG_RE.search(final_url)
        if m:
            ver = normalize_version(m.group(1))
            tag = f"v{ver}"
            return BloodReleaseResolution(
                version=ver,
                tag=tag,
                source="github_redirect",
                release_url=f"{BLOOD_RELEASES_URL}/tag/{tag}",
                warning=f"GitHub API lookup failed ({api_err}); resolved via releases/latest redirect.",
            )
        redirect_err = f"Could not parse release tag from redirected URL: {final_url!r}"
    except Exception as exc:
        redirect_err = str(exc)

    # 3. Fallback: locked/fallback version from bench/toolchains.json
    tag = f"v{fallback_ver}"
    return BloodReleaseResolution(
        version=fallback_ver,
        tag=tag,
        source="fallback",
        release_url=f"{BLOOD_RELEASES_URL}/tag/{tag}",
        warning=(
            f"Unable to resolve latest anomalyco/blood release from GitHub "
            f"(api: {api_err}; redirect: {redirect_err}); falling back to v{fallback_ver}."
        ),
    )


def parse_sha256sums(text: str, asset_name: str) -> Optional[str]:
    """Extract the expected hex SHA-256 digest for `asset_name` from SHA256SUMS.txt."""
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        parts = stripped.split()
        if len(parts) < 2:
            continue
        digest = parts[0].lower()
        fname = parts[-1].lstrip("*")
        if fname == asset_name and re.fullmatch(r"[0-9a-f]{64}", digest):
            return digest
    return None


def compute_file_sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def verify_file_sha256(path: Path, expected_sha256: str) -> None:
    actual = compute_file_sha256(path)
    if actual.lower() != expected_sha256.lower():
        raise RuntimeError(
            f"SHA-256 mismatch for {path.name}: expected {expected_sha256}, got {actual}"
        )


def _safe_extract_tar(archive_path: Path, dest_dir: Path) -> None:
    dest_resolved = dest_dir.resolve()
    with tarfile.open(archive_path, "r:gz") as tf:
        for member in tf.getmembers():
            target = (dest_dir / member.name).resolve()
            if not (target == dest_resolved or str(target).startswith(str(dest_resolved) + os.sep)):
                raise RuntimeError(f"Refusing to extract archive member outside destination: {member.name}")
        if sys.version_info >= (3, 12):
            tf.extractall(dest_dir, filter="data")
        else:
            tf.extractall(dest_dir)


def _safe_extract_zip(archive_path: Path, dest_dir: Path) -> None:
    dest_resolved = dest_dir.resolve()
    with zipfile.ZipFile(archive_path, "r") as zf:
        for name in zf.namelist():
            target = (dest_dir / name).resolve()
            if not (target == dest_resolved or str(target).startswith(str(dest_resolved) + os.sep)):
                raise RuntimeError(f"Refusing to extract zip member outside destination: {name}")
        zf.extractall(dest_dir)


def _find_extracted_blood_binary(version_dir: Path) -> Optional[Path]:
    exe_names = ("blood.exe", "blood") if os.name == "nt" else ("blood",)
    for rel in exe_names:
        cand = version_dir / rel
        if cand.is_file():
            return cand
        cand_bin = version_dir / "bin" / rel
        if cand_bin.is_file():
            return cand_bin
    return None


def _update_bin_symlink(install_root: Path, blood_exe: Path) -> Path:
    bin_dir = install_root / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    link_name = "blood.exe" if os.name == "nt" else "blood"
    link_path = bin_dir / link_name
    try:
        if link_path.is_symlink() or link_path.exists():
            link_path.unlink()
        link_path.symlink_to(blood_exe)
        return link_path
    except OSError:
        # Fallback if symlinks are unavailable (e.g. restricted Windows)
        return blood_exe


def _download_to_file(
    url: str,
    dest: Path,
    *,
    timeout: float = 120.0,
    opener: Optional[Callable[..., Any]] = None,
) -> None:
    open_fn = opener if opener is not None else _default_urlopen
    req = urllib.request.Request(url, headers={"User-Agent": "ichor-benchmark-harness"})
    with open_fn(req, timeout=timeout) as resp, dest.open("wb") as out:
        shutil.copyfileobj(resp, out)


def fetch_blood_release(
    version: str,
    *,
    install_root: Optional[Path] = None,
    system: Optional[str] = None,
    machine: Optional[str] = None,
    timeout: float = 120.0,
    opener: Optional[Callable[..., Any]] = None,
) -> Path:
    """Ensure anomalyco/blood `v<version>` is cached under `install_root` and return its binary."""
    ver = normalize_version(version)
    tag = f"v{ver}"
    root = (install_root if install_root is not None else (Path.home() / ".blood")).expanduser()
    version_dir = root / tag

    existing = _find_extracted_blood_binary(version_dir)
    if existing is not None and os.access(existing, os.X_OK):
        _update_bin_symlink(root, existing)
        return existing.resolve()

    asset_name = platform_asset_name(ver, system=system, machine=machine)
    base_url = f"{BLOOD_RELEASES_URL}/download/{tag}"
    archive_url = f"{base_url}/{asset_name}"
    sums_url = f"{base_url}/SHA256SUMS.txt"

    root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f"blood_fetch_{ver}_", dir=str(root)) as tmp:
        tmp_path = Path(tmp)
        archive_path = tmp_path / asset_name
        sums_path = tmp_path / "SHA256SUMS.txt"
        extract_dir = tmp_path / "extract"
        extract_dir.mkdir(parents=True, exist_ok=True)

        _download_to_file(archive_url, archive_path, timeout=timeout, opener=opener)

        # Verify SHA-256 against the release's SHA256SUMS.txt
        _download_to_file(sums_url, sums_path, timeout=min(timeout, 30.0), opener=opener)
        expected_sha = parse_sha256sums(sums_path.read_text(encoding="utf-8"), asset_name)
        if expected_sha is None:
            raise RuntimeError(
                f"SHA256SUMS.txt for {tag} did not contain an entry for {asset_name}"
            )
        verify_file_sha256(archive_path, expected_sha)

        if asset_name.endswith(".tar.gz"):
            _safe_extract_tar(archive_path, extract_dir)
        elif asset_name.endswith(".zip"):
            _safe_extract_zip(archive_path, extract_dir)
        else:
            raise RuntimeError(f"Unsupported archive format: {asset_name}")

        extracted_exe = _find_extracted_blood_binary(extract_dir)
        if extracted_exe is None:
            raise RuntimeError(
                f"Extracted {asset_name} for {tag} but did not find a 'blood' executable"
            )
        if os.name != "nt":
            extracted_exe.chmod(extracted_exe.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

        if version_dir.exists():
            shutil.rmtree(version_dir)
        shutil.move(str(extract_dir), str(version_dir))

    final_exe = _find_extracted_blood_binary(version_dir)
    if final_exe is None:
        raise RuntimeError(f"Blood binary missing after install into {version_dir}")
    _update_bin_symlink(root, final_exe)
    return final_exe.resolve()


def detect_local_blood_binary(
    explicit_path: Optional[str] = None,
    *,
    install_root: Optional[Path] = None,
) -> Optional[Path]:
    """Locate an already-installed local `blood` binary without network access."""
    root = (install_root if install_root is not None else (Path.home() / ".blood")).expanduser()
    candidates = [
        explicit_path,
        os.environ.get("BLOOD_BIN"),
        shutil.which("blood"),
        str(root / "bin" / "blood"),
    ]
    for cand in candidates:
        if not cand:
            continue
        p = Path(cand).expanduser()
        if p.is_file() and os.access(p, os.X_OK):
            return p.resolve()
    return None


def ensure_blood_binary(
    explicit_path: Optional[str] = None,
    *,
    requested_version: Optional[str] = None,
    auto_fetch: Optional[bool] = None,
    install_root: Optional[Path] = None,
    offline: Optional[bool] = None,
    toolchains_path: Optional[Path] = None,
    timeout: float = 120.0,
    opener: Optional[Callable[..., Any]] = None,
) -> BloodBinaryResult:
    """Resolve and (by default) fetch the latest anomalyco/blood release binary.

    Precedence:
      1. `explicit_path` (`--blood-bin`)
      2. `BLOOD_BIN` environment variable
      3. Latest release resolution + cache/fetch from GitHub Releases (when `auto_fetch` is enabled)
      4. Fallback to an existing local `blood` binary on `PATH` or `~/.blood/bin/blood`
    """
    # 1. Explicit path override
    if explicit_path:
        p = Path(explicit_path).expanduser()
        if p.is_file() and os.access(p, os.X_OK):
            return BloodBinaryResult(binary=p.resolve(), version=None, source="explicit_bin")
        found = shutil.which(explicit_path)
        if found:
            return BloodBinaryResult(binary=Path(found).resolve(), version=None, source="explicit_bin")
        return BloodBinaryResult(
            binary=None,
            version=None,
            source="explicit_bin_missing",
            warning=f"Specified Blood binary not found or not executable: {explicit_path}",
        )

    # 2. BLOOD_BIN environment variable override
    env_bin = os.environ.get("BLOOD_BIN")
    if env_bin:
        p = Path(env_bin).expanduser()
        if p.is_file() and os.access(p, os.X_OK):
            return BloodBinaryResult(binary=p.resolve(), version=None, source="env_blood_bin")
        found = shutil.which(env_bin)
        if found:
            return BloodBinaryResult(binary=Path(found).resolve(), version=None, source="env_blood_bin")

    # 3. Auto-fetch latest release (enabled by default unless disabled via flag/env)
    eff_auto_fetch = (
        auto_fetch
        if auto_fetch is not None
        else os.environ.get("BLOOD_AUTO_FETCH", "1").strip().lower() not in ("0", "false", "no")
    )
    eff_offline = (
        offline
        if offline is not None
        else os.environ.get("BLOOD_OFFLINE", "").strip().lower() in ("1", "true", "yes")
    )

    fetch_warning: Optional[str] = None
    if eff_auto_fetch:
        resolution = resolve_latest_blood_release(
            requested_version=requested_version,
            offline=eff_offline,
            toolchains_path=toolchains_path,
            timeout=min(timeout, 15.0),
            opener=opener,
        )
        root = (install_root if install_root is not None else (Path.home() / ".blood")).expanduser()
        cached = _find_extracted_blood_binary(root / resolution.tag)
        if cached is not None and os.access(cached, os.X_OK):
            _update_bin_symlink(root, cached)
            return BloodBinaryResult(
                binary=cached.resolve(),
                version=resolution.version,
                source=f"cached:{resolution.source}",
                warning=resolution.warning,
            )

        if not eff_offline:
            try:
                fetched = fetch_blood_release(
                    resolution.version,
                    install_root=root,
                    timeout=timeout,
                    opener=opener,
                )
                return BloodBinaryResult(
                    binary=fetched,
                    version=resolution.version,
                    source=f"fetched:{resolution.source}",
                    warning=resolution.warning,
                )
            except Exception as exc:
                fetch_warning = (
                    f"Failed to fetch anomalyco/blood {resolution.tag} from {BLOOD_RELEASES_URL}: {exc}"
                )
        else:
            fetch_warning = resolution.warning

    # 4. Local fallback (PATH or ~/.blood/bin/blood)
    local_bin = detect_local_blood_binary(None, install_root=install_root)
    if local_bin is not None:
        return BloodBinaryResult(
            binary=local_bin,
            version=None,
            source="local_fallback" if fetch_warning else "local",
            warning=fetch_warning,
        )

    return BloodBinaryResult(
        binary=None,
        version=None,
        source="unavailable",
        warning=fetch_warning,
    )


def _build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Resolve and install the latest anomalyco/blood release from GitHub Releases."
    )
    parser.add_argument(
        "--version",
        default=None,
        help="Target Blood version ('latest' or semver like '0.0.30'; default: BLOOD_VERSION or 'latest').",
    )
    parser.add_argument(
        "--install-root",
        type=Path,
        default=None,
        help="Installation cache root (default: ~/.blood).",
    )
    parser.add_argument(
        "--resolve-only",
        action="store_true",
        help="Only resolve the release version without downloading or extracting.",
    )
    parser.add_argument(
        "--offline",
        action="store_true",
        help="Do not access the network; use fallback version / local cache only.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Print result as JSON.",
    )
    parser.add_argument(
        "--github-output",
        action="store_true",
        help="Append version/tag/binary outputs to $GITHUB_OUTPUT when running in GitHub Actions.",
    )
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = _build_arg_parser()
    args = parser.parse_args(argv)

    resolution = resolve_latest_blood_release(
        requested_version=args.version,
        offline=args.offline,
    )
    if resolution.warning:
        print(f"WARNING: {resolution.warning}", file=sys.stderr)

    binary_path: Optional[Path] = None
    if not args.resolve_only:
        if args.offline:
            res = ensure_blood_binary(
                requested_version=resolution.version,
                auto_fetch=True,
                install_root=args.install_root,
                offline=True,
            )
            if res.binary is None:
                print(
                    f"ERROR: Blood {resolution.tag} not cached locally and --offline was set.",
                    file=sys.stderr,
                )
                return 1
            binary_path = res.binary
        else:
            binary_path = fetch_blood_release(
                resolution.version,
                install_root=args.install_root,
            )

    if args.github_output:
        gh_out = os.environ.get("GITHUB_OUTPUT")
        if gh_out:
            with Path(gh_out).open("a", encoding="utf-8") as f:
                f.write(f"version={resolution.version}\n")
                f.write(f"tag={resolution.tag}\n")
                f.write(f"source={resolution.source}\n")
                if binary_path is not None:
                    f.write(f"binary={binary_path}\n")

    payload: Dict[str, Any] = resolution.to_dict()
    if binary_path is not None:
        payload["binary"] = str(binary_path)

    if args.json:
        print(json.dumps(payload, indent=2))
    elif binary_path is not None:
        print(str(binary_path))
    else:
        print(resolution.version)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
