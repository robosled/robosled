#!/usr/bin/env python3
"""Write a PyPI wheel for each release archive: the archive's own binary, so pip, pipx and uv
install the binary the release attested.

Usage: python3 -I scripts/wheel.py OUT_DIR robosled_<version>_<system>.tar.gz...

The wheel puts `robosled` in the environment's scripts directory and carries the archive's README
as the project description, its relative links made absolute, and its two license files. The Linux binaries are static musl builds,
so one wheel serves glibc and musl systems. Python standard library only.
"""

import base64
import hashlib
import os
import re
import sys
import tarfile
import zipfile

PLATFORMS = {
    "darwin_arm64": "macosx_11_0_arm64",
    "linux_amd64": "manylinux_2_17_x86_64.manylinux2014_x86_64.musllinux_1_1_x86_64",
    "linux_arm64": "manylinux_2_17_aarch64.manylinux2014_aarch64.musllinux_1_1_aarch64",
}
SUMMARY = "A memory-aware queue for coding agents' tests and builds, macOS and Linux"
LICENSES = ["LICENSE", "THIRD_PARTY_LICENSES.md"]
CLASSIFIERS = [
    "Development Status :: 5 - Production/Stable",
    "Environment :: Console",
    "Intended Audience :: Developers",
    "Operating System :: MacOS",
    "Operating System :: POSIX :: Linux",
    "Programming Language :: Rust",
    "Topic :: Software Development :: Build Tools",
    "Topic :: Software Development :: Testing",
]


def digest(data):
    return base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()


def absolute_links(readme, version):
    """The README with each repository-relative link target on GitHub, at the version's tag."""

    def absolute(match):
        view = "raw" if match[1].endswith((b".svg", b".gif", b".png")) else "blob"
        return f"](https://github.com/robosled/robosled/{view}/v{version}/".encode() + match[1] + b")"

    return re.sub(rb"\]\((?!#|[a-z]+:)/?([^()\s]+)\)", absolute, readme)


def wheel(archive, out_dir):
    match = re.fullmatch(r"robosled_(\d+\.\d+\.\d+)_(\w+)\.tar\.gz", os.path.basename(archive))
    if not match or match[2] not in PLATFORMS:
        sys.exit(f"wheel.py: not a release archive: {archive}")
    version, system = match[1], match[2]
    with tarfile.open(archive) as tar:
        names = ["robosled", "README.md", *LICENSES]
        member = {name: tar.extractfile(name).read() for name in names}
    info = f"robosled-{version}.dist-info"
    metadata = "".join(
        [
            "Metadata-Version: 2.4\nName: robosled\n",
            f"Version: {version}\nSummary: {SUMMARY}\nLicense-Expression: MIT\n",
            "".join(f"License-File: {name}\n" for name in LICENSES),
            "".join(f"Classifier: {name}\n" for name in CLASSIFIERS),
            "Keywords: coding-agents,memory-management,oom,swap,test-runner,build-tools,job-queue\n",
            "Project-URL: Homepage, https://robosled.dev\n",
            "Project-URL: Source, https://github.com/robosled/robosled\n",
            "Project-URL: Changelog, https://github.com/robosled/robosled/blob/main/CHANGELOG.md\n",
            "Project-URL: Issues, https://github.com/robosled/robosled/issues\n",
            "Description-Content-Type: text/markdown\n\n",
        ]
    ).encode() + absolute_links(member["README.md"], version)
    tag = f"py3-none-{PLATFORMS[system]}"
    tags = "".join(f"Tag: py3-none-{p}\n" for p in PLATFORMS[system].split("."))
    wheel_file = f"Wheel-Version: 1.0\nGenerator: robosled\nRoot-Is-Purelib: false\n{tags}"
    files = [
        (f"robosled-{version}.data/scripts/robosled", member["robosled"], 0o755),
        *((f"{info}/licenses/{name}", member[name], 0o644) for name in LICENSES),
        (f"{info}/METADATA", metadata, 0o644),
        (f"{info}/WHEEL", wheel_file.encode(), 0o644),
    ]
    record = "".join(f"{path},sha256={digest(data)},{len(data)}\n" for path, data, _ in files)
    record += f"{info}/RECORD,,\n"
    files.append((f"{info}/RECORD", record.encode(), 0o644))
    path = os.path.join(out_dir, f"robosled-{version}-{tag}.whl")
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as whl:
        for name, data, mode in files:
            entry = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            entry.external_attr = (0o100000 | mode) << 16
            entry.compress_type = zipfile.ZIP_DEFLATED
            whl.writestr(entry, data)
    print(path)


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    os.makedirs(sys.argv[1], exist_ok=True)
    for archive in sys.argv[2:]:
        wheel(archive, sys.argv[1])
