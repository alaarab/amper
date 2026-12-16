"""`amper art build`: runs a unit's build.py in a clean scene and saves the result.

    blender -b --python-exit-code 1 -P run_build.py -- --job JOB

The job names the script, the output folder, the unit name, extra script arguments and extra
import folders. The unit's script sees its own path as __file__ and, after `--`, the
arguments `--out OUT` followed by the configured `build.args`, so a script written for a
game's own wrapper keeps working. Whatever the script leaves in the scene is saved as
OUT/<name>.blend, and a summary goes to the job's result file.
"""
import os
import runpy
import sys

import bpy

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import amper_art  # noqa: E402

job = amper_art.job()
script = job["script"]
os.environ["AMPER_ART_CONTEXT"] = job["context"]
for folder in reversed(job["python_path"]):
    sys.path.insert(0, folder)
sys.argv = [script, "--", "--out", job["out"]] + job.get("args", [])
os.makedirs(job["out"], exist_ok=True)

bpy.ops.wm.read_factory_settings(use_empty=True)
try:
    runpy.run_path(script, run_name="__main__")
except SystemExit as stop:
    if stop.code not in (None, 0):
        raise
bpy.context.view_layer.update()
bpy.context.scene.render.fps = job["fps"]
bpy.context.scene.render.fps_base = 1.0
bpy.ops.wm.save_as_mainfile(filepath=os.path.join(job["out"], job["name"] + ".blend"))
result = amper_art.summary(bpy.context.scene, job.get("armature"))
amper_art.write_json(job["result"], result)
print("AMPER_ART_DONE build %d meshes, %d triangles, %d bones"
      % (len(result["meshes"]), result["triangles"], result["bones"]))
