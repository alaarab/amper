"""Helpers shared by the `amper art` scripts that run inside Blender.

`amper art` copies this folder next to a unit's output and starts Blender with one of the
scripts here and `-- --job FILE`. The job is a JSON file the Rust side writes; every path in
it is already in the form this Blender understands (a Windows path when Blender is the
Windows build started from WSL).

What counts as the unit in an open scene, used by export and review alike:
  rig      the one armature in the scene (or the one the job names);
  meshes   with a rig: the meshes it deforms (an Armature modifier on it) or that are
           parented under it; without one: every mesh that renders;
  sockets  empties whose names start with socket_ (under the rig, when there is one).
"""
import json
import os
import sys

import bpy

SOCKET = "socket_"


def job():
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    if len(argv) < 2 or argv[0] != "--job":
        raise SystemExit("amper art: expected -- --job FILE")
    with open(argv[1], encoding="utf-8") as handle:
        return json.load(handle)


def fail(step, message):
    """Stops the script with a message the Rust side shows as the step's error."""
    print("AMPER_ART_ERROR %s: %s" % (step, message))
    sys.stdout.flush()
    raise SystemExit(1)


def write_json(path, value):
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(value, handle, indent=1, sort_keys=True)
        handle.write("\n")


def find_rig(scene, name=None):
    rigs = [o for o in scene.objects if o.type == "ARMATURE"]
    if name:
        named = [o for o in rigs if o.name == name]
        if not named:
            fail("rig", "no armature named %s (found: %s)" % (name, ", ".join(o.name for o in rigs) or "none"))
        return named[0]
    if len(rigs) > 1:
        fail("rig", "the scene has %d armatures (%s); name one with export.armature in art.json"
             % (len(rigs), ", ".join(o.name for o in rigs)))
    return rigs[0] if rigs else None


def _under(obj, rig):
    parent = obj.parent
    while parent is not None:
        if parent == rig:
            return True
        parent = parent.parent
    return False


def unit_meshes(scene, rig):
    meshes = []
    for obj in scene.objects:
        if obj.type != "MESH":
            continue
        if rig is not None:
            deformed = any(m.type == "ARMATURE" and m.object == rig for m in obj.modifiers)
            if deformed or _under(obj, rig):
                meshes.append(obj)
        elif not obj.hide_render:
            meshes.append(obj)
    return sorted(meshes, key=lambda o: o.name)


def sockets(scene, rig):
    found = [o for o in scene.objects if o.type == "EMPTY" and o.name.startswith(SOCKET)]
    if rig is not None:
        found = [o for o in found if _under(o, rig)]
    return sorted(found, key=lambda o: o.name)


def triangles(mesh):
    return sum(len(p.vertices) - 2 for p in mesh.polygons)


def frames(action):
    """A clip's length in frames, as both exporters write it: last key minus first."""
    start, end = action.frame_range
    return int(round(end - start))


def mute_nla(rig):
    if rig.animation_data is not None:
        for track in rig.animation_data.nla_tracks:
            track.mute = True


def pose(scene, rig, action, frame):
    """Poses the rig at `frame` frames into `action` (None: the rest pose)."""
    if rig is None:
        scene.frame_set(0)
        return
    data = rig.animation_data or rig.animation_data_create()
    mute_nla(rig)
    for bone in rig.pose.bones:
        bone.location = (0.0, 0.0, 0.0)
        bone.rotation_quaternion = (1.0, 0.0, 0.0, 0.0)
        bone.rotation_euler = (0.0, 0.0, 0.0)
        bone.scale = (1.0, 1.0, 1.0)
    data.action = action
    at = 0.0
    if action is not None:
        try:                                    # Blender 4.4 and later: actions have slots
            if data.action_slot is None and action.slots:
                data.action_slot = action.slots[0]
        except AttributeError:
            pass
        at = action.frame_range[0] + frame
    scene.frame_set(int(at), subframe=at - int(at))
    bpy.context.view_layer.update()


def world_points(meshes, stride_target=800):
    """Evaluated vertex positions of the meshes in world space, thinned for speed."""
    graph = bpy.context.evaluated_depsgraph_get()
    points = []
    for obj in meshes:
        evaluated = obj.evaluated_get(graph)
        mesh = evaluated.to_mesh()
        stride = max(1, len(mesh.vertices) // stride_target)
        matrix = evaluated.matrix_world
        points.extend(matrix @ mesh.vertices[i].co for i in range(0, len(mesh.vertices), stride))
        evaluated.to_mesh_clear()
    return points


def summary(scene, armature=None):
    rig = find_rig(scene, armature)
    meshes = unit_meshes(scene, rig)
    return {
        "armature": rig.name if rig else None,
        "bones": len(rig.data.bones) if rig else 0,
        "meshes": [o.name for o in meshes],
        "triangles": sum(triangles(o.data) for o in meshes),
        "sockets": [o.name for o in sockets(scene, rig)],
        "actions": {a.name: frames(a) for a in bpy.data.actions},
        "blender": bpy.app.version_string,
    }


def here():
    return os.path.dirname(os.path.abspath(__file__))
