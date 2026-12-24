"""Compile each pipeline of a manifest for chips this Mac does not have, with Apple's offline compiler.

usage: offline.py DIR WORK METAL_TT CHIP...

A chip name ending in p is an iPhone's, any other a Mac's.
"""
import json
import os
import pathlib
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

source, work, translate, *chips = sys.argv[1:]
source, work = pathlib.Path(source), pathlib.Path(work)
platforms = {
    "macos": ("macosx", "air64-apple-macos14.0", "26.0"),
    "ios": ("iphoneos", "air64-apple-ios17.0", "26.0"),
}
workers = min(4, os.cpu_count() or 1)


def run(*command):
    done = subprocess.run([str(part) for part in command], capture_output=True, text=True)
    return done.returncode, (done.stderr + done.stdout).strip()[-600:]


def library(job):
    platform, file = job
    sdk, target, _ = platforms[platform]
    out = work / platform / (file + "lib")
    out.parent.mkdir(exist_ok=True)
    code, text = run("xcrun", "-sdk", sdk, "metal", "-target", target, "-std=metal3.1", "-w", source / file, "-o", out)
    return f"{platform} {file}: {text}" if code else None


def pipeline(job):
    chip, (vertex, vertex_name, fragment, fragment_name, targets) = job
    platform = "ios" if chip.endswith("p") else "macos"
    stem = f"{chip}-{fragment}"
    script = work / platform / (stem + ".mtlp-json")
    script.write_text(json.dumps({
        "libraries": {"paths": [{"label": "v", "path": vertex + "lib"}, {"label": "f", "path": fragment + "lib"}]},
        "pipelines": {"render_pipelines": [{
            "vertex_function": f"alias:v#{vertex_name}",
            "fragment_function": f"alias:f#{fragment_name}",
            "color_attachments": [{"pixel_format": "RGBA16Float"}] * int(targets),
            "depth_attachment_pixel_format": "Depth32Float",
        }]},
    }))
    version = platforms[platform][2]
    done = subprocess.run(
        [translate, "-arch", f"applegpu_{chip}", "-platform_version", platform, version, version, script.name,
         "-o", stem + ".out"], cwd=script.parent, capture_output=True, text=True)
    text = (done.stderr + done.stdout).strip()[-600:]
    return f"{chip} {fragment}: {text}" if done.returncode else None


rows = [line.split() for line in (source / "manifest.txt").read_text().splitlines()]
wanted = {"ios" if chip.endswith("p") else "macos" for chip in chips}
files = sorted({file for row in rows for file in (row[0], row[2])})
with ThreadPoolExecutor(workers) as pool:
    failed = [error for error in pool.map(library, [(p, f) for p in sorted(wanted) for f in files]) if error]
    if not failed:
        failed = [error for error in pool.map(pipeline, [(c, row) for c in chips for row in rows]) if error]
for error in failed:
    print("FAILED", error)
print(f"{len(rows)} pipelines for {' '.join(chips)}: {len(failed)} failed")
sys.exit(bool(failed) or not rows)
