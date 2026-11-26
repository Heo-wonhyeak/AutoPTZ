"""Build a standalone Sony helper, or embed it from a distributor's verified SDK archive."""
import argparse
import filecmp
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from zipfile import ZipFile


SRC = Path(__file__).resolve().parent
WIFI_LIBRARIES = ("libCr_Core.dylib", "CrAdapter/libCr_PTP_IP.dylib", "CrAdapter/libssh2.dylib")
OSS_DIR = Path("SourceCodeOfOpenSourceSoftware")
OSS_LICENSES = {"libssh2.zip": "libssh2/COPYING", "openssl.zip": "openssl/LICENSE.txt"}


def unpack_wifi_sdk(root, notices):
    """Expose only the Wi-Fi inputs from Sony's nested macOS distribution."""
    sample_root = root / "RemoteCli"
    sample_notice = Path("RemoteCli/OSS-notices.md")
    required = {str(sample_notice), *(str(OSS_DIR / member) for member in OSS_LICENSES.values())}
    if not required.issubset(notices):
        raise ValueError(f"Wi-Fi 런타임 필수 고지 목록을 확인하세요: {sorted(required)}")
    with ZipFile(root / "RemoteCli.zip") as sample:
        for name in sample.namelist():
            if Path(name).parent == Path("app/CRSDK") and name.endswith(".h"):
                sample.extract(name, sample_root)
        for library in WIFI_LIBRARIES:
            sample.extract(f"external/crsdk/{library}", sample_root)
        marker = b"## copyright notice and disclaimer for OSS"
        _, heading, body = sample.read("README.md").partition(marker)
        if not heading:
            raise ValueError("RemoteCli README에서 원본 OSS 고지를 찾을 수 없습니다.")
        (root / sample_notice).write_bytes(heading + body)
    for archive, member in OSS_LICENSES.items():
        with ZipFile(root / OSS_DIR / archive) as source:
            source.extract(member, root / OSS_DIR)


def release_metadata(manifest, digest):
    """The distributor supplies this independent approval record after official acquisition."""
    data = json.loads(manifest.read_text(encoding="utf-8"))
    if not isinstance(data, dict) or data.get("purpose") != "sony-sdk-release":
        raise ValueError("배포자가 검토한 sony-sdk-release 매니페스트가 필요합니다.")
    if data.get("archive_sha256") != digest:
        raise ValueError(f"정식 원본 인수 기록과 SDK 압축 파일의 SHA-256이 다릅니다: {digest}")
    return data.get("min_macos"), data.get("notices")


def prepare_library(source, dest):
    shutil.copy2(source, dest)
    if not filecmp.cmp(source, dest, shallow=False):
        raise ValueError(f"SDK 원본과 복사한 라이브러리의 내용이 다릅니다: {dest.name}")
    archs = subprocess.check_output(["lipo", "-archs", dest], text=True).split()
    if "arm64" not in archs:
        raise ValueError(f"arm64 라이브러리가 필요합니다: {source.name}")
    if subprocess.run(["codesign", "--verify", "--strict", dest], capture_output=True).returncode == 0:
        return  # Preserve all slices and signatures when the original verifies.
    unsigned = set()
    for arch in archs:
        commands = subprocess.check_output(["otool", "-arch", arch, "-l", dest], text=True)
        if "cmd LC_CODE_SIGNATURE" in commands:
            # Never turn an invalid existing signature into a valid local one.
            subprocess.run(["codesign", "--verify", "--strict", "--architecture", arch, dest], check=True)
        else:
            unsigned.add(arch)
    if not unsigned:
        raise ValueError(f"SDK 원본 서명을 검증하지 못했습니다: {source.name}")
    if len(archs) > 1:
        with TemporaryDirectory(dir=dest.parent) as temp:
            thin = Path(temp) / dest.name
            subprocess.run(["lipo", dest, "-thin", "arm64", "-output", thin], check=True)
            thin.replace(dest)
    if "arm64" in unsigned:
        subprocess.run(["codesign", "--sign", "-", dest], check=True)


def build_helper(headers, runtime, executable, rpaths, adapter=None, nested_wifi=False):
    for path in [headers / "CameraRemote_SDK.h", headers / "IDeviceCallback.h",
                 runtime / "libCr_Core.dylib"]:
        if not path.is_file():
            raise ValueError(f"필수 Sony SDK 파일이 없습니다: {path}")

    with TemporaryDirectory(prefix="autoptz-bridge-") as temp:
        obj = Path(temp) / "bridge.o"
        arch = ["-arch", "arm64"] if adapter else []
        subprocess.run(["xcrun", "clang++", *arch, "-std=c++17", "-O2", "-isystem", headers,
                        "-c", SRC / "bridge.cpp", "-o", obj], check=True)
        env = os.environ.copy()
        env.pop("AUTOPTZ_BUNDLED_IP_ADAPTER", None)
        target = []
        if adapter:
            env["AUTOPTZ_BUNDLED_IP_ADAPTER"] = adapter
            target = ["--target", "aarch64-apple-darwin"]
            if nested_wifi:
                target.extend(["--cfg", "sony_nested_wifi"])
        link = []
        for path in rpaths:
            link.extend(["-C", f"link-arg=-Wl,-rpath,{path}"])
        subprocess.run(["rustc", "--edition=2021", "-O", *target, SRC / "helper.rs",
                        "-C", f"link-arg={obj}", "-L", f"native={runtime}", "-l", "dylib=Cr_Core",
                        "-l", "c++", *link, "-o", executable], check=True, env=env)


def standalone():
    parser = argparse.ArgumentParser(description="기존 독립형 Sony 헬퍼 설치")
    parser.add_argument("headers", type=Path)
    parser.add_argument("runtime", type=Path)
    parser.add_argument("destination", type=Path, nargs="?",
                        default=Path.home() / "Library/Application Support/AutoPTZ/Sony")
    args = parser.parse_args()
    headers, runtime, dest = (p.resolve() for p in (args.headers, args.runtime, args.destination))
    if dest.exists():
        parser.error(f"Choose a new installation directory: {dest}")
    dest.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=dest.parent, prefix=".autoptz-sony-") as temp:
        bundle = Path(temp) / "Sony"
        shutil.copytree(runtime, bundle, symlinks=True)
        frameworks = bundle / "Contents/Frameworks"
        frameworks.mkdir(parents=True, exist_ok=True)
        (bundle / "CrAdapter").rename(frameworks / "CrAdapter")
        build_helper(headers, bundle, bundle / "autoptz-sony", ["@executable_path"])
        bundle.rename(dest)
    print(dest / "autoptz-sony")


def copy_runtime(source, frameworks):
    adapter_dir = frameworks / "CrAdapter"
    adapter_dir.mkdir(parents=True)
    # Ship runtime libraries only. Preserve internal version symlinks, original
    # signatures and notices; reject links to the SDK or build machine.
    for directory, dest in [(source, frameworks), (source / "CrAdapter", adapter_dir)]:
        for path in directory.glob("*.dylib"):
            if not path.resolve(strict=True).is_relative_to(source) or not path.is_file():
                raise ValueError(f"SDK 밖을 참조하는 라이브러리: {path}")
            if path.is_symlink():
                link = os.readlink(path)
                if os.path.isabs(link):
                    raise ValueError(f"이동할 수 없는 절대 경로 링크: {path}")
                (dest / path.name).symlink_to(link)
            else:
                prepare_library(path, dest / path.name)
    adapters = [p for p in adapter_dir.glob("*.dylib")
                if p.name in ("libCr_PTP_IP.dylib", "Cr_PTP_IP.dylib")]
    if len(adapters) != 1:
        raise ValueError("정식 CrAdapter의 Cr_PTP_IP macOS 라이브러리가 필요합니다.")
    return adapters[0].name


def check_macho(path, contents, min_macos):
    subprocess.run(["lipo", path, "-verify_arch", "arm64"], check=True)
    subprocess.run(["codesign", "--verify", "--strict", path], check=True)
    # Disallow fallback to installed SDKs, Homebrew or build-directory paths.
    # Inspect ARM load commands (including LC_RPATH), not just the host slice.
    listing = subprocess.check_output(["otool", "-arch", "arm64", "-l", path], text=True)
    build = re.search(r"\bplatform (?:1|MACOS|macos)\s+minos ([\d.]+)", listing)
    def version(text):
        return (list(map(int, text.split("."))) + [0, 0])[:3]
    if not build or version(build[1]) > version(min_macos):
        raise ValueError(f"macOS {min_macos} arm64에서 지원하지 않는 바이너리: {path.name}")
    bases = {"@loader_path": [path.parent], "@executable_path": [contents / "MacOS"],
             "@rpath": [contents / "Frameworks", contents / "Frameworks/CrAdapter"]}
    for command in re.split(r"^Load command \d+$", listing, flags=re.M)[1:]:
        if "cmd LC_ID_DYLIB\n" in command:
            continue  # self ID (a dlopen-only plugin may have an absolute build ID)
        match = re.search(r"^\s+(?:name|path) (.+) \(offset \d+\)$", command, re.M)
        if not match:
            continue
        ref = match[1]
        if ref.startswith(("/usr/lib/", "/System/Library/")):
            continue
        prefix, _, tail = ref.partition("/")
        candidates = [(base / tail).resolve() for base in bases.get(prefix, [])]
        if not any(p.is_relative_to(contents) and p.exists() for p in candidates):
            raise ValueError(f"앱 안에서 해석할 수 없는 Mach-O 경로: {path.name} → {ref}")


def embed():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("contents", type=Path)
    sdk = parser.add_mutually_exclusive_group(required=True)
    sdk.add_argument("--sony-sdk", type=Path, help="Sony에서 취득한 원본 ZIP/tar")
    sdk.add_argument("--test-sdk", type=Path, help="기기 없는 검증에만 쓰는 시험용 ZIP/tar")
    parser.add_argument("--release-manifest", type=Path, help="배포자가 별도 관리하는 정식 원본 인수 기록(JSON)")
    parser.add_argument("--notice", action="append", help="시험용 압축 안의 고지 파일")
    parser.add_argument("--min-macos", help="시험용 빌드의 지원 macOS 하한")
    args = parser.parse_args(sys.argv[2:])
    contents = args.contents.resolve()
    plist = contents / "Info.plist"
    info = plistlib.loads(plist.read_bytes())
    if args.test_sdk and "TEST" not in info["CFBundleDisplayName"]:
        parser.error("시험용 SDK는 TEST로 표시한 앱에서만 사용할 수 있습니다.")
    if args.sony_sdk and (not args.release_manifest or args.notice or args.min_macos):
        parser.error("정식 --sony-sdk에는 별도 --release-manifest가 필요합니다. 필수 고지와 지원 macOS는 그 기록에서 읽습니다.")
    if args.test_sdk and args.release_manifest:
        parser.error("시험용 --test-sdk에는 배포용 매니페스트를 사용할 수 없습니다.")
    with TemporaryDirectory(prefix="autoptz-official-sdk-") as temp:
        work = Path(temp).resolve()
        archive = work / "source"
        # Inspect and unpack the same bytes, even if the supplied path is replaced.
        shutil.copyfile(args.sony_sdk or args.test_sdk, archive)
        digest = hashlib.sha256()
        with archive.open("rb") as stream:
            for block in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(block)
        if args.sony_sdk:
            min_macos, notice_paths = release_metadata(args.release_manifest, digest.hexdigest())
        else:
            min_macos, notice_paths = args.min_macos, args.notice
        if (not isinstance(notice_paths, list) or not notice_paths or
                not all(isinstance(p, str) and p.strip() for p in notice_paths)):
            raise ValueError("필수 재배포 고지 파일의 상대 경로 목록이 필요합니다.")
        if not isinstance(min_macos, str) or not re.fullmatch(r"\d+\.\d+(?:\.\d+)?", min_macos) or int(min_macos.split(".")[0]) < 12:
            raise ValueError("고지 파일과 12.0 이상의 지원 macOS 버전이 필요합니다.")
        root = work / "sdk"
        root.mkdir()
        subprocess.run(["/usr/bin/tar", "-xf", archive, "-C", root], check=True)
        nested_wifi = bool(args.sony_sdk and (root / "RemoteCli.zip").is_file())
        if nested_wifi:
            unpack_wifi_sdk(root, notice_paths)
        cores = list(root.glob("**/external/crsdk/libCr_Core.dylib"))
        if len(cores) != 1:
            raise ValueError("동일 배포판의 app/CRSDK 및 external/crsdk가 포함된 macOS SDK 원본이 필요합니다.")
        runtime = cores[0].parent
        headers = runtime.parent.parent / "app/CRSDK"
        notices = contents / "Resources/Sony-Licenses"
        notices.mkdir()
        for rel in map(Path, notice_paths):
            source = root / rel
            if (rel.is_absolute() or ".." in rel.parts or not source.resolve().is_relative_to(root)
                    or not source.is_file() or not source.stat().st_size
                    or source.suffix.lower() not in ("", ".txt", ".md", ".rtf", ".pdf", ".html", ".htm")):
                raise ValueError(f"원본 내 재배포 고지 파일을 지정하세요: {rel}")
            dest = notices / "Original" / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, dest)
        if args.sony_sdk:
            shutil.copyfile(SRC / "Distribution.ko.txt", notices / "AutoPTZ.txt")
            # Keep only the public fields of the distributor's acquisition record.
            public_record = {"purpose": "sony-sdk-release", "archive_sha256": digest.hexdigest(),
                             "min_macos": min_macos, "notices": notice_paths}
            (notices / "SDK-acquisition.json").write_text(
                json.dumps(public_record, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        else:
            (notices / "TEST-ONLY.txt").write_text("시험용 SDK · 운영 배포 금지\n")
        (notices / "SDK-SHA256.txt").write_text(digest.hexdigest() + "\n")
        frameworks = contents / "Frameworks"
        adapter = copy_runtime(runtime, frameworks)
        executable = contents / "MacOS/autoptz-sony"
        os.environ["MACOSX_DEPLOYMENT_TARGET"] = min_macos
        build_helper(headers, frameworks, executable, ["@executable_path/../Frameworks",
                     "@executable_path/../Frameworks/CrAdapter"], adapter, nested_wifi)
        subprocess.run(["codesign", "--force", "--sign", "-", executable], check=True)
        for path in [executable, *frameworks.rglob("*.dylib")]:
            if not path.resolve(strict=True).is_relative_to(contents):
                raise ValueError(f"앱 외부 라이브러리: {path}")
            check_macho(path, contents, min_macos)
        info["LSMinimumSystemVersion"] = min_macos
        plist.write_bytes(plistlib.dumps(info))


if __name__ == "__main__":
    try:
        if sys.argv[1:2] == ["bundle"]:
            embed()
        else:
            standalone()
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        sys.exit(str(exc))
