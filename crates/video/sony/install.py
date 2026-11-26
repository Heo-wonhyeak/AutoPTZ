"""Build the optional helper beside the licensed Sony macOS runtime."""
import argparse
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("headers", type=Path)
    parser.add_argument("runtime", type=Path)
    parser.add_argument("destination", type=Path, nargs="?",
                        default=Path.home() / "Library/Application Support/AutoPTZ/Sony")
    args = parser.parse_args()
    headers, runtime, dest = (p.resolve() for p in (args.headers, args.runtime, args.destination))
    for path in [headers / "CameraRemote_SDK.h", runtime / "libCr_Core.dylib", runtime / "CrAdapter"]:
        if not path.exists():
            parser.error(f"Missing Sony SDK component: {path}")
    if dest.exists():
        parser.error(f"Choose a new installation directory: {dest}")
    dest.parent.mkdir(parents=True, exist_ok=True)
    src = Path(__file__).resolve().parent
    with TemporaryDirectory(dir=dest.parent, prefix=".autoptz-sony-") as temp:
        work = Path(temp)
        bundle = work / "Sony"
        # Preserve the SDK sample's bundle-relative adapter layout and symlinks.
        shutil.copytree(runtime, bundle, symlinks=True)
        frameworks = bundle / "Contents/Frameworks"
        frameworks.mkdir(parents=True, exist_ok=True)
        (bundle / "CrAdapter").rename(frameworks / "CrAdapter")
        obj = work / "bridge.o"
        subprocess.run(["xcrun", "clang++", "-std=c++17", "-O2", "-isystem", headers,
                        "-c", src / "bridge.cpp", "-o", obj], check=True)
        subprocess.run(["rustc", "--edition=2021", "-O", src / "helper.rs",
                        "-C", f"link-arg={obj}", "-L", f"native={bundle}", "-l", "dylib=Cr_Core",
                        "-l", "c++", "-C", "link-arg=-Wl,-rpath,@executable_path",
                        "-o", bundle / "autoptz-sony"], check=True)
        bundle.rename(dest)
    print(dest / "autoptz-sony")


if __name__ == "__main__":
    main()
