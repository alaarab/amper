"""`amper art review`: the frames of a unit's contact sheet, rendered from its saved .blend.

    blender -b UNIT.blend --python-exit-code 1 -P render_review.py -- --job JOB

Renders, into the job's frames folder, square tiles of the unit alone (everything else in the
scene is hidden from the render) under a fixed neutral light, on a transparent background:
    turn_NN.png       the turntable: the pose the job names, from `turntable` sides at a
                      slight elevation, starting at the front (Blender's -Y) and turning
                      towards the unit's left (+X).
    pose_RR_NN.png    for each clip row: the frames the job lists, from one three-quarter
                      camera framed to hold every one of them, so motion reads as motion.
    reference_N.png   each reference image, converted to PNG (Blender reads JPEG, WebP and
                      more; the sheet is laid out from PNG).
The job names the turntable and pose files, by row and position: a clip name is free text and
never part of a file name.
The Rust side lays the frames out (it computed the frame numbers too) from manifest.json.
"""
import math
import os
import sys

import bpy
from mathutils import Vector

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import amper_art  # noqa: E402

STEP = "review"
ELEVATION = math.radians(12.0)
THREE_QUARTER = (math.radians(35.0), math.radians(22.0))     # azimuth to the unit's left, elevation
MARGIN = 1.12


def direction(azimuth, elevation):
    """The direction from the unit to the camera. Azimuth 0 is the unit's front (-Y)."""
    return Vector((math.sin(azimuth) * math.cos(elevation), -math.cos(azimuth) * math.cos(elevation),
                   math.sin(elevation)))


def frame_camera(camera, toward, points):
    """Points the orthographic camera along -toward and fits every point in a square frame."""
    turn = toward.normalized().to_track_quat("Z", "Y")
    to_local = turn.to_matrix().transposed()
    local = [to_local @ p for p in points]
    low = Vector((min(p.x for p in local), min(p.y for p in local), min(p.z for p in local)))
    high = Vector((max(p.x for p in local), max(p.y for p in local), max(p.z for p in local)))
    size = max(high.x - low.x, high.y - low.y, 1e-3) * MARGIN
    camera.rotation_mode = "QUATERNION"
    camera.rotation_quaternion = turn
    camera.location = turn.to_matrix() @ Vector(((low.x + high.x) / 2, (low.y + high.y) / 2, high.z + 5.0))
    camera.data.type = "ORTHO"
    camera.data.ortho_scale = size
    camera.data.clip_start = 0.01
    camera.data.clip_end = (high.z - low.z) + 10.0


def stage(scene, keep, job):
    """Hides everything but the unit and adds the review camera and lights."""
    for obj in scene.objects:
        if obj not in keep:
            obj.hide_render = True
    camera = bpy.data.objects.new("AmperReviewCamera", bpy.data.cameras.new("AmperReviewCamera"))
    scene.collection.objects.link(camera)
    scene.camera = camera
    for name, toward, energy, colour in (
            ("Key", (-0.55, -1.0, 1.25), 3.2, (1.0, 0.96, 0.9)),
            ("Fill", (1.0, -0.6, 0.35), 1.1, (0.85, 0.9, 1.0)),
            ("Rim", (0.25, 1.0, 0.8), 2.0, (1.0, 1.0, 1.0))):
        light = bpy.data.objects.new("AmperReview" + name, bpy.data.lights.new("AmperReview" + name, "SUN"))
        light.data.energy = energy
        light.data.color = colour
        light.rotation_mode = "QUATERNION"
        light.rotation_quaternion = Vector(toward).normalized().to_track_quat("Z", "Y")
        scene.collection.objects.link(light)
    world = bpy.data.worlds.new("AmperReview")
    world.use_nodes = True
    background = world.node_tree.nodes["Background"]
    background.inputs[0].default_value = (0.32, 0.33, 0.35, 1.0)
    background.inputs[1].default_value = 0.6
    scene.world = world

    # Blender's static RNA enum can omit registered engines. Try the live setting.
    wanted = {"eevee": ("BLENDER_EEVEE_NEXT", "BLENDER_EEVEE"),
              "workbench": ("BLENDER_WORKBENCH", "BLENDER_WORKBENCH_NEXT"),
              "cycles": ("CYCLES",)}[job["engine"]]
    for engine in wanted:
        try:
            scene.render.engine = engine
            break
        except TypeError:
            if engine == wanted[-1]:
                raise
    if scene.render.engine == "CYCLES":
        scene.cycles.samples = job["samples"]
        scene.cycles.use_denoising = False
    elif scene.render.engine.startswith("BLENDER_EEVEE"):
        scene.eevee.taa_render_samples = job["samples"]
    else:
        if job.get("draft"):
            scene.display.render_aa = "OFF"
        shading = scene.display.shading
        shading.light = "STUDIO"
        shading.color_type = "TEXTURE"
    scene.render.resolution_x = scene.render.resolution_y = job["tile"]
    scene.render.resolution_percentage = 100
    scene.render.film_transparent = True
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGBA"
    scene.render.image_settings.color_depth = "8"
    scene.view_settings.view_transform = "Standard"
    scene.view_settings.look = "None"
    return camera


def shot(scene, folder, name):
    scene.render.filepath = os.path.join(folder, name)
    bpy.ops.render.render(write_still=True)
    return name


def main():
    job = amper_art.job()
    scene = bpy.context.scene
    folder = job["frames_dir"]
    os.makedirs(folder, exist_ok=True)
    rig = amper_art.find_rig(scene, job.get("armature"))
    meshes = amper_art.unit_meshes(scene, rig)
    if not meshes:
        amper_art.fail(STEP, "the saved scene has no mesh to review")
    actions = {}
    for row in job["rows"]:
        action = bpy.data.actions.get(row["action"])
        if action is None:
            amper_art.fail(STEP, "clip %s: no action named %s in the saved scene" % (row["clip"], row["action"]))
        actions[row["clip"]] = action
    camera = stage(scene, set(meshes) | ({rig} if rig else set()), job)
    manifest = {"tile": job["tile"], "turntable": [], "rows": [], "references": []}

    turn = job.get("turntable_clip")
    amper_art.pose(scene, rig, actions.get(turn) if turn else None, 0)
    rest = amper_art.world_points(meshes)
    for index, azimuth in enumerate(job["turntable"]):
        frame_camera(camera, direction(math.radians(azimuth), ELEVATION), rest)
        manifest["turntable"].append({"file": shot(scene, folder, job["turntable_files"][index]), "azimuth": azimuth})

    for row in job["rows"]:
        action = actions[row["clip"]]
        cloud = []
        for frame in row["frames"]:
            amper_art.pose(scene, rig, action, frame)
            cloud.extend(amper_art.world_points(meshes))
        frame_camera(camera, direction(*THREE_QUARTER), cloud)
        files = []
        for index, frame in enumerate(row["frames"]):
            amper_art.pose(scene, rig, action, frame)
            files.append({"file": shot(scene, folder, row["files"][index]), "frame": frame})
        manifest["rows"].append({"clip": row["clip"], "loop": row["loop"], "frames": files})

    for index, path in enumerate(job["references"]):
        try:
            image = bpy.data.images.load(path, check_existing=False)
        except RuntimeError as error:
            amper_art.fail(STEP, "reference %s: Blender cannot read it (%s)" % (path, error))
        name = "reference_%d.png" % index
        image.save_render(os.path.join(folder, name), scene=scene)
        manifest["references"].append(name)

    amper_art.write_json(os.path.join(folder, "manifest.json"), manifest)
    print("AMPER_ART_DONE review %d frames" % (len(manifest["turntable"])
                                              + sum(len(r["frames"]) for r in manifest["rows"])))


main()
